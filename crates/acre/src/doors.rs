//! Doors as collision: `physics/collision.md` §3.13 and
//! `net/messages-inbound.md` §3.7.11, joined.
//!
//! `ac_physics::collide::DynObject` is the verdict half — three arms over a
//! `PhysicsState` word, and geometry handed in. This is the half that produces
//! that geometry from what the server and the DATs say, and it is the only
//! place in the client that knows a door has an animation.
//!
//! # The three facts this module exists to hold together
//!
//! 1. **A door's `PhysicsState` never changes OVER THE WIRE after its create**
//!    (§3.7.11's negative: not one of 3,042,266 retail `0xF74B SetState` is
//!    addressed to a door). So [`Door::state`] is the create's word, written
//!    once. **On the client it does change, locally** — see 3.
//! 2. **What changes is the animation.** The answer to a Use is `0xF74C
//!    MovementEvent` carrying `forward_command` `On` (open) or `Off` (close),
//!    and nothing else.
//! 3. **The swing makes the OBJECT ethereal** (`collision.md` §3.13.1,
//!    `animation.md` §3.4.2, A·R111). The animation's frame 1 carries two
//!    `EtherealHook`s — `+1 → ethereal 1` fired by the opening swing, `−1 → 0`
//!    by the closing swing (the same animation at a negative framerate). The
//!    clock queues a frame's hooks as it LEAVES the frame, the object runs
//!    them on its tick, and `set_ethereal` ORs / clears `ETHEREAL_PS` on the
//!    door's own word — so §3.13's table takes its ethereal arm and the
//!    geometry is never asked. That is what lets the body through: NOT the leaf
//!    leaving the sweep, which A·R102 believed and the training hall refuted
//!    (its lintel part's physics is a solid box across the whole doorway that
//!    no leaf motion ever clears — `phys-dyn` [J]). The geometry still IS the
//!    animated part frames (§3.13), and it still decides the SHUT door.
//!
//! Put together: a door blocks until its opening swing has left frame 1 (~70 ms
//! in), and blocks again when its closing swing has — unless a body is still
//! standing in it, in which case it stays ethereal and re-tries every tick
//! (`CHECK_ETHEREAL_TS`). There is no "passable now" message; the moment is the
//! animation's own hook.
//!
//! # Why the LINK and not the cycle
//!
//! `physics/animation.md` §3.6 assembles a cyclic substate as *link, then
//! cycle*. `cargo xtask parity dat-motion` reads which of the two holds a
//! door's swing off the 2015 portal and asserts the answer: **61 of the 63
//! motion tables that declare `On`/`Off` carry an `Off → On` LINK spanning
//! 2–149 frames, and the `On` cycle is a single held-open frame in 36 of
//! them.** Playing only the cycle would open every door in one tick.
//!
//! `ac_world::seq` is that assembly and §3.5's frame clock;
//! `ac_world::partcoll` places the per-part geometry of the door's RECORD (item ST7c). This module is the bookkeeping
//! between them and the wire.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::scene::DynRecord;
use ac_dat::animation::{AnimHook, Animation, HookPayload};
use ac_dat::motion::MotionTable;
use ac_dat::setup::Frame;
use ac_physics::collide::{DynObject, Shape, Sphere, StaticPart};
use ac_types::DataId;
use ac_world::block::MeshCache;
use ac_world::collide::CollShape;
use ac_world::seq::{FrameCrossing, Sequence, DOOR_OFF, DOOR_ON};
use std::collections::HashMap;

/// `PublicWeenieDesc::bitfield` bit `BF_DOOR` — **the whole definition of "is a
/// door" in the client** (`collision.md` §3.13:
/// `ACCWeenieObject::InqCollisionProfile` reads exactly this bit to set
/// `Door_OCPB`). It is a bit the server sets in the create.
pub const BF_DOOR: u32 = 0x1000;

/// `messages-inbound.md` §3.7.11: `command_ids[0x0B] = On`, `[0x0C] = Off` —
/// the two packed indices a door's `forward_command` ever carries.
pub const ON_INDEX: u16 = 0x0B;
pub const OFF_INDEX: u16 = 0x0C;

/// Resolve a wire `forward_index` to the full command. `None` for anything
/// else, including the absent index (§3.7.11 records 1,555 of 1,609 *private*
/// door creates carrying no `forward_command` at all — the default `Ready` —
/// which is a server divergence and not a pose this module can play).
pub fn command_of(forward_index: Option<u16>) -> Option<u32> {
    match forward_index {
        Some(ON_INDEX) => Some(DOOR_ON),
        Some(OFF_INDEX) => Some(DOOR_OFF),
        _ => None,
    }
}

/// **Item DS1 — who the re-solidify probe asks** (`collision.md` §3.13.2). This module
/// knows no body; the caller does.
pub trait DoorBodies {
    /// Is the door ACTIVE — within `MAX_PHYSICS_DISTANCE` 96 m of the local player
    /// (§3.13.2 (3): beyond it `UpdateObjectInternal` skips its whole body, the retry
    /// included, and the door stays ethereal, unprobed)?
    fn active(&self, cell: u32, origin: [f32; 3]) -> bool;
    /// §3.13.2 (1)–(2): does ANY body with a shadow in the door's own cells — skipping
    /// parented objects, the door itself, `STATIC_PS` objects, and never holding for an
    /// ETHEREAL one — overlap the door's part physics BSPs (`parts`, at their current
    /// pose, in the block frame of `cell`) under the PLACEMENT test?
    fn overlaps(&self, door: u32, cell: u32, parts: &[StaticPart]) -> bool;
    /// **Item RB2 — §3.13.2 (2)'s ELSE arm**: a door WITHOUT `HAS_PHYSICS_BSP_PS` is asked
    /// about through its Setup cylspheres / spheres (`shapes`, placed in the block frame of
    /// `cell`) under the PLACEMENT insert — §3.15.4's plain overlap. Unreachable on retail
    /// data (every door create carries the bit); the default answers no body.
    fn overlaps_shapes(&self, _door: u32, _cell: u32, _shapes: &[Shape]) -> bool {
        false
    }
}

/// The probe where there is nobody: every door active, no body overlapping.
pub struct NoBodies;

impl DoorBodies for NoBodies {
    fn active(&self, _: u32, _: [f32; 3]) -> bool {
        true
    }
    fn overlaps(&self, _: u32, _: u32, _: &[StaticPart]) -> bool {
        false
    }
}

/// **Item DS1 — one body the re-solidify probe can ask** (`collision.md` §3.13.2 (1)):
/// its id, its `PhysicsState` word, the cells its OWN standing membership (§3.8.1) put a
/// shadow into, and its spheres — its ≤ 2 Setup spheres × its scale, or `dummy_sphere`
/// at scale 1.0 (`bodies::body_of`) — placed at its current position, in the block frame
/// of `cell`. A parented object is never one (the caller's list holds none).
#[derive(Debug, Clone)]
pub struct ProbeBody {
    pub id: u32,
    pub state: u32,
    pub cell: u32,
    pub cells: Vec<u32>,
    pub spheres: Vec<Sphere>,
}

/// **Item DS1 — the probe over every body the client knows** (§3.13.2): the local player,
/// remote players, creatures, items, missiles and the other doors, each with its shadow
/// cells; each door's own shadow cells; and the local player's position for the 96 m
/// ACTIVE test.
pub struct DoorProbe {
    pub player: ac_types::Position,
    pub bodies: Vec<ProbeBody>,
    pub door_cells: BTreeMap<u32, Vec<u32>>,
}

impl DoorProbe {
    /// **Item SW2** — the probe as a door sees it at its slot of the one sweep
    /// (`physics/quantum.md` §3.0): every body moved earlier in the sweep translated by its
    /// move (and listed in its new cell too when the move crossed one — the same shift the
    /// collision overlay makes), and the local player where he stands at this slot.
    pub fn walked(
        &self,
        moves: &[(u32, u32, u32, glam::Vec3)],
        player: Option<ac_types::Position>,
    ) -> DoorProbe {
        let mut bodies = self.bodies.clone();
        for &(id, _, new_cell, delta) in moves {
            for b in bodies.iter_mut().filter(|b| b.id == id) {
                for s in &mut b.spheres {
                    s.center += delta;
                }
                if !b.cells.contains(&new_cell) {
                    b.cells.push(new_cell);
                }
            }
        }
        DoorProbe {
            player: player.unwrap_or(self.player),
            bodies,
            door_cells: self.door_cells.clone(),
        }
    }
}

impl DoorBodies for DoorProbe {
    fn active(&self, cell: u32, origin: [f32; 3]) -> bool {
        let d = ac_types::position::get_block_offset(self.player.objcell.raw(), cell)
            + glam::Vec3::from(origin)
            - self.player.frame.origin;
        // `quantum.md` §3.1: `player_distance ≤ MAX_PHYSICS_DISTANCE` → `set_active(1)`.
        d.length() <= ac_physics::time::MAX_PHYSICS_DISTANCE
    }

    fn overlaps_shapes(&self, door: u32, cell: u32, shapes: &[Shape]) -> bool {
        // The same cell set and body set as the BSP arm (§3.13.2 (1)); the test is the
        // PLACEMENT row's plain overlap on the other body's spheres (§3.15.4).
        let own = [cell];
        let cells = self.door_cells.get(&door).map_or(&own[..], Vec::as_slice);
        self.bodies.iter().any(|b| {
            b.id != door
                && b.state & ac_physics::collide::dyn_state::STATIC == 0
                && b.state & ac_physics::collide::dyn_state::ETHEREAL == 0
                && b.cells.iter().any(|c| cells.contains(c))
                && shapes.iter().any(|sh| {
                    ac_physics::collide::placement_overlaps_shape(
                        sh,
                        &b.spheres,
                        ac_types::position::get_block_offset(b.cell, cell),
                    )
                })
        })
    }

    fn overlaps(&self, door: u32, cell: u32, parts: &[StaticPart]) -> bool {
        // (1) The cells: the door's own shadow entries (its §3.8.1 bounding-box list).
        let own = [cell];
        let cells = self.door_cells.get(&door).map_or(&own[..], Vec::as_slice);
        self.bodies.iter().any(|b| {
            // Skipped: the door itself; a `STATIC_PS` object (`check_collision`'s first
            // test); an ETHEREAL body is asked but never holds (its hit is rewritten
            // to OK), so it is not asked. `IGNORE_COLLISIONS_PS` / `HIDDEN_PS` are not
            // read.
            b.id != door
                && b.state & ac_physics::collide::dyn_state::STATIC == 0
                && b.state & ac_physics::collide::dyn_state::ETHEREAL == 0
                && b.cells.iter().any(|c| cells.contains(c))
                // (2) The PLACEMENT test: the body's spheres against the door's part
                // BSPs, the door's block measured from the body's.
                && ac_physics::collide::placement_collides(
                    parts,
                    &b.spheres,
                    ac_types::position::get_block_offset(b.cell, cell),
                )
        })
    }
}

/// One tracked door.
#[derive(Debug, Clone)]
pub struct Door {
    pub id: u32,
    /// The whole `PhysicsState` word from the create — what the WIRE said, never
    /// rewritten (fact 1). The word the collision walk reads is
    /// [`Door::dyn_state`], which adds the swing's local `ETHEREAL_PS`.
    pub state: u32,
    /// §3.13.1 step 5's local bit: `set_ethereal(1)` set it, `set_ethereal(0)`
    /// cleared it (or could not — see `check_ethereal`).
    ethereal: bool,
    /// `CHECK_ETHEREAL_TS`: a `set_ethereal(0)` found a body overlapping the
    /// door, put the bit back, and the clear is retried every tick until the
    /// probe is clean.
    check_ethereal: bool,
    /// Hooks queued by the clock this tick (§3.4.2 step 2), run on the door's
    /// tick (step 3). A door is posed and probed in the same `step`, so the
    /// queue never outlives one call — it is kept as a field so a hook queued
    /// by `movement` (a swing that starts and crosses frame 1 in the same
    /// step) is not lost.
    queued: Vec<i32>,
    /// Item DH1 — every OTHER hook the clock queued this step (§3.4.2 step 2: ALL
    /// hooks whose direction is 0 or the play direction — the swing's sound hooks,
    /// its part-translucency hooks), handed to the one anim-hook queue
    /// ([`Doors::take_hooks`]) and run in the same quantum.
    pass_on: Vec<AnimHook>,
    /// The cell the object stands in, and the frame of that cell's block.
    pub cell: u32,
    pub frame: Frame,
    pub scale: [f32; 3],
    /// The command the door is currently in or moving to.
    pub command: u32,
    /// The Setup the create named. **Item ST7c:** the door's part array is its RECORD
    /// (`App::dyn_records`, `world/objects.md` §3.6) — this module holds the sequence
    /// that poses it, never a second array.
    setup_id: u32,
    table: Option<Arc<MotionTable>>,
    seq: Option<Sequence>,
    /// The part frames the last pose wrote, in object-local space. Read as well
    /// as written: `animation.md` §3.10 laws 3 and 4 both preserve what is
    /// already there.
    parts: Vec<Frame>,
}

impl Door {
    /// Is the leaf still moving? For a door that is "has the swing finished" —
    /// the only completion question this milestone asks, and what
    /// `--probe-door` waits on.
    pub fn swinging(&self) -> bool {
        self.seq.as_ref().is_some_and(|s| !s.reached_cycle())
    }

    /// The current animation frame, for a report that has to say what it saw.
    pub fn frame_number(&self) -> f32 {
        self.seq.as_ref().map_or(0.0, Sequence::frame_number)
    }

    /// The part frames as the last pose left them, in object-local space.
    pub fn parts(&self) -> &[Frame] {
        &self.parts
    }

    /// The ANIMATION's part frames, object-local — `Some` exactly when this
    /// door has a sequence, i.e. when retail's
    /// `CSequence::get_curr_animframe` would answer from `curr_anim` instead
    /// of from the placement frame (`physics/animation.md` §3.10's ternary).
    ///
    /// A door's create rides the `MOVEMENT` arm and carries its current pose
    /// as the `forward_command` (`net/messages-inbound.md` §3.7.11), which
    /// §3.6's `SetDefaultState` seeds as a cycle at once — so a door has a
    /// `curr_anim` from the moment it is created and is **never** drawn at its
    /// placement key. [`crate::scene::apply_animation_pose`] is what carries
    /// that to the instantiation; `None` here leaves an object its placement
    /// pose, which is retail's answer for a null `curr_anim`.
    pub fn animation_parts(&self) -> Option<&[Frame]> {
        self.seq.as_ref()?;
        Some(&self.parts)
    }

    /// The pose as the DEVICE takes it — one `(model, rot)` per part, world
    /// space — composed exactly as `ac_world::block`'s instantiation composes a
    /// Setup's resting parts (`combine(object, part, scale)` then
    /// `convert::model_to_world_ac` with the part's own scale), so that the
    /// drawn leaf and the collision leaf ([`Doors::dynamics`] → the record's parts,
    /// the SAME `combine` over the SAME `parts`) are one pose reached by two
    /// routes. `part_scales[i]` is what the instantiation gave part `i`
    /// (`default_scale[i] × object scale`); a part without one takes the
    /// object scale.
    ///
    /// Block-local, like `Door::frame` itself (the create's frame verbatim)
    /// and like the device's dynamics list (`scene::placed_frame`): the item
    /// the door was uploaded as carries [`Door::cell`], and the renderer adds
    /// that block's delta to the viewer per frame (`camera.md` §3.13.2).
    pub fn drawn_transforms(&self, part_scales: &[[f32; 3]]) -> Vec<(glam::Mat4, glam::Mat4)> {
        self.posed_parts()
            .iter()
            .enumerate()
            .map(|(i, world)| {
                let s = part_scales.get(i).copied().unwrap_or(self.scale);
                (
                    ac_render::convert::model_to_world_ac(world, s),
                    ac_render::convert::model_rotation(world),
                )
            })
            .collect()
    }

    /// The posed part frames, block-local to [`Door::cell`] — `combine(object, part,
    /// scale)` per part, the ONE composition [`Door::drawn_transforms`] hands the device
    /// and the pick set reads (`render/pipeline.md` §3.9.3, item PK1).
    pub fn posed_parts(&self) -> Vec<Frame> {
        self.parts
            .iter()
            .map(|local| ac_world::assembly::combine(&self.frame, local, self.scale))
            .collect()
    }

    /// A fingerprint of the current pose, so a caller re-uploading per frame
    /// can tell "the leaf moved" from "the clock ticked and nothing changed".
    pub fn pose_key(&self) -> (u32, u64) {
        (self.command, self.frame_number().to_bits().into())
    }

    /// The Setup the create named — printed by the live leg so a run's model
    /// can be found again offline (the 2026-09-10 hall run had to be matched
    /// by part census because the id was not logged).
    pub fn setup_id(&self) -> u32 {
        self.setup_id
    }

    /// Total Setup parts (the sequence poses one frame per part).
    pub fn part_count(&self) -> usize {
        self.parts.len()
    }

    /// The assembled node list, for a report.
    pub fn seq_nodes(&self) -> Vec<(u32, i32, i32, f32)> {
        self.seq
            .as_ref()
            .map(|s| {
                s.nodes()
                    .iter()
                    .map(|n| (n.anim.raw(), n.low, n.high, n.framerate))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The running sequence itself — `--debug-line` reads its node index,
    /// `first_cyclic` and `frame_number` off it.
    pub fn sequence(&self) -> Option<&Sequence> {
        self.seq.as_ref()
    }

    /// The animation and frame the clock is on right now.
    pub fn playing(&self) -> Option<(DataId, i64)> {
        self.seq.as_ref().and_then(Sequence::current)
    }

    /// The `PhysicsState` word the collision walk reads: the create's word with
    /// the swing's local `ETHEREAL_PS` (§3.13.1 step 5) ORed in while the door
    /// is ethereal. `set_ethereal(1)` is `state |= 0x4`; `set_ethereal(0)` is
    /// `state &= ~0x4` — so a door CREATED ethereal (`0x1000c`, an already-open
    /// door) reads ethereal from the create until a closing swing clears it.
    pub fn dyn_state(&self) -> u32 {
        if self.ethereal {
            self.state | ac_physics::collide::dyn_state::ETHEREAL
        } else {
            self.state & !ac_physics::collide::dyn_state::ETHEREAL
        }
    }

    /// Is the door ethereal right now — by the create or by its swing?
    pub fn is_ethereal(&self) -> bool {
        self.ethereal
    }

    /// Is a clear of the ethereal bit pending on a body that is still in the
    /// doorway (`CHECK_ETHEREAL_TS`)?
    pub fn check_ethereal(&self) -> bool {
        self.check_ethereal
    }

    /// Does this door block a body right now, by §3.13's state table alone?
    /// (Geometry still decides *where*.) Reads [`Door::dyn_state`], so an
    /// opening door stops blocking ~70 ms into its swing.
    pub fn blocks(&self) -> bool {
        let o = DynObject {
            id: self.id,
            weenie: Default::default(),
            parent: false,
            state: self.dyn_state(),
            shapes: Vec::new(),
        };
        !o.passes_silently() && !o.is_ethereal()
    }

    /// `collision.md` §3.9's dispatch key, off the create's own word: with
    /// `HAS_PHYSICS_BSP_PS` the door collides through its parts' physics
    /// polygons and nothing else; without it, through its Setup's
    /// cylspheres/spheres.
    pub fn has_physics_bsp(&self) -> bool {
        self.state & ac_physics::collide::dyn_state::HAS_PHYSICS_BSP != 0
    }

    /// Does this door put ANY geometry on the collision surface? False for
    /// the training hall's `0x02000DDA` (`0x10018`, five parts with no physics
    /// section): §3.9's BSP arm walks nothing and the Setup sphere is the arm
    /// the bit skips — the door draws, swings, and never stops a body.
    /// Item ST7c: off the door's RECORD; `false` while it has none.
    pub fn has_collision_geometry(&self, rec: Option<&DynRecord>) -> bool {
        rec.is_some_and(|r| r.collides(self.has_physics_bsp()))
    }
}

/// **Item ST7c** — every tracked door's RECORD made from the stores at the door's current
/// pose, for a caller with no App (an xtask leg over a bare container). The App's doors'
/// records are `App::dyn_records`, made by the dynamics snapshot.
pub fn records_of<P: ac_world::block::PortalSource>(
    doors: &Doors,
    models: &mut MeshCache,
    portal: &mut P,
) -> HashMap<u32, DynRecord> {
    let mut out = HashMap::new();
    for d in doors.iter() {
        if let Some(mut r) = DynRecord::for_object(
            models,
            portal,
            d.id,
            d.setup_id,
            d.cell,
            d.frame,
            d.scale[0],
            ac_world::assembly::PLACEMENT_MEASURE,
        ) {
            r.update_parts(d.cell, d.frame, &d.parts, d.scale[0]);
            out.insert(d.id, r);
        }
    }
    out
}

/// Every door the client is tracking, and the DAT records they share.
#[derive(Debug, Default)]
pub struct Doors {
    doors: BTreeMap<u32, Door>,
    tables: BTreeMap<u32, Option<Arc<MotionTable>>>,
    anims: BTreeMap<u32, Option<Arc<Animation>>>,
    /// Doors seen whose Setup would not read — counted, not swallowed.
    pub failed: usize,
}

impl Doors {
    pub fn new() -> Doors {
        Doors::default()
    }

    pub fn len(&self) -> usize {
        self.doors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.doors.is_empty()
    }

    /// **Item SCALE1 — `CPhysicsObj::SetScaleStatic(v)` on a door** (a `ScaleHook`,
    /// `physics/animation.md` §3.4.4 type 0): its `m_scale` := v — the array scale its posed
    /// parts compose with (`Door::posed_parts`, `combine`'s scale overload) and the leaf's
    /// device pose falls back to. Returns whether the door is tracked.
    pub fn set_scale(&mut self, id: u32, scale: f32) -> bool {
        let Some(d) = self.doors.get_mut(&id) else {
            return false;
        };
        d.scale = [scale; 3];
        true
    }

    pub fn get(&self, id: u32) -> Option<&Door> {
        self.doors.get(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Door> {
        self.doors.values()
    }

    pub fn forget(&mut self, id: u32) {
        self.doors.remove(&id);
    }

    /// Note an object the server created. Returns `true` when it is a door this
    /// module took on.
    ///
    /// `bitfield` is the create's `PublicWeenieDesc::bitfield`; everything else
    /// comes off its `PhysicsDesc`. An object without `BF_DOOR`, without a
    /// Setup, or whose Setup will not read is not tracked. A door whose Setup
    /// puts **nothing** on the collision surface IS tracked: its pose still
    /// drives the drawn leaf (`Door::drawn_transforms`), and
    /// [`Doors::dynamics`] simply emits no entry for it. (The training hall
    /// door is one — see [`Door::has_collision_geometry`]. Refusing it here
    /// would leave its leaf drawn shut for ever after a Use.)
    #[allow(clippy::too_many_arguments)]
    pub fn observe<P: ac_dat::DatSource>(
        &mut self,
        portal: &mut P,
        models: &mut MeshCache,
        id: u32,
        bitfield: u32,
        state: u32,
        cell: u32,
        frame: Frame,
        scale: f32,
        setup_id: Option<u32>,
        mtable_id: Option<u32>,
        forward_index: Option<u16>,
    ) -> bool {
        if bitfield & BF_DOOR == 0 {
            return false;
        }
        // A door we already track: keep its motion, refresh where it is. A
        // door does not walk, but `UpdateObject` re-sends the descriptor and a
        // re-created object must not lose its swing.
        if let Some(d) = self.doors.get_mut(&id) {
            d.cell = cell;
            d.frame = frame;
            return true;
        }
        let Some(setup) = setup_id else {
            return false;
        };
        // Item DOOR8 (`world/inventory.md` §3.9, `world/objects.md` §3.6.1): a door's
        // create rides the MOVEMENT arm, which makes no `SetPlacementFrameInternal` call,
        // so its part array keeps `CreateSetup`'s placement key 0x65 (key 0 the fallback)
        // — the key its RECORD is built at ([`records_of`], `scene.rs`'s MOVEMENT-arm
        // entry). An unresolved animation frame keeps this pose (`physics/animation.md`
        // §3.10: `UpdateParts` returns on a NULL). Read off the ONE SETUP store.
        let Some(rest) = models
            .setup(portal, DataId::new(setup))
            .ok()
            .flatten()
            .and_then(|s| {
                ac_world::assembly::assemble_at(&s, ac_world::assembly::PLACEMENT_MEASURE).ok()
            })
            .map(|a| a.parts.iter().map(|p| p.frame).collect::<Vec<Frame>>())
        else {
            self.failed += 1;
            return false;
        };
        let table = mtable_id.and_then(|m| self.table(portal, DataId::new(m)));
        // Every ANIM the table can name, parsed once. §3.5's clamp needs each
        // record's frame count at assembly time, and a per-tick fault would put
        // file I/O inside the physics step.
        if let Some(t) = table.clone() {
            self.preload(portal, &t);
        }
        // §3.7.11: the create's `forward_command` IS the door's current pose.
        // Default to CLOSED when the server names none — that is the state
        // 232,954 of 232,955 solid door creates carry, and the safe direction:
        // a door drawn shut that should be open costs a Use, a door treated as
        // open that is shut lets the body through a wall.
        let command = command_of(forward_index).unwrap_or(DOOR_OFF);
        let parts = rest;
        let mut d = Door {
            id,
            state,
            // The create's own bit: an already-open door is delivered
            // ethereal (§3.7.11) and the hook and the word agree.
            ethereal: state & ac_physics::collide::dyn_state::ETHEREAL != 0,
            check_ethereal: false,
            queued: Vec::new(),
            pass_on: Vec::new(),
            cell,
            frame,
            scale: [scale; 3],
            command,
            setup_id: setup,
            table,
            seq: None,
            parts,
        };
        // §3.6's `SetDefaultState`: a fresh object is seeded at its substate's
        // own CYCLE, with no link. An already-open door must not swing open
        // again the first time we see it.
        d.seq = self.seed(&d);
        self.pose(&mut d);
        self.doors.insert(id, d);
        true
    }

    /// A `0xF74C MovementEvent` landed on a tracked door: play the transition.
    ///
    /// Returns `true` when this actually started a motion. A repeat of the
    /// command already running is ignored — §3.6's cyclic arm calls that a
    /// *retime*, which for a door at speed 1.0 changes nothing, and restarting
    /// would make the leaf jump back to closed.
    pub fn movement(
        &mut self,
        id: u32,
        forward_index: Option<u16>,
        records: &mut HashMap<u32, DynRecord>,
    ) -> bool {
        let Some(to) = command_of(forward_index) else {
            return false;
        };
        let Some(d) = self.doors.get(&id) else {
            return false;
        };
        if d.command == to {
            return false;
        }
        let from = d.command;
        let mut d = d.clone();
        d.command = to;
        d.seq = self.assemble(&d, from, to);
        // Item DS1 — §3.13.2 (3): a new swing is NOT a clearer of `CHECK_ETHEREAL_TS`
        // (the census: a clear probe, `set_ethereal(1)` — the opening swing's frame-1
        // hook — construction, leaving the world). Until that hook runs, the retry
        // goes on.
        self.pose(&mut d);
        // Item ST7c: the pose is `UpdateParts` on the door's RECORD.
        if let Some(r) = records.get_mut(&id) {
            r.update_parts(d.cell, d.frame, &d.parts, d.scale[0]);
        }
        self.doors.insert(id, d);
        true
    }

    /// Advance every door's clock by `quantum` seconds, re-pose its parts, and
    /// run the swing's hooks.
    ///
    /// This is `CPartArray::Update` → `CSequence::update` → `UpdateParts`, then
    /// `CPhysicsObj::process_hooks`, once per physics step. Nothing here reads
    /// the network and nothing reads a clock of its own: the caller owns the
    /// quantum, exactly as `ac-physics` does.
    ///
    /// `bodies` is §3.13.2's probe ([`DoorBodies`]) — asked when a closing swing's hook
    /// clears the ethereal bit, and at the HEAD of every quantum while the clear is
    /// pending (`CHECK_ETHEREAL_TS`) and the door is active. Pass [`NoBodies`] where
    /// there is nobody.
    /// Item DH1 — the hooks the last [`Doors::step`] queued that are not the
    /// ethereal ones, per door: the App runs them through the one anim-hook queue
    /// (`EffectsWorld::queue_anim_hooks`) in the same quantum — a door's swing plays
    /// its own `SoundTableHook`s (`physics/animation.md` §3.4.3 types 1 / 2 / 21,
    /// `audio/sound.md` §3.5.1) and its `TransparentPartHook`s (type 7).
    pub fn take_hooks(&mut self) -> Vec<(u32, Vec<AnimHook>)> {
        self.doors
            .values_mut()
            .filter(|d| !d.pass_on.is_empty())
            .map(|d| (d.id, std::mem::take(&mut d.pass_on)))
            .collect()
    }

    pub fn step(
        &mut self,
        quantum: f32,
        bodies: &dyn DoorBodies,
        records: &mut HashMap<u32, DynRecord>,
    ) {
        let ids: Vec<u32> = self.doors.keys().copied().collect();
        for id in ids {
            self.step_one(id, quantum, bodies, records);
        }
    }

    /// Is `id` a door this module holds (Item SW2: an entry of the one sweep)?
    pub fn contains(&self, id: u32) -> bool {
        self.doors.contains_key(&id)
    }

    /// The doors' ids — the sweep's door entries (Item SW2).
    pub fn ids(&self) -> Vec<u32> {
        self.doors.keys().copied().collect()
    }

    /// **Item SW2** — the door's entry on the per-cell list as [`Doors::dynamics`] files it:
    /// its cell and its posed shapes; `None` with no shapes.
    pub fn entry_of(&self, id: u32, records: &HashMap<u32, DynRecord>) -> Option<(u32, DynObject)> {
        let d = self.doors.get(&id)?;
        let shapes = Doors::shapes_of(d, records.get(&id));
        if shapes.is_empty() {
            return None;
        }
        Some((
            d.cell,
            DynObject {
                id: d.id,
                weenie: Default::default(),
                parent: false,
                state: d.dyn_state(),
                shapes,
            },
        ))
    }

    /// **Item SW2 — one door's `UpdateObjectInternal` for one quantum, at its slot of the one
    /// sweep** (`physics/quantum.md` §1 item 1 / §3.0): the ACTIVE guard, the re-solidify
    /// retry, the sequence's frames and hooks, the pose, the hook queue — the body
    /// [`Doors::step`] runs for every door.
    pub fn step_one(
        &mut self,
        id: u32,
        quantum: f32,
        bodies: &dyn DoorBodies,
        records: &mut HashMap<u32, DynRecord>,
    ) {
        {
            let Some(mut d) = self.doors.remove(&id) else {
                return;
            };
            // Item W1 (U114) — `physics/quantum.md` §3.1–§3.2: beyond 96 m
            // `update_object` clears ACTIVE and `UpdateObjectInternal` skips its WHOLE
            // guarded body — the retry, the sequence update, the pose and the hooks
            // alike: the leaf freezes where it stands and its animation clock stops.
            // The doors' one clock keeps pace meanwhile (the ladder still commits),
            // so a door back within 96 m resumes from now, never fast-forwarded.
            if !bodies.active(d.cell, d.frame.origin) {
                self.doors.insert(id, d);
                return;
            }
            // Item DS1 — §3.13.2 (3): the retry sits at the HEAD of
            // `UpdateObjectInternal`, before `UpdatePositionInternal` and its hooks,
            // inside the ACTIVE guard (≤ 96 m): the whole probe again, once per
            // quantum, no count, no timeout.
            if d.check_ethereal {
                Doors::set_ethereal(&mut d, false, bodies, records.get(&id));
            }
            // §3.4.2 steps 1–2: the clock reports the frames it left; every
            // hook of each such frame whose direction is 0 or the play
            // direction is QUEUED.
            let crossings = match &mut d.seq {
                Some(s) => s.update_crossings(quantum),
                None => Vec::new(),
            };
            self.queue_hooks(&mut d, &crossings);
            self.pose(&mut d);
            // Item ST7c — `CPartArray::UpdateParts` on the door's RECORD (`world/objects.md`
            // §3.6): the sequence's frames composed with its frame, at this quantum, before
            // its hooks run — the collision and the probe below read the record.
            if let Some(r) = records.get_mut(&id) {
                r.update_parts(d.cell, d.frame, &d.parts, d.scale[0]);
            }
            // Step 3: run the queue on the object's tick.
            // [DERIVED] The closing hook's probe sees the parts at the pose THIS quantum
            // wrote (`pose` above) — `collision.md` §3.13.2 UNKNOWN (iii): the leaves'
            // exact pose on the hook's quantum is not stated (immaterial for a centred
            // body, which the lintel's box answers first).
            self.run_hooks(&mut d, bodies, records.get(&id));
            self.doors.insert(id, d);
        }
    }

    /// §3.4.2 step 2, `CSequence::execute_hooks` → `CPhysicsObj::add_anim_hook`:
    /// for every frame the clock left, queue the `EtherealHook`s whose
    /// `direction` is 0 or equals the play direction. Other hook types are
    /// not this module's (`animation.md` §5 S3) and are skipped.
    fn queue_hooks(&self, d: &mut Door, crossings: &[FrameCrossing]) {
        for c in crossings {
            let Some(anim) = self.anim(c.anim) else {
                continue;
            };
            let Some(frame) = anim.part_frame(c.frame) else {
                continue;
            };
            for h in &frame.hooks {
                if h.direction != 0 && h.direction != c.dir {
                    continue;
                }
                if let HookPayload::Ethereal { ethereal } = h.payload {
                    d.queued.push(ethereal);
                } else {
                    // Item DH1: not this module's to run, but the object's —
                    // `execute_hooks` queues it on the same object as any other.
                    d.pass_on.push(h.clone());
                }
            }
        }
    }

    /// §3.4.2 step 3, `CPhysicsObj::process_hooks`: run every queued hook and
    /// empty the queue (the retry of a pending clear is at the quantum's head,
    /// [`Doors::step`]).
    fn run_hooks(&self, d: &mut Door, bodies: &dyn DoorBodies, rec: Option<&DynRecord>) {
        let queued = std::mem::take(&mut d.queued);
        for ethereal in queued {
            Doors::set_ethereal(d, ethereal != 0, bodies, rec);
        }
    }

    /// `CPhysicsObj::set_ethereal` (§3.13.1 step 5). `true`: the bit goes on
    /// and any pending retry is dropped. `false`: the bit comes off — unless a
    /// body overlaps the door's geometry, in which case it goes back on with
    /// `CHECK_ETHEREAL_TS` and the clear is retried on every tick until the
    /// doorway is clear. A body standing in a closing door is never trapped.
    fn set_ethereal(
        d: &mut Door,
        ethereal: bool,
        bodies: &dyn DoorBodies,
        rec: Option<&DynRecord>,
    ) -> bool {
        if ethereal {
            d.ethereal = true;
            d.check_ethereal = false;
            return true;
        }
        d.ethereal = false;
        // Item DS1 — §3.13.2 (2): the door's word is ALREADY solid while the probe
        // runs; its shapes are its part physics BSPs at their current pose, nothing
        // else (the cylspheres are the ELSE of `HAS_PHYSICS_BSP_PS`).
        // Item RB2: without the bit, the ELSE arm — the Setup's cylspheres / spheres.
        let hit = if d.has_physics_bsp() {
            bodies.overlaps(d.id, d.cell, &Doors::physics_parts(d, rec))
        } else {
            bodies.overlaps_shapes(d.id, d.cell, &Doors::fallback_shapes(d, rec))
        };
        if hit {
            d.ethereal = true;
            d.check_ethereal = true;
            return false;
        }
        d.check_ethereal = false;
        true
    }

    /// **Item RB2** — the ELSE arm's shapes: the Setup's cylspheres, else its spheres, at
    /// the door's frame and `m_scale` (`partcoll::place_setup_shapes` via the record — the arm a
    /// static without a physics BSP takes), in the block frame of its cell.
    fn fallback_shapes(d: &Door, rec: Option<&DynRecord>) -> Vec<Shape> {
        let mut placed = Vec::new();
        if let Some(r) = rec {
            r.place_collision(false, &d.frame, d.scale[0], None, &mut placed);
        }
        placed.iter().map(crate::shadows::shape_of).collect()
    }

    /// Item DS1 — the door's part physics BSPs at their CURRENT pose, in the block frame
    /// of its cell (`combine(object, part, scale)`, as `partcoll::place_parts` composes the
    /// triangles), in part order. Empty for a door without `HAS_PHYSICS_BSP_PS` — that door
    /// takes [`Doors::fallback_shapes`] (item RB2).
    fn physics_parts(d: &Door, rec: Option<&DynRecord>) -> Vec<StaticPart> {
        if !d.has_physics_bsp() {
            return Vec::new();
        }
        // Item ST7c: the RECORD's parts — at the pose `UpdateParts` wrote this quantum —
        // each with its GFXOBJ record's physics (the store's copy).
        rec.map(|r| r.physics_parts(d.scale[0])).unwrap_or_default()
    }

    /// Item DS1 — one tracked door's part physics BSPs at their current pose (the
    /// probe's shapes, [`Doors::physics_parts`]); empty for an unknown id.
    pub fn physics_parts_of(&self, id: u32, records: &HashMap<u32, DynRecord>) -> Vec<StaticPart> {
        self.doors
            .get(&id)
            .map(|d| Doors::physics_parts(d, records.get(&id)))
            .unwrap_or_default()
    }

    /// The door's collision geometry at its current pose, in its block frame —
    /// §3.9's arm by the create's word ([`Door::has_physics_bsp`]).
    fn shapes_of(d: &Door, rec: Option<&DynRecord>) -> Vec<Shape> {
        // Item ST7c: §3.9's arm by the door's word, off its RECORD's parts (the leaf where
        // `UpdateParts` put it) or its record's Setup shapes.
        let mut shapes = Vec::new();
        if let Some(r) = rec {
            r.place_collision(d.has_physics_bsp(), &d.frame, d.scale[0], None, &mut shapes);
        }
        shapes.iter().map(to_physics_shape).collect()
    }

    /// The dynamic-object set for `ac_physics::collide::WorldLandscape`, keyed
    /// by cell — the geometry as it stands **this tick**.
    ///
    /// Keyed by the cell the create filed the door in. That is enough for a
    /// door in a building's interior cell: `collision.md` §3.12(d) grows the
    /// sweep's cell array through the portals, so a body in the room next
    /// door tests this cell's dynamics too (measured, `phys-dyn` [H]).
    pub fn dynamics(&self, records: &HashMap<u32, DynRecord>) -> BTreeMap<u32, Vec<DynObject>> {
        let mut out: BTreeMap<u32, Vec<DynObject>> = BTreeMap::new();
        for d in self.doors.values() {
            let shapes = Doors::shapes_of(d, records.get(&d.id));
            if shapes.is_empty() {
                continue;
            }
            out.entry(d.cell).or_default().push(DynObject {
                id: d.id,
                weenie: Default::default(),
                parent: false,
                // The word the walk reads is the door's OWN — the create's
                // plus the swing's local ETHEREAL_PS (§3.13.1). With this bit
                // and the create's IGNORE_COLLISIONS the walk takes §3.13's
                // silent arm and never reaches these shapes.
                state: d.dyn_state(),
                shapes,
            });
        }
        out
    }

    /// `CPartArray::UpdateParts` for one door: pose the parts at the sequence's
    /// current frame.
    ///
    /// `animpose::pose` is called with an **identity** object frame and unit
    /// scale on purpose, so what it writes is the animation's own `AFrame`s in
    /// object-local space — which is what the record's `update_parts` composes with the
    /// real object frame and scale. Posing into world space here and composing
    /// again there would apply the object frame twice; §3.10's laws 3 and 4
    /// (the `min` bound and the "a missing frame keeps every pose") come free
    /// either way, and they are the reason this calls the shared helper instead
    /// of copying `AFrame`s itself.
    fn pose(&self, d: &mut Door) {
        let Some(seq) = &d.seq else { return };
        let Some((did, frame)) = seq.current() else {
            return;
        };
        let Some(anim) = self.anim(did) else { return };
        let identity = Frame {
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        ac_world::animpose::pose(&identity, &anim, frame as f32, [1.0; 3], &mut d.parts);
    }

    /// §3.6's style for a door: the motion table's **own** `default_style`.
    ///
    /// The create's `style_index` is not carried through this client's object
    /// directory, and §3.6's cycle lookup falls back to `cycles[(default_style,
    /// cmd)]` anyway — which is where the data is: every retail door table keys
    /// its `On`/`Off` cycles under its own default style (`dat-motion` asserts
    /// the key law over all 436 records). Using the table's own answer is the
    /// fallback the spec already specifies, not a guess about the object.
    fn style(table: &MotionTable) -> u32 {
        table.default_style
    }

    fn seed(&self, d: &Door) -> Option<Sequence> {
        let table = d.table.clone()?;
        let anims = &self.anims;
        Sequence::seed(&table, Doors::style(&table), d.command, |did| {
            anims.get(&did.raw())?.as_ref().map(|a| a.num_frames())
        })
    }

    fn assemble(&self, d: &Door, from: u32, to: u32) -> Option<Sequence> {
        let table = d.table.clone()?;
        let anims = &self.anims;
        Sequence::assemble(&table, Doors::style(&table), from, to, |did| {
            anims.get(&did.raw())?.as_ref().map(|a| a.num_frames())
        })
    }

    /// Parse every ANIM this table can name, once.
    fn preload<P: ac_dat::DatSource>(&mut self, portal: &mut P, table: &MotionTable) {
        let dids: Vec<DataId> = table
            .cycles
            .iter()
            .chain(&table.modifiers)
            .chain(table.links.iter().flat_map(|g| &g.entries))
            .flat_map(|m| m.anims.iter().map(|a| a.anim_id))
            .collect();
        for did in dids {
            if self.anims.contains_key(&did.raw()) {
                continue;
            }
            let parsed = read_record(portal, did).and_then(|b| Animation::parse(&b).ok());
            self.anims.insert(did.raw(), parsed.map(Arc::new));
        }
    }

    fn anim(&self, did: DataId) -> Option<Arc<Animation>> {
        self.anims.get(&did.raw()).cloned().flatten()
    }

    fn table<P: ac_dat::DatSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Option<Arc<MotionTable>> {
        if let Some(v) = self.tables.get(&did.raw()) {
            return v.clone();
        }
        let v = read_record(portal, did)
            .and_then(|b| MotionTable::parse(&b).ok())
            .map(Arc::new);
        self.tables.insert(did.raw(), v.clone());
        v
    }
}

fn read_record<P: ac_dat::DatSource>(portal: &mut P, did: DataId) -> Option<Vec<u8>> {
    let entry = portal.lookup(did).ok()??;
    portal.read(&entry).ok()
}

/// `ac_world`'s shape vocabulary into `ac_physics`'. Two crates, one geometry —
/// the conversion lives here rather than in either because `ac-physics` must not
/// grow a dependency it does not have and `ac-world` must not learn about the
/// simulation.
fn to_physics_shape(s: &CollShape) -> Shape {
    match s {
        CollShape::Sphere { center, radius } => Shape::Sphere(Sphere {
            center: glam::Vec3::from_array(*center),
            radius: *radius,
        }),
        CollShape::Cyl {
            low_pt,
            radius,
            height,
            quat,
        } => Shape::Cyl {
            low_pt: glam::Vec3::from_array(*low_pt),
            radius: *radius,
            height: *height,
            // `ac_world`'s quaternion is (w, x, y, z).
            rot: glam::Quat::from_xyzw(quat[1], quat[2], quat[3], quat[0]),
        },
        CollShape::Poly(p) => Shape::Poly(ac_physics::collide::Poly {
            verts: p.verts.map(glam::Vec3::from_array),
            plane: ac_physics::collide::Plane::new(glam::Vec3::from_array(p.normal), p.d),
        }),
    }
}

#[cfg(test)]
mod tests;

//! The local player's DRAWN pose — item C1 (2026-09-16): his part array runs
//! his motion table's cycles and links (`physics/animation.md` §3.15–§3.17,
//! A·R184) and the pose the sequence selects is written to the device every
//! physics step (§3.10, §3.11), the same way a door's or a `MOVEMENT`-arm
//! object's is (`acre::doors`, `acre::motions`).
//!
//! What lives where, per the spec's own split:
//!
//! * the queue, the table arms and the clock — `ac_world::motionqueue` +
//!   `ac_world::seq`, owned by the physics object
//!   (`ac_physics::object::PhysicsObj::motion_interp`) so that
//!   `apply_interpreted_movement`'s four commands come off the SAME raw-state
//!   edges the body moves on (§3.16: *"the pose clock and the position clock
//!   are the same clock"*) and the sequence is clocked inside the physics step;
//! * this module — the records the clock does not hold (the `MTABLE`, every
//!   `ANIM` it names), the object-local part frames `CPartArray::UpdateParts`
//!   writes (§3.10 laws 3 and 4: the tail past the animation's part count keeps
//!   its previous pose, and a missing frame keeps every pose), the composition
//!   the device takes (§3.10.1(c)), a child's frame off the parent's POSED part
//!   (§3.14 `UpdateChild`), and §3.4.2 step 2's hook filter.
//!
//! **Not applied, said here:** the sequence's offset Frame (§3.5's `pos_frames`
//! and `apply_physics`). The body is moved by `ac_physics`' rate path — the run
//! and walk RATES re-verified on 2026-09-16 — and the unified single
//! update §3.16 states is the client ledger's row U42.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ac_dat::animation::{AnimHook, Animation};
use ac_dat::motion::MotionTable;
use ac_dat::setup::{Frame, Location, SetupModel};
use ac_dat::Container;
use ac_types::DataId;
use ac_world::assembly::{assemble_at, combine};
use ac_world::block::CellSource;
use ac_world::motionqueue::MotionInterp;
use ac_world::seq::FrameCrossing;
use glam::Mat4;

/// The player's motion-table records and his part array's object-local pose.
pub struct PlayerPose {
    /// The `MTABLE` DID the create's `PhysicsDesc` carried.
    pub mtable: u32,
    table: Arc<MotionTable>,
    anims: HashMap<u32, Option<Arc<Animation>>>,
    /// The placement-key pose (`CreateSetup`'s 0x65 on the `MOVEMENT` arm,
    /// `world/objects.md` §3.9.1) — what `get_curr_animframe` answers with no
    /// animation current, and the seed of [`Self::parts`].
    seed: Vec<Frame>,
    /// The part frames in OBJECT-LOCAL space as the last `UpdateParts` left
    /// them. Read as well as written (§3.10 laws 3 and 4).
    parts: Vec<Frame>,
    /// `(animation, floored frame)` the parts were last written from; `None`
    /// is the placement pose.
    posed: Option<(u32, i64)>,
}

impl PlayerPose {
    /// Load the table and every `ANIM` it names (§3.5's clamp needs each
    /// record's frame count at assembly time), seed the parts at `placement`
    /// on `setup`, and build the `MotionInterp` the physics object will own.
    pub fn load(
        portal: &mut Container<ac_dat::container::DatFile>,
        mtable: u32,
        setup: &SetupModel,
        placement: u32,
    ) -> Result<(PlayerPose, MotionInterp), String> {
        let did = DataId::new(mtable);
        let bytes = portal
            .record(did)
            .map_err(|e| format!("MTABLE {mtable:#010x}: {e}"))?
            .ok_or_else(|| format!("MTABLE {mtable:#010x}: not in the portal"))?;
        let table = Arc::new(
            MotionTable::parse(&bytes).map_err(|e| format!("MTABLE {mtable:#010x}: {e}"))?,
        );
        let mut anims: HashMap<u32, Option<Arc<Animation>>> = HashMap::new();
        let dids: Vec<DataId> = table
            .cycles
            .iter()
            .chain(table.modifiers.iter())
            .chain(table.links.iter().flat_map(|g| g.entries.iter()))
            .flat_map(|m| m.anims.iter().map(|a| a.anim_id))
            .collect();
        for d in dids {
            anims.entry(d.raw()).or_insert_with(|| {
                let bytes = portal.record(d).ok().flatten()?;
                Animation::parse(&bytes).ok().map(Arc::new)
            });
        }
        let frames: BTreeMap<u32, usize> = anims
            .iter()
            .filter_map(|(did, a)| a.as_ref().map(|a| (*did, a.num_frames())))
            .collect();
        // **Item DG3e (§3.15.8)** — the player's body is moved by the PLAYING
        // animation's `pos_frames` root motion, exactly as every creature's is
        // (§3.16: one class). Attach each anim's per-frame origin so the queue
        // composes it; a rootless link (a stance change — drawing a weapon)
        // moves him zero.
        let roots: BTreeMap<u32, Arc<Vec<[f32; 3]>>> = anims
            .iter()
            .filter_map(|(did, a)| {
                a.as_ref()
                    .and_then(|a| a.pos_frames.as_ref())
                    .map(|pf| (*did, Arc::new(pf.iter().map(|f| f.origin).collect())))
            })
            .collect();
        let seed: Vec<Frame> = assemble_at(setup, placement)
            .map_err(|e| format!("setup {:#010x}: {e}", setup.id.raw()))?
            .parts
            .iter()
            .map(|p| p.frame)
            .collect();
        let mut interp = MotionInterp::new(table.clone(), frames);
        interp.set_roots(roots);
        Ok((
            PlayerPose {
                mtable,
                table,
                anims,
                parts: seed.clone(),
                seed,
                posed: None,
            },
            interp,
        ))
    }

    pub fn table(&self) -> &Arc<MotionTable> {
        &self.table
    }

    /// The `ANIM` record, if the table names it and the portal has it.
    pub fn anim(&self, did: DataId) -> Option<Arc<Animation>> {
        self.anims.get(&did.raw()).cloned().flatten()
    }

    /// How many of the table's animations resolved.
    pub fn anims_loaded(&self) -> usize {
        self.anims.values().filter(|a| a.is_some()).count()
    }

    /// `CPartArray::UpdateParts` (§3.10) for the frame the sequence selects:
    /// `get_curr_animframe` — the animation's `AnimFrame` at `floor(frame_number)`,
    /// or the placement frame with nothing current. Written into the
    /// object-local parts (an identity object frame and unit scale, composed
    /// once with the real frame by [`posed_parts_at`]); a missing frame keeps
    /// every pose (law 4). Returns whether the pose key moved.
    pub fn pose(&mut self, current: Option<(DataId, i64)>) -> bool {
        match current {
            None => {
                if self.posed.is_none() {
                    return false;
                }
                self.parts.clone_from(&self.seed);
                self.posed = None;
                true
            }
            Some((did, frame)) => {
                if self.posed == Some((did.raw(), frame)) {
                    return false;
                }
                let Some(anim) = self.anim(did) else {
                    return false;
                };
                let identity = Frame {
                    origin: [0.0; 3],
                    quat: [1.0, 0.0, 0.0, 0.0],
                };
                ac_world::animpose::pose(&identity, &anim, frame as f32, [1.0; 3], &mut self.parts);
                self.posed = Some((did.raw(), frame));
                true
            }
        }
    }

    /// The object-local part frames as the last pose left them.
    pub fn parts(&self) -> &[Frame] {
        &self.parts
    }

    /// The `(animation, frame)` the parts were last written from.
    pub fn posed(&self) -> Option<(u32, i64)> {
        self.posed
    }

    /// §3.4.2 step 2, `CSequence::execute_hooks` → `CPhysicsObj::add_anim_hook`:
    /// for one frame the clock left, the hooks whose `direction` is 0 or the
    /// play direction. Queued by the caller; run on the object's tick
    /// (`acre::particles::EffectsWorld::tick`, pass 2).
    pub fn hooks_for(&self, c: &FrameCrossing) -> Vec<AnimHook> {
        let Some(anim) = self.anim(c.anim) else {
            return Vec::new();
        };
        let Some(frame) = anim.part_frame(c.frame) else {
            return Vec::new();
        };
        frame
            .hooks
            .iter()
            .filter(|h| h.direction == 0 || h.direction == c.dir)
            .cloned()
            .collect()
    }
}

/// The part frames posed, composed with the object frame — `physics/
/// animation.md` §3.10.1(c), `combine(objFrame, animFrame[i], scale)`, the pose
/// `CPartArray::UpdateParts` leaves in `part[i].pos.frame`. The ONE composition
/// behind the device write and behind what a child reads off its parent's
/// POSED part (§3.14) — `acre::motions::Motion::posed_parts_at`'s body.
pub fn posed_parts_at(frame: &Frame, local: &[Frame], scale: f32) -> Vec<Frame> {
    local
        .iter()
        .map(|p| combine(frame, p, [scale; 3]))
        .collect()
}

/// The pose as the device takes it — `Motion::drawn_transforms`'s pair per
/// part: `model_to_world_ac(world, part scale)` and the rotation alone.
pub fn drawn_transforms(
    world: &[Frame],
    part_scales: &[[f32; 3]],
    scale: f32,
) -> Vec<(Mat4, Mat4)> {
    world
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let s = part_scales.get(i).copied().unwrap_or([scale; 3]);
            (
                ac_render::convert::model_to_world_ac(w, s),
                ac_render::convert::model_rotation(w),
            )
        })
        .collect()
}

/// `CPhysicsObj::UpdateChild`'s base and composition (§3.14): the parent's
/// POSED part `part_number` (or the parent's own frame when out of range),
/// then `Frame::combine(base, holding_frame)` — the two-argument overload, no
/// scale. `acre::scene::child_frame`'s arithmetic over live parts.
pub fn child_frame(parent_frame: &Frame, parent_parts: &[Frame], loc: &Location) -> Frame {
    let base = parent_parts
        .get(loc.part_id as usize)
        .copied()
        .unwrap_or(*parent_frame);
    combine(&base, &loc.frame, [1.0; 3])
}

/// **Item D1 — `UpdateChild` for ONE wielded child, whoever the wielder is.**
/// `physics/animation.md` §3.14: the child's frame off the parent's POSED
/// part and the holding frame ([`child_frame`]), then the child's own parts
/// off its rest pose at its placement key (`posed_parts_at`, §3.10.1(c)) —
/// `(child_frame, child world part frames)`, the pair the device is written
/// with AND the pair the child's emitters read (`render/particles.md` §3.3,
/// §3.5: `start_frame = parent.part[part_index].pos.frame`). The ONE body
/// behind the player's child loop (`App::pose_player_body`), a tracked
/// creature's (`App::pose_tracked_children`) and the check that stands both
/// wielders side by side (`cargo xtask weapon-frost`). Before D1 the two
/// loops each ran these two calls and only the player's recorded the result
/// where an emitter could read it.
pub fn child_pose(
    parent_frame: &Frame,
    parent_parts: &[Frame],
    loc: &Location,
    rest: &[Frame],
    scale: f32,
) -> (Frame, Vec<Frame>) {
    let cf = child_frame(parent_frame, parent_parts, loc);
    let cw = posed_parts_at(&cf, rest, scale);
    (cf, cw)
}

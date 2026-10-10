//! Every OTHER creature runs its motion table — item C4 (2026-09-16).
//!
//! `physics/animation.md` §3.16: *"the local player and a `0xF74C` meet at
//! `MovementManager::PerformMovement`; below it he is any creature"*. So a
//! stranger owns what the player owns since C1: a `MotionTableManager` and its
//! `CMotionInterp` FIFO (`ac_world::motionqueue::MotionInterp`) over her OWN
//! `MTABLE` (the one her create's `PhysicsDesc` carries — `movement.md` §3.10),
//! clocked once per physics step (`animation.md` §3.11: `CPhysics::UseTime`
//! walks every object; `frame.md` §3.4's chunking per object —
//! `ac_physics::time::Stepper`), her pose the sequence's `AnimFrame` at
//! `floor(frame_number)` (§3.10), her hooks queued as her frames are crossed
//! (§3.4.2).
//!
//! What drives her: the create's `MOVEMENT` arm (`messages-inbound.md` §3.7.4
//! field 3 → `unpack_movement`, `movement.md` §3.10: *"the style is applied
//! first (a `DoMotion(style)` when it differs from the current one)"*, then the
//! type-0 state through `move_to_interpreted_state`), and every later `0xF74C`
//! / `0xF619` addressed to her — the same `move_to_interpreted_state`: the
//! state re-applied through `apply_interpreted_movement`'s four-command shape
//! (§3.16, three shapes), then `commands[]` walked *"accepting only actions
//! whose 15-bit stamp is newer than `server_action_stamp` (window 0x4000) —
//! and, on a player, only non-autonomous ones"* (§3.17(d)): **no autonomous
//! gate for a stranger**. A stop is `Ready` on both queues (§3.15.2), so a
//! stranger who stops after a run plays the link-out and the idle cycle — never
//! a frozen run frame (the retail witness of 2026-09-16).
//!
//! **Item DG3b — §3.11 server-position smoothing, the ordinary path.** DG3
//! re-placed every creature at the wire's `Position` EVERY frame
//! (`observe`'s tracked branch), which is `SetPositionSimple` — §3.11's BLIP,
//! reserved for a stalled node or a correction beyond the blip distance — used
//! as the ordinary path: a staircase twice a second, and a turning NPC whose
//! heading was reset to the (stale) wire quaternion every frame while its turn
//! footwork played. Built: a received `0xF748` no longer snaps. When a §3.8
//! node (a MoveTo or a turn) is active, the CLIENT PREDICTION owns the position
//! and heading, integrated at her own clock; §3.11 only BLIPS when the wire
//! diverges past `BLIP_DISTANCE` or when a node stalls four times. When NO §3.8
//! node is active (a stranger walking by state, a nudged NPC), §3.11's node
//! walks her toward the received `Position` at `max_speed · dt`
//! (`get_max_speed`), a node within `DESIRED_DISTANCE` (0.05 m) completing.
//! Shared by every remote object.
//!
//! **Item DG3 — the server-driven MoveTo runs for her too.** A chasing monster
//! is moved by the server's `MoveToObject` (`movement.md` §3.10 type 6), and
//! §3.8's machine is what turns that into movement: a node queue whose move node
//! issues `WalkForward`/`RunForward` at the wire's `my_run_rate`, so the body
//! both TRAVELS and ANIMATES. §3.16: *"the local player and a `0xF74C` meet at
//! `MovementManager::PerformMovement`; below it he is any creature"* — so she
//! owns the same `Sim` (a `MoveToManager` + a `PhysicsObj`) the player's
//! `MoveDriver` does, and the SAME body applies every `0xF74C`
//! (`acre::movement::apply_movement_body`, with the player's autonomous
//! filter off). Motion-only: no collision surface, so she integrates the
//! animation's root motion (`animation.md` §3.5) and every `0xF748` re-places
//! her (`SetPositionSimple`, §3.11's blip-to-newest — the stated fallback for
//! other objects; the InterpolationManager's sub-step blend is depth-limited in
//! §3.11 and left there). Her rates are her OWN table's (§3.5's law over its
//! `MotionData` + `pos_frames`, `ac_physics::rates::RateTable`), never the
//! human table's.
//!
//! The player is excluded: his path is `ac_physics::object::PhysicsObj` +
//! `acre::playerpose` (the same bodies, on his simulated object). Doors are
//! `acre::doors`, keyed on `BF_DOOR`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ac_dat::animation::{AnimHook, Animation};
use ac_dat::motion::MotionTable;

/// **Item MM4** — the record stores a motion read goes through: the portal DAT (per-read
/// handle) and the one `MeshCache`, whose ANIM / MTABLE caches hold the records under
/// `world/memory.md` §3.2 S1's law.
pub struct Records<'a> {
    pub portal: &'a mut crate::scene::DatSlot,
    pub cache: &'a mut ac_world::block::MeshCache,
}

impl<'a> Records<'a> {
    /// The two parts off one `Dats`.
    pub fn of(dats: &'a mut crate::scene::Dats) -> Records<'a> {
        let d = dats.parts_mut();
        Records {
            portal: d.portal,
            cache: d.mesh_cache,
        }
    }
}
use ac_dat::setup::Frame;
use ac_physics::rates::{Rate, RateTable};
use ac_physics::sim::Sim;
use ac_proto::movement::{InterpretedMotionStateWire, MovementBody, MovementEvent};
use ac_types::position::Position;
use ac_types::DataId;
use ac_world::assembly::{assemble_at, PLACEMENT_MEASURE};
use ac_world::block::PortalSource;
use ac_world::motionqueue::MotionInterp;
use ac_world::seq::Sequence;

/// **Item DG3b — §3.11's smoothing constants** (`movement.md` §3.11; the
/// distances CONFIRMED §6 [A]).
// Item CO2: `GetAutonomyBlipDistance` is `movement.md` §3.11's four-constant
// table (A·R204) — `ac_physics::object::autonomy_blip_distance` — measured
// from the newest queued destination. DG3b's 1.0 m stand-in is retired (and
// the player's own 1.0 m `SYNC_RADIUS` with it, item SY1).
const DESIRED_DISTANCE: f32 = 0.05;
const MIN_DISTANCE_TO_REACH: f32 = 0.2;
const FAIL_STRIKES: u8 = 4;

/// **Item OB1 — one line per placement, naming its CALLER** (`physics/remote-objects.md`
/// §3.1 step 5: `enter_world`'s is the create's ONLY placement; §5: the blip is the only
/// other): requested → placed, the push-out, the snap, the ring, why the spot itself was
/// refused (the environment, or the body that blocked it), contact, pass / fail.
pub fn log_placement(caller: &str, id: u32, state: u32, rep: &ac_physics::object::Placement) {
    let (q, p) = (rep.requested, rep.placed);
    let spot = match (rep.spot_blocked, rep.spot_blocker) {
        (_, Some(b)) => format!("spot refused by object {b:#010x}"),
        (true, None) => "spot refused by the environment".to_string(),
        (false, None) if rep.ring == 0 => "spot free".to_string(),
        (false, None) => "spot refused".to_string(),
    };
    println!(
        "placement: {id:#010x} by {caller} state {state:#x} requested {:#010x} [{:.3} {:.3} {:.3}] placed {:#010x} [{:.3} {:.3} {:.3}] pushed {:.3} snapped {:.3} ring {} heading {} {spot} contact {} — {}",
        q.objcell.raw(),
        q.frame.origin.x,
        q.frame.origin.y,
        q.frame.origin.z,
        p.objcell.raw(),
        p.frame.origin.x,
        p.frame.origin.y,
        p.frame.origin.z,
        rep.pushed,
        rep.snapped,
        rep.ring,
        rep.heading,
        rep.contact,
        if !rep.initial_env_ok {
            "FAILED (the environment probe)"
        } else if !rep.free {
            "FAILED (no free spot in the spiral)"
        } else {
            "placed"
        }
    );
}

/// **Item OB1** — does the collision surface hold `pos`'s cell (the landcell for an
/// outdoor id, the EnvCell otherwise)? `physics/remote-objects.md` §3.2: `AdjustPosition`
/// finds the cell from the point, and none leaves the object in no cell; the placement
/// never runs on a cell the surface cannot test.
pub fn cell_held(land: &dyn ac_physics::collide::Landscape, pos: &Position) -> bool {
    let id = pos.outside_cell_id().unwrap_or(pos.objcell.raw());
    land.cell(id).is_some() || land.env_cell(pos.objcell.raw()).is_some()
}

/// **Item OBJM4 — what one `SetPosition` left** (`physics/remote-objects.md` §3.5 PRECISION
/// A·R485; `world/objects.md` §3.8.1 "The drain's order, and a refused re-entry"). The one
/// answer every placement body gives ([`Motions::place_object`], `Bodies::place`), read by
/// the caller that files the shadows and the cell list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceOutcome {
    /// Adopted whole on the call: in this cell (`change_cell`), its frame set
    /// (`set_frame` → `CPartArray::SetFrame`); the shadows are the caller's, from the same
    /// placement.
    Placed(u32),
    /// The probe refused it (`CheckPositionInternal` 0 → `handle_all_collisions`, return 2 / 4):
    /// nothing written — the cell it had, it keeps; one with no cell stays with none.
    Refused,
    /// The requested cell is not on the surface (`AdjustPosition` found none): no placement
    /// ran; the object has no cell.
    NoCell,
}

impl PlaceOutcome {
    /// The placed cell, if the placement was adopted.
    pub fn placed_cell(self) -> Option<u32> {
        match self {
            PlaceOutcome::Placed(c) => Some(c),
            _ => None,
        }
    }
}

/// Item OB1 — the placement line for an object whose cell the surface does not hold:
/// no placement ran, it has no cell (§3.5).
pub fn log_unheld(caller: &str, id: u32, state: u32, pos: &Position) {
    let o = pos.frame.origin;
    println!(
        "placement: {id:#010x} by {caller} state {state:#x} requested {:#010x} [{:.3} {:.3} {:.3}] — its cell is not on the collision surface: NOT placed, no cell",
        pos.objcell.raw(),
        o.x,
        o.y,
        o.z
    );
}

/// The wire's cell + block-local `Frame` as a physics `Position` (item DG3).
fn position_of(cell: u32, frame: &Frame) -> Position {
    let q = frame.quat;
    Position::new(
        ac_types::LandcellId(cell),
        ac_types::frame::Frame::new(
            glam::Vec3::from(frame.origin),
            ac_types::frame::Quat::new(q[0], q[1], q[2], q[3]),
        )
        .unwrap_or_else(|| ac_types::frame::Frame::from_origin(glam::Vec3::from(frame.origin))),
    )
}

/// A `MotionData` key stores only the style's LOW word (`dat/motion.md` §3.2.1's
/// `<< 16`). Recover the full style word (`0x8000_003D` from `0x003D`) by
/// matching it against the table's known styles; unmatched keeps the low word.
fn restyle(low: u32, table: &MotionTable) -> u32 {
    if table.default_style & 0xFFFF == low {
        return table.default_style;
    }
    for (s, _) in &table.style_defaults {
        if s & 0xFFFF == low {
            return *s;
        }
    }
    low
}

/// The command's SERIAL (low 16 bits) — how `MotionData` is keyed
/// (`dat/motion.md` §3.2.1: the style's low word packs into bits 16-23, the
/// serial into 0-15). `RateTable::ground_rate` masks the full command word to
/// this before the lookup, so the two agree.
fn full_cmd(cmd: u32) -> u32 {
    cmd & 0xFFFF
}

/// A type-0 state holding only a style and a forward index (`movement.md`
/// §3.3's defaults for the rest) — what a gate that reduced a create to the
/// two indices hands `Motions::observe`.
pub fn state_from_indices(
    style_index: Option<u16>,
    forward_index: Option<u16>,
) -> InterpretedMotionStateWire {
    InterpretedMotionStateWire {
        bits: 0,
        style_index,
        forward_index,
        sidestep_index: None,
        turn_index: None,
        forward_speed: None,
        sidestep_speed: None,
        turn_speed: None,
        commands: Vec::new(),
    }
}

/// **The create's `MOVEMENT` payload as `unpack_movement`'s body** (`movement.md` §3.10's
/// carrier table row 2: the flag-3 byte string IS the payload) — the ONE reduction every
/// create takes, a creature's ([`Motions::observe_body`]) and the player's own (item PCRE1,
/// `play/world.rs` `build_player_body`). `header` is the directory's style index (the
/// state's own, else the payload header's); `body` the decoded payload body, ANY type —
/// item PCRE3: a type 6–9 (MoveTo / TurnTo) body passes whole (§3.10 ¶"A type 6–9 create
/// body starts its manager at the create"). `None` when the create carried neither.
pub fn create_movement_body(
    header: Option<u16>,
    body: Option<&MovementBody>,
) -> Option<MovementBody> {
    match body {
        Some(MovementBody::InterpretedState { state, .. }) => {
            // Inject the header style when the state omits it (§3.10 row 0).
            let mut st = state.clone();
            st.style_index = st.style_index.or(header);
            Some(MovementBody::InterpretedState {
                state: st,
                sticky_gid: None,
            })
        }
        Some(other) => Some(other.clone()),
        None => header
            .and_then(ac_physics::command::resolve_index)
            .map(|cmd| MovementBody::InterpretedState {
                state: state_from_indices(Some(ac_physics::command::pack_index(cmd)), None),
                sticky_gid: None,
            }),
    }
}

/// One posed creature.
#[derive(Debug, Clone)]
pub struct Motion {
    pub id: u32,
    pub setup: u32,
    /// The cell the object stands in and the create's frame, block-local —
    /// refreshed from the directory every tick, so a posed object that is
    /// moved by a `0xF748` keeps its animation.
    pub cell: u32,
    pub frame: Frame,
    pub scale: [f32; 3],
    /// The style and the forward command last APPLIED to her motion — read
    /// from her interpreted state each step (`movement.md` §3.3). With a MoveTo
    /// running these are what §3.8's move node issued (a walk/run cycle).
    pub style: u32,
    pub command: u32,
    /// **Item DG3** — her `MoveToManager` + `PhysicsObj`, motion-only (no
    /// landscape). The MoveTo machine drives it; the animation lives on
    /// `sim.obj.motion_interp`; her drawn `frame`/`cell` are synced from
    /// `sim.obj.position` each step.
    sim: Sim,
    /// **Item CO5f** — her creation sequence (`collision.md` §3.15.6): "a new
    /// node is pushed at the FRONT of its bucket chain", so within one GUID
    /// bucket the sweep steps the newest first. Ascending from 1; the local
    /// player is the oldest node (0).
    seq: u64,
    /// Item CO5g's sabotage (`Motions::sabotage_surviving_normal`): the last
    /// normal she carried, restored when the transition cleared it.
    kept_normal: Option<glam::Vec3>,
    /// Item CO5h (the instrument): when her last stick lapsed (any unstick
    /// row), `None` while stuck or never stuck — so the player's step line can
    /// say `lapsed since` for an inert blocker.
    unstuck_at: Option<f64>,
    /// Item CO5c (reporting): the physics quanta her last [`Motions::step`] ran.
    stepped: usize,
    /// **Item DG3b** — the `position_updates` count of the last `0xF748` this
    /// creature processed, so a repeated directory read is not a new node.
    recv_updates: u32,
    /// **Item DG3b** — §3.11's interpolation node: the latest received
    /// `Position` she is walking toward, when no §3.8 node is steering her.
    /// `None` once she reaches it (within `DESIRED_DISTANCE`) or blips to it.
    target: Option<Position>,
    /// **Item DG3b** — §3.11's 4-strike fail counter: a new position arriving
    /// while the old node is still ≥ `MIN_DISTANCE_TO_REACH` away is a stall;
    /// the fourth blips her to the newest.
    strikes: u8,
    /// **Item DG3b** — the frame clock at her last [`Motions::step`], for
    /// §3.11's per-frame `dt` (the render frame, not the physics quantum).
    last_now: f64,
    /// **Item DG9 (`movement.md` §3.11.1)** — `keep_heading` for the CURRENT
    /// interpolation node: `is_moving_to()` evaluated at the instant the `0xF748`
    /// that set [`Self::target`] was received. `true` skips the received heading
    /// (a MoveTo/TurnTo node owns it) and zeroes the per-step offset's rotation;
    /// `false` applies the received heading. **NOT a permanent latch** — DG3b's
    /// `node_owns_heading` (a node owning the heading FOREVER after it ran) was
    /// the DG9 defect: it discarded the `0xF748`s that aim an attacking creature
    /// (§3.11.1: 100 % of attacks carry one, the §3.8 node owns the heading only
    /// while it RUNS). In this client the interpolation node is only ever set
    /// when no §3.8 node is running, so this is structurally `false`; it is kept
    /// as the field §3.11.1 names, and its `true` arm (a `0xF748` queued WHILE a
    /// node runs, which this client applies via the node instead) is the STOP.
    keep_heading: bool,
    /// `CMotionInterp::server_action_stamp` (§3.10 row 0) — `None` before the
    /// first accepted action (the ctor's value is not in the spec; C2's reading).
    action_stamp: Option<u16>,
    /// The part frames in object-local space — seeded from placement key 0x65
    /// (fallback 0), then written by the animation. Read as well as written:
    /// `animation.md` §3.10 laws 3 and 4 preserve what is already there.
    parts: Vec<Frame>,
    /// The frame last posed, so a re-pose is only written when the clock moved
    /// the sequence onto a new integer frame.
    posed_frame: i64,
    posed_anim: u32,
    /// Item MM4: this creature's links on its table's ANIM records (`world/memory.md` §3.2
    /// S1): the `Arc`s the store counts; dropped with the creature.
    anims: HashMap<u32, Arc<Animation>>,
    /// **Item DG9's sabotage** (`parity remote-heading` only): DG3b's permanent
    /// `node_owns_heading` latch — once a §3.8 node has run, keep its heading
    /// FOREVER, discarding every later `0xF748`'s heading. Set by
    /// [`Motions::on_movement`] when `Motions::pre_dg9_latch` is armed, cleared
    /// on a blip. Production leaves it false (`keep_heading` is per received
    /// position instead).
    latched: bool,
    /// **Item RC1** — `enter_world`'s placement FAILED (`remote-objects.md` §3.5): the
    /// object has no cell — neither updated nor drawn — until its next `0xF748`, which
    /// takes `MoveOrTeleport`'s teleport arm, a sliding placement at the new spot.
    pub unplaced: bool,
}

impl Motion {
    /// Item QM1 (reporting): her `CONTACT` transient.
    pub fn body_contact(&self) -> bool {
        self.sim.obj.contact()
    }

    /// Item CO5 (reporting): her interpolation queue.
    pub fn interpolation(&self) -> Option<&ac_physics::interp::Interpolation> {
        self.sim.obj.interp.as_ref()
    }

    /// Item CO5 (reporting): her last physics step's verdict.
    /// Item CO5f (the harness's use): her own body — the Setup's spheres and
    /// step heights her transition runs with (§3.15.10 (a)).
    pub fn body(&self) -> &ac_physics::collide::Body {
        &self.sim.obj.body
    }

    pub fn last_step(&self) -> &ac_physics::object::StepVerdict {
        &self.sim.obj.last_step
    }

    /// Item CO5 (reporting): the interpolation offset her last quantum applied
    /// (after the leash), and the placements her object has run.
    pub fn last_interp_offset(&self) -> glam::Vec3 {
        self.sim.obj.last_interp_offset
    }

    pub fn placements(&self) -> u32 {
        self.sim.obj.placements
    }

    pub fn last_placement(&self) -> Option<ac_physics::sim::Placement> {
        self.sim.obj.last_placement
    }

    /// Item CO5 (reporting): her sim's own position.
    pub fn sim_position(&self) -> Position {
        self.sim.obj.position
    }

    /// Item CO5c (reporting): her sticky manager, the sticky offset her last
    /// quantum applied, her leash, and whether she is stuck.
    /// Item CO5f (the harness's use): the sliding normal she carries into her
    /// next quantum (§3.4.1's `CPhysicsObj+0x144`), `None` when the `SLIDING`
    /// transient is clear.
    pub fn sliding_normal(&self) -> Option<glam::Vec3> {
        self.sim.obj.sliding_normal
    }

    pub fn sticky(&self) -> Option<&ac_physics::sticky::Sticky> {
        self.sim.obj.sticky.as_ref()
    }

    pub fn last_sticky_offset(&self) -> glam::Vec3 {
        self.sim.obj.last_sticky_offset
    }

    /// Item CO5h: the playing animation's root motion her last quantum applied
    /// (world), the third part of the step beside interp and sticky.
    pub fn last_root_offset(&self) -> glam::Vec3 {
        self.sim.obj.last_root_offset
    }

    /// Item QM1: the offset frame the transition was asked to walk this
    /// quantum (world) and the writer that produced it — never a sum.
    pub fn last_offset(&self) -> glam::Vec3 {
        self.sim.obj.last_offset
    }
    pub fn last_offset_writer(&self) -> ac_physics::object::OffsetWriter {
        self.sim.obj.last_offset_writer
    }

    pub fn constraint(&self) -> &ac_physics::interp::Constraint {
        &self.sim.obj.constraint
    }

    pub fn is_stuck(&self) -> bool {
        self.sim.obj.is_stuck()
    }

    /// Item CO5c (reporting): the physics quanta her last step ran (0 when the
    /// 30 Hz sweep gate stayed shut that frame).
    pub fn stepped(&self) -> usize {
        self.stepped
    }

    /// **Item DG3** — apply one `0xF74C` body to her Sim through the shared
    /// player/creature path (`apply_movement_body`, autonomous filter off).
    /// `style_index` is the payload header's style word (item STYLE1: `unpack_movement`'s
    /// one `DoMotion(style)` runs for her as for the player, §3.4 A·R497).
    /// `target` is the followed object's known position, when the caller has it.
    fn apply(
        &mut self,
        style_index: Option<u16>,
        body: &MovementBody,
        target: Option<crate::movement::MoveTarget>,
    ) {
        crate::movement::apply_movement_body(
            &mut self.sim,
            style_index,
            body,
            target,
            &mut self.action_stamp,
            false,
        );
        // DG9 (§3.11.1): a §3.8 node owns the heading only WHILE it runs
        // (`is_moving_to()`), not after — no permanent latch. The interpolation
        // node reads `keep_heading` at receive time; nothing to set here.
    }

    /// §3.11 `SetPositionSimple`: adopt the wire's cell + frame (velocity
    /// cleared), keeping her animation and any running MoveTo.
    fn place(&mut self, cell: u32, frame: Frame) {
        // §3.11.2(h): a teleport unsticks.
        self.sim.obj.unstick(ac_physics::sticky::Unstick::ExitWorld);
        self.sim.obj.position = position_of(cell, &frame);
        self.sim.obj.velocity = glam::Vec3::ZERO;
        self.keep_heading = false;
        self.latched = false;
        self.cell = cell;
        self.frame = frame;
    }

    /// The part frames as the last pose left them, object-local.
    pub fn parts(&self) -> &[Frame] {
        &self.parts
    }

    /// Her queue (§3.15–§3.16) — `sim.obj.motion_interp`, always present (it is
    /// attached in [`Motions::observe`]).
    fn mi(&self) -> &MotionInterp {
        self.sim.obj.motion_interp.as_ref().expect("motion interp")
    }

    /// The ANIMATION's part frames, object-local — `Some` exactly when the
    /// sequence has a current node (`physics/animation.md` §3.10).
    pub fn animation_parts(&self) -> Option<&[Frame]> {
        self.mi().seq.node_index()?;
        Some(&self.parts)
    }

    pub fn frame_number(&self) -> f32 {
        self.mi().seq.frame_number()
    }

    /// The sequence, for the debug line's `seq` fields.
    pub fn sequence(&self) -> Option<&Sequence> {
        Some(&self.mi().seq)
    }

    /// Her queue, for a gate.
    pub fn interp(&self) -> &MotionInterp {
        self.mi()
    }

    /// **Item DG3** — is a MoveTo running for her?
    pub fn moving_to(&self) -> bool {
        !self.sim.moveto.is_idle()
    }

    /// **Item DG3d** — the turn command she is being steered by (§3.8's auxiliary
    /// turn, or a turn node), 0 when none.
    pub fn turn_command(&self) -> u32 {
        self.sim.obj.interpreted.turn_command
    }

    /// **Item DG3e's sabotage** (`parity root-motion` only): apply the pre-DG3e
    /// per-command AVERAGE velocity every step even while a rootless link plays.
    pub fn arm_dg3e_sabotage(&mut self, on: bool) {
        self.sim.obj.sabotage_command_velocity = on;
    }

    /// **Item DG3e** — the y component of the physics sequence velocity (the
    /// RateTable-derived per-command constant our `apply_physics` applies each
    /// step); the STEP 1 measurement reads it beside the playing animation's own
    /// `pos_frames` root motion.
    pub fn sequence_velocity_y(&self) -> f32 {
        self.sim.obj.sequence.velocity.y
    }

    /// The animation playing and the integer frame within it.
    pub fn playing(&self) -> Option<(DataId, i64)> {
        self.mi().current()
    }

    /// The pose as the device takes it — exactly `Door::drawn_transforms`:
    /// `combine(object, part, scale)` then the part's own scale, block-local.
    /// **In the block the DEVICE holds this object's slots in** (item BD-A,
    /// `render/camera.md` §3.13.2). `pose_block` is the cell the object was
    /// UPLOADED under (`DrawItem::block`, what `App::dyn_uploaded` records).
    ///
    /// There is deliberately no "just use my own frame" overload any more.
    /// [`Self::frame`] is the wire's `Position`, block-local to the cell the
    /// object stands in NOW, and `App::update_motions_and_bodies` refreshes it
    /// every tick — so handing it straight to the device is correct only until
    /// the object crosses a landblock, and then draws it exactly `k·192` m from
    /// its body. `App::pose_doors` did exactly that: `cargo xtask bd-probe`
    /// measured **192.000 m** on a stranger walking out of `0xA9B3` into
    /// `0xA9B4`, held until the 250 ms `pose_movers` beat rebased her. Taking
    /// the block as an argument is what stops a caller forgetting.
    pub fn drawn_transforms_in(
        &self,
        pose_block: u32,
        part_scales: &[[f32; 3]],
    ) -> Vec<(glam::Mat4, glam::Mat4)> {
        self.drawn_transforms_with(
            &ac_render::space::frame_in_block(pose_block, self.cell, &self.frame),
            part_scales,
        )
    }

    /// [`Self::drawn_transforms`] composed with a caller-supplied object frame —
    /// the frame REBASED into the block the object was uploaded under, for a
    /// mover (`App::pose_movers`): `physics/animation.md` §3.10.1(c),
    /// `combine(objFrame, animFrame[i], scale)` recomputed absolutely every
    /// step, whichever frame the object stands at.
    pub fn drawn_transforms_with(
        &self,
        frame: &Frame,
        part_scales: &[[f32; 3]],
    ) -> Vec<(glam::Mat4, glam::Mat4)> {
        crate::playerpose::drawn_transforms(&self.posed_parts_at(frame), part_scales, self.scale[0])
    }

    /// The part frames the animation has posed, composed with the object
    /// frame `frame` — `physics/animation.md` §3.10.1(c) `combine(objFrame,
    /// animFrame[i], scale)`, the pose `CPartArray::UpdateParts` leaves in
    /// `part[i].pos.frame`. The ONE composition behind the device write
    /// ([`Self::drawn_transforms_with`]) and behind what a child reads off its
    /// parent's POSED part (§3.14: an emitter's `start_frame`, item PS2g) —
    /// `acre::playerpose::posed_parts_at`, the player's body too.
    pub fn posed_parts_at(&self, frame: &Frame) -> Vec<Frame> {
        crate::playerpose::posed_parts_at(frame, &self.parts, self.scale[0])
    }

    /// A fingerprint of the current pose (the command and the integer frame),
    /// so a caller re-uploading per frame writes only when the pose moved.
    pub fn pose_key(&self) -> (u32, u64) {
        (
            self.command,
            ((self.posed_anim as u64) << 32) | (self.posed_frame as u64 & 0xFFFF_FFFF),
        )
    }
}

/// Every posed creature the client tracks.
#[derive(Default)]
pub struct Motions {
    /// **Item TOUCH2** — the tracked bodies owed a `play_default_script` by the folded
    /// `DoCollision` body (`physics/collision.md` §3.14.4: an environment report or a
    /// missile's Atk report under the body's `SCRIPTED_COLLISION_PS`), one entry per call,
    /// in step order. Taken by [`Self::take_default_script_plays`].
    default_script_plays: Vec<u32>,
    /// **Item FT2b** — the tracked bodies whose step changed their cell this sweep
    /// (`physics/quantum.md` §3.6: the step's `SetPositionInternal` adopts the new cell), in
    /// step order — the event of their no-cell arm ([`crate::objmaint`]) and of a mover's
    /// regroup. Taken by [`Self::take_cell_changes`]. Item OBJM4: a PLACEMENT's adoption
    /// (the create's `enter_world`, a gate 2 / 3 teleport arm, the drain's re-entry) is
    /// pushed too — the cell list's event.
    cell_changes: Vec<u32>,
    /// **Item OBJM4** — bumped whenever a placement flips a body's `unplaced` (the dynamics
    /// snapshot drops a body with no cell, `remote-objects.md` §3.5 PRECISION A·R485).
    unplaced_rev: u64,
    motions: BTreeMap<u32, Motion>,
    /// **Item FX10 — THE loaded landscape** (`world/cells.md` §3.8.1, A·R434: one
    /// `CLandBlock` set, one surface; `world/objects.md` §3.8.1: a remote object is re-celled
    /// in the ONE world). Every placement of a tracked body reads it — the create's, the
    /// `0xF748` teleport arm's (gates 2 / 3, W1's re-entered body) — and every step's
    /// same-tick overlay wraps it. Set by the App from the residency's handle before the
    /// frame's positions ([`Motions::set_landscape`]) and by [`Motions::adopt_landscape`].
    land: Option<Arc<dyn ac_physics::collide::Landscape + Send + Sync>>,
    /// Objects refused once (no Setup, no table, no cycle) — not retried every
    /// tick.
    refused: std::collections::BTreeSet<u32>,
    /// **Item RB2** — a weenie handed over before its object is tracked
    /// ([`Motions::set_weenie`] ahead of [`Motions::observe`]): `remote-objects.md` §3.1
    /// step 2 attaches the weenie BEFORE `set_description`, so the create's movement
    /// meets `IsCreature` (step 3's `contact_allows_move`).
    pending_weenie: HashMap<u32, ac_physics::collide::Weenie>,
    /// **Item PCRE2** — the create's `autonomous` word handed over before its object is
    /// tracked ([`Motions::set_create_autonomous`] ahead of [`Motions::observe`]):
    /// `set_description` writes +0xCC BEFORE it applies the payload (`movement.md` §3.10's
    /// fresh row, A·R498). Absent ⇒ 0.
    pending_autonomous: HashMap<u32, bool>,
    /// **Item DG3's sabotage knob** (`parity npc-moveto` only): drop a
    /// creature's MoveTo/TurnTo bodies, as before DG3 — she then travels by the
    /// wire with no locomotion cycle. Production leaves it false.
    pub pre_dg3_ignore_moveto: bool,
    /// **Item DG3b's sabotage knob** (`parity remote-smoothing` only): the
    /// pre-DG3b blip-as-ordinary-path — every received `0xF748` snaps her to
    /// the wire (`SetPositionSimple`) instead of §3.11's node walk. Production
    /// leaves it false.
    pub pre_dg3b_blip_each_update: bool,
    /// **Item DG3b's sabotage knob** (the un-turning arm): even while a §3.8
    /// turn node is steering her heading, force it back to the wire's each
    /// received position — the pre-DG3b per-frame reset. Production false.
    pub pre_dg3b_reset_heading: bool,
    /// **Item DG3c's sabotage knob** (`parity npc-moveto`'s TurnToObject arm):
    /// apply a `TurnToObject`/`MoveToObject` with the target UNRESOLVED, as
    /// before DG3c — the turn then takes §3.10 row 8's unknown-gid fallback and
    /// faces the packet's `desired_heading` (0.0 = north) instead of the bearing
    /// to the object. Production leaves it false.
    pub pre_dg3c_packet_heading: bool,
    /// **Item DG9's sabotage knob** (`parity remote-heading` only): reinstate
    /// DG3b's permanent `node_owns_heading` latch — a §3.8 node that has run owns
    /// the heading forever, so an attacking creature stays stuck on its old
    /// bearing and the aiming `0xF748`s are dropped. Production leaves it false.
    pub pre_dg9_latch: bool,
    /// **Item CO5's sabotage knob** (`parity ring-opens` only): DG3b's node
    /// walk — the origin moved straight toward the received position with NO
    /// transition (`smooth`), the 4-strike counter, and a raw teleport onto the
    /// newest position on the fourth strike. A creature walked that way passes
    /// through bodies, and a ring of creatures at contact never opens.
    /// Production leaves it false.
    pub pre_co5_smooth: bool,
    /// **Item CO5b — the jam instrument.** When on, every creature within
    /// [`JAM_LOG_RANGE`] of the player prints one line per received `0xF748`
    /// (the gate it took), one per `0xF74C`, and one per interp state change
    /// (node reached / failed / blip, a MoveTo node's begin / end) — grep-able
    /// by gid, into the per-launch console log (item CL1).
    pub jam_log: bool,
    /// **Item TP4, the sabotage arm** — the client's own pre-TP4 path behind a
    /// name: [`Motions::forget`] does nothing, so a body survives every one of
    /// `world/objects.md` §3.8.1's deletion entry points exactly as it did
    /// before TP4 (the directory dropped the object and the draw and collision
    /// lists followed it, but this map kept stepping the body and
    /// [`Motions::observe`] handed it back whole to a later create of the same
    /// gid, ignoring that create's own cell and frame).
    pub pre_tp4_keep_body: bool,
    /// The same lines kept for a gate to read (`take_jam_lines`); off in play.
    pub jam_sink: bool,
    /// **Item PH1** — `--trace-steps`: the console also gets the player's FREE
    /// quantum (`player step OK by nothing`, blocker none). QM2 made the line
    /// print on every quantum as an instrument; in play that was 11,371 of the
    /// 15,045 lines of the 2026-09-22 loop log. Off by default: the
    /// console keeps every refusal and slide (COLLIDED / SLID / SLID-COLLIDED / DISCARDED, and
    /// an OK with any blocker) and drops only the free step. The gate's sink
    /// (`jam_sink`) is untouched — it still gets EVERY quantum's line, which is
    /// what `no-penetration` and `wedge-opens` read.
    pub trace_steps: bool,
    /// **Item PH1** — the objects `leave_visibility` cleared the simulate bit
    /// of (`world/objects.md` §3.8.1: *"a clear of `transient_state` bit
    /// `0x80`"*): parked in the lost-cell table, not stepped until
    /// `reenter_visibility` or the 25 s delete.
    invisible: std::collections::HashSet<u32>,
    /// **Item PH1, gate only** (`parity steady-physics` [d]): when `Some`,
    /// every `player step` line the console arm WOULD print is kept here —
    /// the print rule measured on the production decision. Production `None`.
    pub console_capture: Option<Vec<String>>,
    jam_lines: Vec<String>,
    /// Names for the instrument's lines (`set_name`).
    names: std::collections::HashMap<u32, String>,
    /// The local player's position, for the instrument's range gate and its
    /// "distance from the player" column (`set_player_position`).
    player_pos: Option<Position>,
    /// The local player's selected object (`set_selected`): the instrument prints its
    /// `0xF748`s and `0xF74C`s at any range (item RS1).
    selected: Option<u32>,
    /// **Item CO5c** — the local player as a sticky TARGET: his gid, velocity
    /// and body radius beside `player_pos` (`set_player`).
    player_id: Option<u32>,
    player_vel: glam::Vec3,
    player_radius: f32,
    /// **Item CO5c's sabotage knob** (`parity sticky-ring` only): the
    /// pre-CO5c client — a `sticky_gid` stored and nothing walked or turned.
    pub pre_co5c_ignore_sticky: bool,
    /// **Item CO5d's sabotage knob** (`parity sticky-ring` only): every
    /// tracked creature steps on every rendered frame with the frame's own
    /// delta as her quantum (the pre-CO5d stepper), not on `frame.md`
    /// §3.4's `MIN_QUANTUM` sweep. Applied to a creature at `observe`.
    pub pre_co5d_frame_stepping: bool,
    /// **Item CO5f's sabotage knob** (`parity wedge-opens` [g] only): the
    /// pre-CO5f transition for every tracked creature — her sliding normal is
    /// NOT carried into the next quantum (`PhysicsObj::sabotage_uncarried_normal`),
    /// so a creature pressed against a body re-offers the same refused offset
    /// every quantum. Applied at `observe`. Production leaves it false.
    pub pre_co5f_uncarried_normal: bool,
    /// Item CO5f: the creation counter behind [`Motion::seq`].
    next_seq: u64,
    /// **Item CO5g's sabotage knob** (`parity wedge-opens` [e] only, never
    /// production): the OVER-persisting normal — a creature's sliding normal
    /// kept across a collision-free quantum, the reading §6.4's old published
    /// row and CO5f's held two-row line came from. §3.4.1 (A·R214): the
    /// carried normal spans exactly ONE quantum boundary — `CTransition::init`
    /// zeroes `collision_normal_valid` on every hand-out, so a quantum that hit
    /// nothing ends with the transient cleared. Restores her last normal
    /// before each quantum when the transition cleared it.
    pub sabotage_surviving_normal: bool,
    /// **Item CO5h's sabotage knob** (`parity wedge-opens` [h] only): the
    /// pre-CO5h verdict line — the sticky offset alone, no root / interp /
    /// total columns, no animation, and no `player step` line at all — the
    /// instrument that could not tell a lunge from a steer. Production false.
    pub pre_co5h_partial_line: bool,
    /// **Item CO5h's sabotage knob** (`parity wedge-opens` [i] only): the
    /// player's own step on the START-OF-TICK surface — every creature where
    /// it stood before the sweep, the moves made before his slot unseen (the
    /// pre-CO5h path; §3.15.6 has him see them where they now stand). Read by
    /// the owner's step callback. Production leaves it false.
    pub pre_co5h_stale_player_surface: bool,
    /// **Item QM1's sabotage knob** (`parity quantum-machine` only): every
    /// tracked creature's offset frame SUMMED — root motion + the node step +
    /// the sticky steer (CO5h's `total`), the pre-QM1 composition
    /// (`physics/quantum.md` §7.1 W1). Applied at `observe` and to every
    /// tracked creature when set. Production leaves it false.
    pub sabotage_summed_offset: bool,
    /// **Item QM1** — `Timer::cur_time` as the last sweep saw it: the
    /// `StickTo` deadline's clock (`movement.md` §3.11.2 (h): the wall clock)
    /// for a stick that arrives between sweeps.
    clock: f64,
    /// **Item QM1** — each TARGET's `TargetManager` clock (`quantum.md` §3.7
    /// step 25 runs on the target's quantum): the last `HandleTargetting`
    /// pass, per target id; a pass runs every `MIN_TARGETTING_QUANTUM`.
    target_clocks: HashMap<u32, f64>,
    /// The voyeur updates for the local player's stick (item MJ1).
    player_feed: Vec<(u32, Position, glam::Vec3)>,
}

/// The instrument's range: creatures farther than this from the player print
/// nothing (item CO5b) — except the SELECTED object, which prints at any range
/// (item RS1: `movement.md` §3.11.3 (g) — a remote runner's `0xF748`s all arrived
/// with him drawn more than 4 m away, so his run left no line to read).
pub const JAM_LOG_RANGE: f32 = 4.0;

/// Item CO5b: is this creature inside the instrument's range? (`on` is
/// `jam_log || jam_sink`; `player` the position the caller has, else the
/// frame's; `selected` the local player's current selection, in range at any
/// distance.)
fn jam_in_range(on: bool, player: Option<&Position>, selected: Option<u32>, m: &Motion) -> bool {
    if !on {
        return false;
    }
    if selected == Some(m.id) {
        return true;
    }
    let Some(p) = player else {
        return false;
    };
    let d = p.distance(&m.sim.obj.position);
    d.is_finite() && d <= JAM_LOG_RANGE
}

/// The ground speed a forward command plays at (`movement.md` §3.11.3 (a) 3): the human
/// NonCombat run cycle covers 4.000 × `forward_speed` m/s; anything but a run answers
/// nothing here (its rate is its own table's, `rates::ground_rate`).
fn run_ground_rate(forward: u32, forward_speed: f32) -> Option<f32> {
    (forward == ac_physics::command::command::RUN_FORWARD)
        .then_some(forward_speed * ac_physics::state::consts::RUN_ANIM_SPEED)
}

/// **Item CN1 — the verdict token of a step both SLID and blocked** (an
/// instrument's label; decides nothing): `DISCARDED` is the three-attempt
/// discard (`collision.md` §3.15.9(f) 3 — still sliding on the third attempt, the
/// step restored whole); a slide whose candidate then COLLIDED inside an earlier
/// attempt is `SLID-COLLIDED`. The split is the CO5h recording's
/// (`docs/audits/2026-09-21-item-co5h-step3-consumption-map.md`: attempts 3
/// against attempts 1).
// Item CN1 (tooling): a console token, not retail.
fn slid_blocked_token(v: &ac_physics::object::StepVerdict) -> &'static str {
    if v.insert_attempts >= 3 {
        "DISCARDED"
    } else {
        "SLID-COLLIDED"
    }
}

fn jam_emit(log: bool, sink: bool, lines: &mut Vec<String>, line: String) {
    if log {
        println!("{line}");
    }
    if sink {
        lines.push(line);
    }
}

fn jam_head(names: &std::collections::HashMap<u32, String>, id: u32, now: f64) -> String {
    let name = names.get(&id).map(String::as_str).unwrap_or("?");
    format!("interp {id:#010x} {name} t={now:.3}")
}

/// Item CO5f: the local player's step, called at his slot in [`Motions::step_with`]
/// — returns his position before and after, and his velocity.
pub type PlayerStep<'a> = &'a mut dyn FnMut(
    &Motions,
    &[(u32, u32, u32, glam::Vec3)],
) -> Option<(Position, Position, glam::Vec3)>;

/// **Item SW2 — what the entries stepped earlier in this sweep changed** (`physics/quantum.md`
/// §3.0, `collision.md` §3.15.6: a body stepped later sees its neighbours already moved): every
/// move `(id, start cell, new cell, origin delta)` and every door re-posed at its slot.
#[derive(Debug, Default, Clone)]
pub struct WalkSoFar {
    pub moves: Vec<(u32, u32, u32, glam::Vec3)>,
    pub replaced: Vec<ac_physics::collide::ReplacedDyn>,
}

impl WalkSoFar {
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.replaced.is_empty()
    }

    /// The surface as an entry at this slot sees it: `base` with every earlier change.
    pub fn overlay(
        &self,
        base: Arc<dyn ac_physics::collide::Landscape + Send + Sync>,
    ) -> Arc<dyn ac_physics::collide::Landscape + Send + Sync> {
        Arc::new(ac_physics::collide::MovedOverlay::with_replaced(
            base,
            &self.moves,
            &self.replaced,
        ))
    }
}

/// One non-creature entry's step at its slot (Item SW2): the player, a gravity body or a door.
pub enum EntryStep {
    /// Not stepped this sweep (no cell, inactive, nothing to do).
    Nothing,
    /// Stepped: where it stood before and after, and its velocity.
    Moved {
        before: Position,
        after: Position,
        vel: glam::Vec3,
    },
    /// A door re-posed: its entry on the per-cell list replaced.
    Replaced(ac_physics::collide::ReplacedDyn),
}

/// The per-entry stepper the sweep calls at every non-creature entry's slot (Item SW2).
pub type SweepEntry<'a> = &'a mut dyn FnMut(u32, &Motions, &WalkSoFar) -> EntryStep;

impl Motions {
    pub fn new() -> Motions {
        Motions::default()
    }

    /// **Item TOUCH2** — the bodies owed a `play_default_script` since the last take, one
    /// entry per call (§3.14.4).
    pub fn take_default_script_plays(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.default_script_plays)
    }

    /// Item TOUCH2: a body's folded-`DoCollision` plays onto the queue — at its own step
    /// (or its own sweep), never a walk. Item TOUCH3: and the OTHER objects her mirror's
    /// missile arm handed a play (§3.15.5, her `set_hidden` way out's
    /// `report_collision_start`) — each entry the gid whose stored script plays.
    fn owe_default_script_plays(
        queue: &mut Vec<u32>,
        id: u32,
        obj: &mut ac_physics::object::PhysicsObj,
    ) {
        for _ in 0..obj.take_default_script_plays() {
            queue.push(id);
        }
        queue.extend(obj.take_mirror_default_script_plays());
    }

    /// **Item FT2b** — the tracked bodies whose sweep step changed their cell since the
    /// last take, in step order.
    pub fn take_cell_changes(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.cell_changes)
    }

    /// **Item OBJM4** — the `unplaced` set's revision (a dynamics-snapshot input).
    pub fn unplaced_rev(&self) -> u64 {
        self.unplaced_rev
    }

    /// Item QM1 (`parity quantum-machine` [a]): start / stop recording one
    /// creature's `physics/quantum.md` §3 step trace, and take what it recorded.
    pub fn set_trace(&mut self, id: u32, on: bool) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.sim.obj.trace = if on { Some(Vec::new()) } else { None };
        }
    }
    pub fn take_trace(&mut self, id: u32) -> Vec<u8> {
        self.motions
            .get_mut(&id)
            .and_then(|m| m.sim.obj.trace.as_mut().map(std::mem::take))
            .unwrap_or_default()
    }
    /// Item QM1 (the gate's use only): launch one tracked creature into the
    /// air — `LeaveGround` + a global velocity, the takeoff's shape
    /// (`collision.md` §3.11) — so §4.6's arm can be run on a creature.
    pub fn launch(&mut self, id: u32, velocity: glam::Vec3) {
        if let Some(m) = self.motions.get_mut(&id) {
            let o = &mut m.sim.obj;
            let _ = o.set_on_walkable(false);
            o.transient &= !ac_physics::object::transient::CONTACT;
            o.contact_plane = None;
            o.set_velocity(velocity);
            o.calc_acceleration();
        }
    }
    /// **Item RJ1** — `messages-inbound.md` §3.7.10's apply on a tracked
    /// creature's body (a remote player's jump arrives as this alone):
    /// `CPhysicsObj::set_velocity(velocity, 1)` (the 50 m/s clamp,
    /// `jumped_this_frame`, ACTIVE) then `set_omega(omega, 1)`, a bare store of
    /// `m_omegaVector` (`missile_omega`, step 14's `grotate`). Nothing else:
    /// CONTACT stays up, and the next quantum's `check_contact` leaving test
    /// (`collision.md` §3.3, v·N > F_EPSILON) drops it, step 22 fires
    /// LeaveGround and `calc_acceleration`, and §4.6 flies and lands the body.
    /// Unlike [`Motions::launch`] (the gate's), it touches no ground bit.
    pub fn vector_update(&mut self, id: u32, velocity: glam::Vec3, omega: glam::Vec3) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.sim.obj.set_velocity(velocity);
            m.sim.obj.missile_omega = omega;
        }
    }
    /// Item QM1: a tracked creature's `Sim` clock gate answer on her last step
    /// and her `steps_run` (the transitions she has run), for the per-quantum arm.
    pub fn steps_run(&self, id: u32) -> u64 {
        self.motions.get(&id).map_or(0, |m| m.sim.obj.steps_run)
    }

    /// Item QM1: arm the summed-offset sabotage on every tracked creature.
    pub fn arm_summed_offset_sabotage(&mut self, on: bool) {
        self.sabotage_summed_offset = on;
        for m in self.motions.values_mut() {
            m.sim.obj.sabotage_summed_offset = on;
        }
    }

    /// **Item QM1 — `TargetManager::HandleTargetting` on the TARGET's
    /// quantum** (`movement.md` §3.11.2 (d); `quantum.md` §3.7 step 25): after
    /// `target`'s own step at its slot, once its `MIN_TARGETTING_QUANTUM`
    /// clock has passed, every creature stuck to it is sent the target's led
    /// position — its position plus `cached_velocity × 0.5 s` (§7.2 A5) —
    /// and refreshes its cache iff that moved more than `UPDATE_RADIUS`.
    fn feed_voyeurs(&mut self, target: u32, pos: &Position, vel: glam::Vec3, now: f64) {
        let last = self.target_clocks.entry(target).or_insert(now);
        if now - *last < ac_physics::sticky::MIN_TARGETTING_QUANTUM {
            return;
        }
        *last = now;
        for m in self.motions.values_mut() {
            if let Some(st) = m.sim.obj.sticky.as_mut() {
                if st.target == target {
                    st.voyeur_update(pos, vel);
                }
            }
        }
        // The local player is a voyeur too (his body is the `MoveDriver`'s, not a
        // `Motion`): the same update, on the same cadence, for the owner to hand on.
        self.player_feed.push((target, *pos, vel));
    }

    /// The target updates `feed_voyeurs` produced for the local player since the last call.
    pub fn take_player_feed(&mut self) -> Vec<(u32, Position, glam::Vec3)> {
        std::mem::take(&mut self.player_feed)
    }

    pub fn len(&self) -> usize {
        self.motions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.motions.is_empty()
    }

    pub fn get(&self, id: u32) -> Option<&Motion> {
        self.motions.get(&id)
    }

    /// Item CO5b: a creature's name for the instrument's lines.
    pub fn set_name(&mut self, id: u32, name: &str) {
        if !name.is_empty() {
            self.names.insert(id, name.to_string());
        }
    }

    /// Item CO5b: the local player's position this frame (the range gate).
    /// Item RS1: the selection the instrument follows at any range.
    pub fn set_selected(&mut self, id: Option<u32>) {
        self.selected = id;
    }

    pub fn set_player_position(&mut self, pos: Position) {
        self.player_pos = Some(pos);
    }

    /// Item CO5c: the local player as a sticky target — gid, position,
    /// velocity (the voyeur's half-second lead) and body radius (the part
    /// array's, 0.48 for the player Setup).
    pub fn set_player(&mut self, id: u32, pos: Position, vel: glam::Vec3, radius: f32) {
        self.player_id = Some(id);
        self.player_pos = Some(pos);
        self.player_vel = vel;
        self.player_radius = radius;
    }

    /// Item CO5c: resolve a sticky target (`GetObjectA`): the player, or a
    /// tracked creature — its position, velocity and body radius.
    pub(crate) fn resolve_target(&self, gid: u32) -> Option<(Position, glam::Vec3, f32)> {
        if self.player_id == Some(gid) {
            return self
                .player_pos
                .map(|p| (p, self.player_vel, self.player_radius));
        }
        let m = self.motions.get(&gid)?;
        // Item PB3 — `movement.md` §3.8.2 (c): `CPartArray::GetRadius` = the Setup's
        // bounding-cylinder radius × the part array's scale (0.0 with no part array) — not
        // a collision sphere's.
        let r = m.sim.obj.get_radius();
        Some((m.sim.obj.position, m.sim.obj.cached_velocity, r))
    }

    /// Item CO5b: the instrument's lines since the last call (`jam_sink`).
    pub fn take_jam_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.jam_lines)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Motion> {
        self.motions.values()
    }

    /// **Item TP4** — `world/objects.md` §3.8.1's teardown, for this client's
    /// half of `CObjectMaint::object_table`: the simulated body goes, and so
    /// does the `refused` mark (a gid refused once for a missing Setup or
    /// motion table would otherwise stay untrackable for the life of the
    /// process, so a re-create carrying a good one could never be followed).
    ///
    /// Called from `acre::play`'s handler for `Event::ObjectTornDown`,
    /// which `Session` raises at both of the entry points that name one gid —
    /// the server's `ObjectDelete` and a create replacing a live id. The third
    /// (`DestroyObjects`, leaving the world) replaces this whole map.
    pub fn forget(&mut self, id: u32) {
        self.invisible.remove(&id);
        if self.pre_tp4_keep_body {
            return;
        }
        self.motions.remove(&id);
        self.refused.remove(&id);
    }

    /// **Item PH1** — `CPhysicsObj::leave_visibility`'s simulate-bit clear
    /// (`world/objects.md` §3.8.1): the body stays, and is not stepped.
    pub fn leave_visibility(&mut self, id: u32) {
        self.invisible.insert(id);
    }

    /// **Item OBJM3 — `CPhysicsObj::reenter_visibility`, the lost-cell drain's call**
    /// (`world/objects.md` §3.8.1; `physics/collision.md` §3.10 (3);
    /// `world/portalspace.md` §4.4 (6)): `prepare_to_enter_world` (the clock and the
    /// simulate bit, U149), then `SetPosition(m_position, 0x11 = PLACEMENT | SLIDE)` — the
    /// probe, the spot and the spiral, the snap — at the STORED position: where
    /// `leave_visibility` left the body, or the received position a lost `0xF748` stored
    /// ([`Self::store_position`]). Writes no state word, plays no script (§4.4 (6)).
    /// `None` when she is not tracked or her cell is not on the surface.
    pub fn reenter_visibility(
        &mut self,
        id: u32,
        land: &dyn ac_physics::collide::Landscape,
        now: f64,
    ) -> Option<PlaceOutcome> {
        self.invisible.remove(&id);
        let m = self.motions.get_mut(&id)?;
        m.sim.obj.prepare_to_enter_world(now);
        // Item OBJM4: a lost object has no cell (`leave_cell(0)`); a refused re-entry leaves
        // it so (`objects.md` §3.8.1 A·R485).
        let was = m.unplaced;
        m.unplaced = true;
        let pos = m.sim.obj.position;
        let out = Motions::place_object(
            m,
            id,
            pos,
            land,
            "reenter_visibility (the lost-cell drain, SetPosition 0x11)",
        );
        if m.unplaced != was {
            self.unplaced_rev += 1;
        }
        self.cell_changes.push(id);
        Some(out)
    }

    /// **Item OBJM3 — a LOST object's `0xF748`, on its own call** (`world/objects.md` §3.8.1
    /// "A lost object given a position", A·R381 [P]; `movement.md` §3.11.1 gate 3): with no
    /// cell the update takes `MoveOrTeleport`'s teleport arm, whose `SetPositionInternal`
    /// runs `prepare_to_enter_world` (U149) and — the cell found — the placement at the
    /// received position `to` on this call. `updates` is the directory's `0xF748` count it
    /// consumes, so the sweep's `receive_position` does not place it a second time. (Item W1
    /// set `unplaced` and left the placement to the sweep's gate 3, after the sweep had
    /// filed the body at its parked pose.)
    pub fn reenter_repositioned(
        &mut self,
        id: u32,
        to: Position,
        updates: u32,
        land: &dyn ac_physics::collide::Landscape,
        now: f64,
    ) -> Option<PlaceOutcome> {
        self.invisible.remove(&id);
        let m = self.motions.get_mut(&id)?;
        m.recv_updates = updates;
        m.sim.obj.prepare_to_enter_world(now);
        if let Some(i) = m.sim.obj.interp.as_mut() {
            i.stop();
        }
        let was = m.unplaced;
        m.unplaced = true;
        let out = Motions::place_object(
            m,
            id,
            to,
            land,
            "0xF748 on a lost object (MoveOrTeleport gate 3, SetPositionInternal on the call)",
        );
        if m.unplaced != was {
            self.unplaced_rev += 1;
        }
        self.cell_changes.push(id);
        Some(out)
    }

    /// **Item OBJM3 — `store_position(the requested position)`** (`physics/collision.md`
    /// §3.10 (3); `world/objects.md` §3.8.1 [P]: a lost object whose new cell is not live is
    /// lost again under it, its `m_position` the received one): the body is not stepped
    /// while lost, so the drain's `SetPosition(m_position, 0x11)` reads this.
    pub fn store_position(&mut self, id: u32, pos: Position) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.sim.obj.position = pos;
            Motions::sync(m);
        }
    }

    /// How many tracked bodies the sweep steps (tracked, not parked lost).
    pub fn simulated(&self) -> usize {
        self.motions.len()
            - self
                .motions
                .keys()
                .filter(|k| self.invisible.contains(k))
                .count()
    }

    /// `CPartArray::RemoveLinkAnimations` on one creature — `portalspace.md`
    /// §8.1.2 step 6: both arms of `set_hidden` drop the queued links
    /// (item C4; the player's is `PhysicsObj::motion_interp`'s).
    pub fn remove_link_animations(&mut self, id: u32) {
        if let Some(m) = self.motions.get_mut(&id) {
            if let Some(mi) = m.sim.obj.motion_interp.as_mut() {
                mi.remove_link_animations();
            }
        }
    }

    /// Item MM4: the MTABLE record off the one store (`world/memory.md` §3.2 S1: 3 / 15) —
    /// a hash hit for a record in memory, else one DAT read; the `Arc` is this holder's link.
    fn table(&mut self, records: &mut Records<'_>, did: DataId) -> Option<Arc<MotionTable>> {
        records
            .cache
            .motion_table(records.portal, did)
            .ok()
            .flatten()
    }

    /// Item MM4: the ANIM record off the one store (S1: 20 / 80).
    fn anim(&mut self, records: &mut Records<'_>, did: DataId) -> Option<Arc<Animation>> {
        records.cache.animation(records.portal, did).ok().flatten()
    }

    /// Every ANIM the table can name, parsed once — §3.5's clamp needs each
    /// record's frame count at assembly time. Answers the frame-count map the
    /// manager reads.
    #[allow(clippy::type_complexity)]
    fn preload(
        &mut self,
        records: &mut Records<'_>,
        table: &MotionTable,
    ) -> (
        BTreeMap<u32, usize>,
        BTreeMap<u32, Arc<Vec<[f32; 3]>>>,
        HashMap<u32, Arc<Animation>>,
    ) {
        let dids: Vec<DataId> = table
            .cycles
            .iter()
            .chain(table.modifiers.iter())
            .chain(table.links.iter().flat_map(|g| g.entries.iter()))
            .flat_map(|m| m.anims.iter().map(|a| a.anim_id))
            .collect();
        let mut frames = BTreeMap::new();
        // **Item DG3e (§3.15.8)** — each animation's per-frame `pos_frames`
        // origin, so the queue can compose the PLAYING node's root motion. An
        // anim with no `pos_frames` (every link, `Ready`, a turn cycle) is simply
        // absent, and contributes zero translation.
        let mut roots: BTreeMap<u32, Arc<Vec<[f32; 3]>>> = BTreeMap::new();
        // Item MM4: the creature's links on its ANIM records — the `Arc`s it holds while
        // tracked; the store parks a record when the last creature using it is gone.
        let mut anims: HashMap<u32, Arc<Animation>> = HashMap::new();
        for d in dids {
            if let Some(a) = self.anim(records, d) {
                frames.insert(d.raw(), a.num_frames());
                if let Some(pf) = &a.pos_frames {
                    roots.insert(d.raw(), Arc::new(pf.iter().map(|f| f.origin).collect()));
                }
                anims.insert(d.raw(), a);
            }
        }
        (frames, roots, anims)
    }

    /// [`Self::observe_body`] for a create whose payload is a type-0 state (`state`, as the
    /// wire carried it — `movement.md` §3.3's defaults for what it omits) and no resolved
    /// target: the harnesses' entry. The body is applied by the one path.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        records: &mut Records<'_>,
        id: u32,
        cell: u32,
        frame: Frame,
        scale: f32,
        setup_id: Option<u32>,
        mtable_id: Option<u32>,
        header_style: Option<u16>,
        state: Option<&InterpretedMotionStateWire>,
        now: f64,
    ) -> bool {
        let body = state.map(|st| MovementBody::InterpretedState {
            state: st.clone(),
            sticky_gid: None,
        });
        self.observe_body(
            records,
            id,
            cell,
            frame,
            scale,
            setup_id,
            mtable_id,
            header_style,
            body.as_ref(),
            None,
            now,
        )
    }

    /// **Item SCALE1 — `CPhysicsObj::SetScaleStatic(v)` on a tracked creature** (a
    /// `ScaleHook`, `physics/animation.md` §3.4.4 type 0): her `m_scale` := v — her body
    /// (`collision.md` §3.1, `bodies::body_of`) and her `CPartArray`'s `scale.z` (`GetRadius` /
    /// `GetHeight`, `movement.md` §3.8.2 (c)) read it, and her drawn parts compose at it
    /// (`Motion::scale`). The Setup is read only when the scale changed. Returns whether she
    /// is tracked.
    pub fn set_scale(&mut self, records: &mut Records<'_>, id: u32, scale: f32) -> bool {
        let Some(m) = self.motions.get_mut(&id) else {
            return false;
        };
        if m.scale[0] == scale {
            return true;
        }
        let Ok(Some(s)) = records.portal.setup(DataId::new(m.setup)) else {
            return false;
        };
        m.scale = [scale; 3];
        m.sim.obj.scale = scale;
        m.sim.obj.body = crate::bodies::body_of(Some(&s), scale);
        if let Some(pa) = m.sim.obj.part_array.as_mut() {
            pa.scale = scale;
        }
        true
    }

    /// A free-standing object on the `MOVEMENT` arm seen by the tick: track
    /// it (once) or refresh where it stands. `body` is the create's decoded
    /// payload body, any type (item PCRE3; a type-0 state as `movement.md` §3.3
    /// defaults what it omits: the table's default style, `Ready`);
    /// `header_style` the payload header's style index; `target` a type 6 / 8
    /// body's target as the caller resolved it (`None`: §3.10's unknown-gid
    /// fallback). `now` is the frame's clock, the creature's own physics clock
    /// from here on. Returns whether the object is tracked.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_body(
        &mut self,
        records: &mut Records<'_>,
        id: u32,
        cell: u32,
        frame: Frame,
        scale: f32,
        setup_id: Option<u32>,
        mtable_id: Option<u32>,
        header_style: Option<u16>,
        body: Option<&MovementBody>,
        target: Option<crate::movement::MoveTarget>,
        now: f64,
    ) -> bool {
        if self.motions.contains_key(&id) {
            // DG3b: a repeated directory read only refreshes the tracking flag;
            // the wire's `Position` is delivered by `receive_position`
            // (§3.11), never snapped here. `cell`/`frame` on `Motion` are the
            // DRAWN pose, synced from her integrated object each step.
            let _ = (cell, frame);
            return true;
        }
        if self.refused.contains(&id) {
            return false;
        }
        let (Some(setup), Some(mtable)) = (setup_id, mtable_id) else {
            self.refused.insert(id);
            return false;
        };
        let Some(table) = self.table(records, DataId::new(mtable)) else {
            self.refused.insert(id);
            return false;
        };
        let Ok(Some(s)) = records.portal.setup(DataId::new(setup)) else {
            self.refused.insert(id);
            return false;
        };
        // §3.9: the MOVEMENT arm keeps `CreateSetup`'s 0x65 as the fallback
        // pose; `assemble_at` supplies retail's own key-0 fallback.
        let Ok(a) = assemble_at(&s, PLACEMENT_MEASURE) else {
            self.refused.insert(id);
            return false;
        };
        let parts: Vec<Frame> = a.parts.iter().map(|p| p.frame).collect();
        let (frames, roots, anims) = self.preload(records, &table);
        // DG3: her OWN table's ground rates (§3.5's law), so her body moves at
        // her creature's speed and not the human table's.
        let rates = self.build_rate_table(records, &table);
        // The motion-only Sim (§3.16: the same object the player's MoveDriver
        // owns). Seeded at the wire's Position, her table attached, ACTIVE so
        // `CPhysics::UseTime` steps her (`Sim::step_object`).
        let mut sim = Sim::new(position_of(cell, &frame), now);
        // Item CO5 (`movement.md` §3.11, `collision.md` §3.15.9(c)): every
        // tracked creature carries the interpolation queue its received
        // positions are walked from — through the transition, never a snap.
        sim.obj.interp = Some(ac_physics::interp::Interpolation::new());
        sim.step_gate = !self.pre_co5d_frame_stepping;
        sim.obj.sabotage_uncarried_normal = self.pre_co5f_uncarried_normal;
        sim.obj.sabotage_summed_offset = self.sabotage_summed_offset;
        // Item RB2 — `quantum.md` §3.1 (A·R380 #351): before her first sweep `player_distance`
        // is the ctor's FLT_MAX — never seeded from the two positions — so a `0xF748` that
        // arrives first takes gate 5's far arm (`SetPositionSimple(pos, 1)`).
        sim.obj.id = id;
        // Item RB2: the weenie first — the create's movement below asks `IsCreature`.
        if let Some(w) = self.pending_weenie.remove(&id) {
            sim.obj.weenie = w;
        }
        // Item DP1 (`movement.md` §3.4): the create attaches her weenie before
        // her movement is applied, and it is not the player's — so
        // `apply_current_movement` re-applies her interpreted state whatever
        // autonomous bit her movements carry.
        sim.obj.weenie_is_the_player = Some(false);
        sim.obj.scale = scale;
        // **Item CO5c** (`collision.md` §3.15.9(f) 9, §3.15.4; `movement.md`
        // §3.11.2(e)'s `my GetRadius()`): the MOVER's own body is her Setup's,
        // not the player's. **Item LG2 (U23): ONE builder for every body** —
        // `bodies::body_of`: §3.1's law (spheres × `m_scale`, step heights ×
        // `scale.z`) and §3.15.10(a)'s `dummy_sphere` for a Setup with no
        // spheres (CO5c kept the player's body there, and the heights unscaled).
        sim.obj.body = crate::bodies::body_of(Some(&s), scale);
        // Item MV1 — `movement.md` §3.8.2 (c): her `CPartArray` — the Setup's bounding
        // cylinder and her scale — which `GetRadius` / `GetHeight` read for a move-to.
        sim.obj.part_array = Some(ac_physics::object::PartArray {
            setup_radius: s.radius,
            setup_height: s.height,
            scale,
        });
        sim.obj.rate_table = Some(std::sync::Arc::new(rates));
        // **Item DG3e** — the queue owns her `pos_frames` root motion (§3.15.8).
        let mut mi = MotionInterp::new(table.clone(), frames);
        mi.set_roots(roots);
        sim.obj.attach_motion(mi);
        sim.obj.transient |= ac_physics::object::transient::ACTIVE;
        // §3.15.6: seeded at the table's default state; then the create's own
        // movement applied exactly as a later `0xF74C` would be.
        self.next_seq += 1;
        let seq = self.next_seq;
        let mut m = Motion {
            id,
            setup,
            seq,
            kept_normal: None,
            unstuck_at: None,
            cell,
            frame,
            scale: [scale; 3],
            style: table.default_style,
            command: table
                .style_default(table.default_style)
                .unwrap_or(ac_physics::command::command::READY),
            sim,
            recv_updates: 0,
            target: None,
            strikes: 0,
            stepped: 0,
            last_now: now,
            keep_heading: false,
            action_stamp: None,
            parts,
            posed_frame: -1,
            posed_anim: 0,
            anims,
            unplaced: false,
            latched: false,
        };
        let header = header_style;
        let body = create_movement_body(header, body);
        // Item RC1 — `remote-objects.md` §3.1 step 3: the create's movement runs at
        // `cell == 0` under the CONSTRUCTOR's state (`0x400C08`, `GRAVITY` set) with no
        // contact — for a creature `contact_allows_move` refuses every forward but
        // Dead / Falling and turning, so Falling stands in (the interpreted state keeps
        // the server's command) until `enter_world`'s placement lands her and
        // `HitGround` re-applies it. The server's word is set after (`set_state`).
        m.sim.obj.state = ac_physics::object::state_bits::DEFAULT;
        m.sim.obj.transient &= !(ac_physics::object::transient::CONTACT
            | ac_physics::object::transient::ON_WALKABLE
            | ac_physics::object::transient::WATER_CONTACT);
        m.sim.obj.contact_plane = None;
        // Item RC3 / PCRE2: `set_description` writes the create's own `autonomous` word
        // into +0xCC BEFORE it applies the payload (`movement.md` §3.10's fresh row, A·R498).
        m.sim.obj.last_move_was_autonomous = self.pending_autonomous.remove(&id).unwrap_or(false);
        // Item PCRE3 — `movement.md` §3.10 ¶"The pre-world frame" case (i) / (ii): the body runs
        // at the ctor's frame (cell 0, heading 0); the create's position is hers after it.
        if let Some(body) = body {
            crate::movement::apply_create_body(
                &mut m.sim,
                header,
                &body,
                target,
                &mut m.action_stamp,
                false,
            );
        }
        // Item RC3 — `animation.md` §3.19 / `remote-objects.md` §3.1 step 3: the
        // object has no cell until `enter_world`, and `DoInterpretedMotion` (and
        // `apply_interpreted_movement` at its tail) runs `RemoveLinkAnimations`
        // whenever `cell == 0` — every link the create's movement queued is
        // dropped. A corpse created in Dead lies in the Dead cycle from its first
        // frame, with no fall-over replayed.
        if let Some(mi) = m.sim.obj.motion_interp.as_mut() {
            mi.remove_link_animations();
        }
        Motions::sync(&mut m);
        self.pose(&mut m);
        self.motions.insert(id, m);
        true
    }

    /// **Item DG3 — one `0xF74C` addressed to a tracked creature** (`Event::
    /// ObjectMovement`): every type — state, MoveToObject, MoveToPosition,
    /// TurnTo — through the SAME body the player's `MoveDriver` runs
    /// (`acre::movement::apply_movement_body`, autonomous filter off, §3.16).
    /// A MoveTo builds §3.8's node queue on her `MoveToManager`; the move node
    /// then issues her forward command each step. Returns whether she is tracked.
    ///
    /// **Item DG3c** — `target` is the world-space position of the object a
    /// `TurnToObject`/`MoveToObject` names, resolved by the caller (§3.8: these
    /// build their nodes on the target's OWN position, so a `TurnToObject` faces
    /// the bearing to it — `apply_movement_body`). Passing `None` here is the
    /// pre-DG3c defect: §3.10 row 8's unknown-gid fallback, which faces the
    /// packet's `desired_heading` (always 0.0 = north on ACE) — every NPC facing
    /// north. The caller resolves the player (who is not a session object) as
    /// well as every create.
    pub fn on_movement(
        &mut self,
        id: u32,
        ev: &MovementEvent,
        target: Option<crate::movement::MoveTarget>,
    ) -> bool {
        let Some(mut m) = self.motions.remove(&id) else {
            return false;
        };
        // The header style is injected into a type-0 body that omits it.
        let body = match &ev.payload.body {
            MovementBody::InterpretedState { state, sticky_gid } => {
                let mut st = state.clone();
                st.style_index = st.style_index.or(Some(ev.payload.style_index));
                MovementBody::InterpretedState {
                    state: st,
                    sticky_gid: *sticky_gid,
                }
            }
            other => other.clone(),
        };
        // DG3c sabotage: apply with the target UNRESOLVED (the pre-DG3c shape).
        let target = if self.pre_dg3c_packet_heading {
            None
        } else {
            target
        };
        let ignore =
            self.pre_dg3_ignore_moveto && !matches!(body, MovementBody::InterpretedState { .. });
        let node_was_idle = m.sim.moveto.is_idle();
        // Item RC3: `last_move_was_autonomous` is the event's word (§3.10).
        m.sim.obj.last_move_was_autonomous = ev.autonomous;
        let forward_before = m.sim.obj.interpreted.forward_command;
        // §3.11.2(h): any inbound movement payload unsticks BEFORE it is
        // decoded (`unpack_movement+0x028`) — the sticky one re-sticks below.
        m.sim
            .obj
            .unstick(ac_physics::sticky::Unstick::MovementPayload);
        if !ignore {
            m.apply(Some(ev.payload.style_index), &body, target);
        }
        Motions::note_forward(id, forward_before, &m, "0xF74C");
        // §3.10 row 0 / §3.11.2(c) 1: `motion_flags & 1` → `stick_to_object(gid)`
        // — resolved through the object list, armed at once with the target's
        // current position and its part-array radius. The pre-CO5c client
        // stored the gid and did nothing (the sabotage).
        if let MovementBody::InterpretedState {
            sticky_gid: Some(gid),
            ..
        } = &body
        {
            if !self.pre_co5c_ignore_sticky {
                let resolved = self.resolve_target(*gid);
                let (pos, radius) = match resolved {
                    Some((p, _, r)) => (Some(p), r),
                    None => (None, 0.0),
                };
                m.sim.moveto.cancel();
                let now = self.clock.max(m.last_now);
                m.sim.obj.stick_to(*gid, radius, pos, now);
                m.keep_heading = false;
            }
        }
        if jam_in_range(
            self.jam_log || self.jam_sink,
            self.player_pos.as_ref(),
            self.selected,
            &m,
        ) {
            let what = match &body {
                MovementBody::InterpretedState { state, sticky_gid } => format!(
                    "InterpretedState style={:?} fwd={} fwd_speed={:.4} rate={} turn={:?} side={:?} sticky={}",
                    state.style_index,
                    state.forward_index.map_or("None".to_string(), |i| format!("{i:#x}")),
                    state.forward_speed_or_default(),
                    // Item RS1 (`movement.md` §3.11.3 (a) 3): 4 × `forward_speed` m/s for
                    // a run — the speed the wire says he runs at.
                    run_ground_rate(
                        m.sim.obj.interpreted.forward_command,
                        m.sim.obj.interpreted.forward_speed
                    )
                    .map_or("-".to_string(), |r| format!("{r:.3}m/s")),
                    state.turn_index,
                    state.sidestep_index,
                    sticky_gid.map_or("none".to_string(), |g| format!("-> {g:#010x} (StickTo: unbuilt, §3.11)"))
                ),
                MovementBody::MoveToObject { target_gid, target, params, my_run_rate } => format!(
                    "MoveToObject -> {target_gid:#010x} at {:#010x} [{:.2} {:.2} {:.2}] desired_heading={:.1} dist_to_object={:.2} run_rate={my_run_rate:.3}",
                    target.objcell_id, target.origin[0], target.origin[1], target.origin[2], params.desired_heading, params.distance_to_object
                ),
                MovementBody::MoveToPosition { target, params, my_run_rate } => format!(
                    "MoveToPosition {:#010x} [{:.2} {:.2} {:.2}] desired_heading={:.1} run_rate={my_run_rate:.3}",
                    target.objcell_id, target.origin[0], target.origin[1], target.origin[2], params.desired_heading
                ),
                MovementBody::TurnToObject { target_gid, desired_heading, .. } => {
                    format!("TurnToObject -> {target_gid:#010x} desired_heading={desired_heading:.1}")
                }
                MovementBody::TurnToHeading { params } => {
                    format!("TurnToHeading heading={:.1}", params.desired_heading)
                }
            };
            let line = format!(
                "{} 0xF74C type={} style={:#06x} {what} | drawn hdg={:.1} moving_to={}",
                jam_head(&self.names, id, m.last_now),
                ev.payload.movement_type,
                ev.payload.style_index,
                m.sim.obj.position.frame.heading(),
                !m.sim.moveto.is_idle()
            );
            jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
            if node_was_idle && !m.sim.moveto.is_idle() {
                let line = format!(
                    "{} MoveTo/TurnTo node begin (followed {:?}) drawn hdg={:.1}",
                    jam_head(&self.names, id, m.last_now),
                    m.sim.moveto.followed,
                    m.sim.obj.position.frame.heading()
                );
                jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
            }
        }
        // DG9 sabotage: reinstate DG3b's permanent latch — a §3.8 node that has
        // run owns the heading forever (production leaves `pre_dg9_latch` false).
        if self.pre_dg9_latch && !matches!(body, MovementBody::InterpretedState { .. }) {
            m.latched = true;
        }
        Motions::sync(&mut m);
        self.pose(&mut m);
        self.motions.insert(id, m);
        true
    }

    /// **Item DG3e's sabotage** (`parity root-motion` only) — arm the pre-DG3e
    /// command-velocity slide on one tracked creature.
    pub fn arm_dg3e_sabotage(&mut self, id: u32, on: bool) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.arm_dg3e_sabotage(on);
        }
    }

    /// **Item DG3 — the followed object moved** (`HandleUpdateTarget`, §3.8):
    /// re-aim any creature whose running `MoveToObject` follows `target` at its
    /// new `pos`. Fed by `App::update_motions_and_bodies` from the positions it
    /// already holds (the player's and every creature's).
    /// **Item RC1 — `CPhysicsObj::enter_world(Position)`** (`physics/remote-objects.md`
    /// §3.1 steps 4–5, §3.3–§3.5): a parentless server-created object is PLACED before
    /// it goes live — `SetPosition(PLACEMENT | SLIDE)`: the environment probe with the
    /// push-out, the spot and the spiral with objects on, the ground snap, the contact
    /// seeding and `HitGround`. The same body as the blip ([`ac_physics::object::
    /// PhysicsObj::set_position_simple`], §5: one placement). A failed placement leaves
    /// her `unplaced`. `None` when she is not tracked.
    pub fn enter_world(
        &mut self,
        id: u32,
        land: &dyn ac_physics::collide::Landscape,
    ) -> Option<PlaceOutcome> {
        let m = self.motions.get_mut(&id)?;
        let pos = m.sim.obj.position;
        // Item OBJM4: a created object has no cell until this placement adopts one.
        let was = m.unplaced;
        m.unplaced = true;
        let out = Motions::place_object(m, id, pos, land, "enter_world (the create)");
        // Item RC3 — §3.1 step 5: on success `enter_world(1)` calls
        // `CPartArray::RemoveLinkAnimations` (then `HandleEnterWorld`, whose motion
        // interpreter body is empty).
        if out.placed_cell().is_some() {
            if let Some(mi) = m.sim.obj.motion_interp.as_mut() {
                mi.remove_link_animations();
            }
        }
        if m.unplaced != was {
            self.unplaced_rev += 1;
        }
        self.cell_changes.push(id);
        Some(out)
    }

    /// **`SetPosition(PLACEMENT | SLIDE)` on one tracked body** — the ONE placement
    /// ([`ac_physics::object::PhysicsObj::set_position_simple`]) the create
    /// ([`Self::enter_world`]), the lost-cell drain ([`Self::reenter_visibility`]) and a lost
    /// object's re-position ([`Self::reenter_repositioned`]) run at `pos`. Item OB1 — §3.2 /
    /// §3.5: a cell the surface does not hold is no cell; the object is not placed, not
    /// updated, not drawn until its next `0xF748` ([`PlaceOutcome::NoCell`]). Item OBJM4
    /// (`remote-objects.md` §3.5 PRECISION A·R485): a refused placement writes nothing — a
    /// body with no cell stays with none (`unplaced`), one with a cell keeps it.
    fn place_object(
        m: &mut Motion,
        id: u32,
        pos: Position,
        land: &dyn ac_physics::collide::Landscape,
        caller: &str,
    ) -> PlaceOutcome {
        let before = m.sim.obj.interpreted.forward_command;
        if !cell_held(land, &pos) {
            m.unplaced = true;
            log_unheld(caller, id, m.sim.obj.state, &pos);
            return PlaceOutcome::NoCell;
        }
        let rep = m.sim.obj.set_position_simple(pos, Some(land));
        log_placement(caller, id, m.sim.obj.state, &rep);
        if !rep.free {
            return PlaceOutcome::Refused;
        }
        m.unplaced = false;
        Motions::sync(m);
        Motions::note_forward(id, before, m, &format!("{caller} (placement + HitGround)"));
        PlaceOutcome::Placed(m.sim.obj.position.objcell.raw())
    }

    /// Item RC3 — one line whenever a writer changed a tracked object's
    /// interpreted forward command: the writer, the old and the new value (the
    /// hunt for a corpse set back to `Ready`, `remote-objects.md` §8).
    fn note_forward(id: u32, before: u32, m: &Motion, writer: &str) {
        let now = m.sim.obj.interpreted.forward_command;
        if now != before {
            // Item RS1: the wire's `forward_speed` and the ground rate it plays at (4 ×
            // for a run, `movement.md` §3.11.3 (a) 3), and the latched `my_run_rate` —
            // the numbers the 2026-09-28 log could not give.
            println!(
                "forward: {id:#010x} {before:#010x} -> {now:#010x} by {writer} (state {:#x}, contact {}, autonomous {}, fwd_speed {:.4}, rate {}, my_run_rate {:.4})",
                m.sim.obj.state,
                m.sim.obj.contact(),
                m.sim.obj.last_move_was_autonomous,
                m.sim.obj.interpreted.forward_speed,
                run_ground_rate(now, m.sim.obj.interpreted.forward_speed)
                    .map_or("-".to_string(), |r| format!("{r:.3}m/s")),
                m.sim.obj.run_rate
            );
        }
    }

    /// Item RC1: her `enter_world` placement failed and no `0xF748` has placed her since
    /// — no cell: not drawn, not updated.
    pub fn unplaced(&self, id: u32) -> bool {
        self.motions.get(&id).is_some_and(|m| m.unplaced)
    }

    /// **Item BL1 — `CPhysicsObj::set_description` → `set_state(word)`**
    /// (`physics/collision.md` §3.1, §3.14.5; `render/lighting.md` §3.2.1(b)): the
    /// creature's `PhysicsState` is the SERVER's word — the create's, then every
    /// `0xF74B SetState` — never the constructor's default. The word decides her
    /// transitions: `OBJECTINFO`'s `EDGE_SLIDE` (§3.6.1 `edge_slide` arm 1, which lets
    /// a placement's step-down refusal restore the spot and succeed — a creature
    /// word carries no `EDGE_SLIDE`, the constructor's default does), `GRAVITY`, and
    /// the rest. Applied only on a change, as `set_state` diffs.
    ///
    /// **Item PST1**: through the one body, [`ac_physics::object::PhysicsObj::set_state`]
    /// (the player's create and his `0xF74B`s take it too).
    pub fn set_state(&mut self, id: u32, word: u32) {
        if let Some(m) = self.motions.get_mut(&id) {
            if m.sim.obj.state != word {
                m.sim.obj.set_state(word);
            }
        }
    }

    /// Item CO2: the creature's weenie, as §3.15.3 reads it off her create —
    /// what her OWN transition seeds `OBJECTINFO` with (§3.15.7 point 6).
    ///
    /// **Item RB2**: called before the object is tracked, the weenie is held for
    /// [`Self::observe`] to attach ahead of the create's movement (§3.1 step 2).
    /// Item PCRE2 — the create's `autonomous` word for [`Motions::observe`]'s +0xCC write
    /// (see `pending_autonomous`); an object already tracked keeps its own.
    pub fn set_create_autonomous(&mut self, id: u32, autonomous: bool) {
        if !self.motions.contains_key(&id) {
            self.pending_autonomous.insert(id, autonomous);
        }
    }

    pub fn set_weenie(&mut self, id: u32, weenie: ac_physics::collide::Weenie) {
        match self.motions.get_mut(&id) {
            Some(m) => m.sim.obj.weenie = weenie,
            None => {
                self.pending_weenie.insert(id, weenie);
            }
        }
    }

    /// Item HB1: the housing barrier's two mover reads for a tracked body
    /// (`collision.md` §3.16.2–§3.16.3) — her PWD `_monarch` and
    /// `CanBypassMoveRestrictions()`.
    pub fn set_barrier_identity(&mut self, id: u32, monarch: u32, bypass: bool) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.sim.obj.monarch = monarch;
            m.sim.obj.bypass_move_restrictions = bypass;
        }
    }

    /// Item TOUCH1: the ids `id`'s collision table holds — empty for an object with no
    /// body here (`physics/collision.md` §3.7.1).
    pub fn collision_table_ids(&self, id: u32) -> Vec<u32> {
        self.motions
            .get(&id)
            .map_or_else(Vec::new, |m| m.sim.obj.collision_table_ids())
    }

    /// Item TOUCH1 — `set_hidden`'s step 4 on a creature's body (`world/portalspace.md`
    /// §8.1.2, §8.1.2a (2)): the collision swap with its two sweeps, through
    /// [`ac_physics::object::PhysicsObj::set_hidden_collisions`]. Her reports go nowhere
    /// (the weenie slots do nothing; only the player's are logged).
    pub fn set_hidden_collisions(
        &mut self,
        id: u32,
        hidden: bool,
        word: u32,
        resolve: &mut dyn FnMut(u32) -> Option<u32>,
    ) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.sim.obj.set_hidden_collisions(hidden, word, resolve);
            m.sim.obj.collision_reports.clear();
            // Item TOUCH2: the way out's `report_collision_start` can hand an
            // `AS_ENVIRONMENT` partner to `report_environment_collision`.
            Self::owe_default_script_plays(&mut self.default_script_plays, id, &mut m.sim.obj);
        }
    }

    /// Item TOUCH1 — `CPhysicsObj::leave_world`'s first call, `report_collision_end(1)`
    /// (`world/portalspace.md` §8.1.2a's census), on the body about to be forgotten.
    pub fn leave_world(&mut self, id: u32, resolve: &mut dyn FnMut(u32) -> Option<u32>) {
        if let Some(m) = self.motions.get_mut(&id) {
            m.sim.obj.report_collision_end(true, resolve);
            m.sim.obj.collision_reports.clear();
        }
    }

    /// Item TOUCH1 — `CObjectMaint::DestroyObjects` (`world/objects.md` §3.8.1): every
    /// body's `exit_world` + `leave_world`, each a `report_collision_end(1)` — the tables
    /// emptied before the map is dropped.
    pub fn destroy_objects_sweep(&mut self, resolve: &mut dyn FnMut(u32) -> Option<u32>) {
        for m in self.motions.values_mut() {
            m.sim.obj.report_collision_end(true, resolve);
            m.sim.obj.collision_reports.clear();
        }
    }

    /// Item HB1: every tracked body's housing-barrier refusals since the last
    /// call, `(gid, refusal)` oldest first — a remote player refused by a
    /// barrier plays §3.16.7's script on HER, as the local player does.
    pub fn take_restriction_refusals(
        &mut self,
    ) -> Vec<(u32, ac_physics::collide::transition::RestrictionRefusal)> {
        let mut out = Vec::new();
        for (id, m) in self.motions.iter_mut() {
            for r in m.sim.obj.take_restriction_refusals() {
                out.push((*id, r));
            }
        }
        out
    }

    /// Item CO2 — §3.15.7 point 12: *run this for REMOTE creatures too, inside
    /// their `adjust_offset` walk*. Every tracked creature's sim steps over
    /// the collision surface `land` — terrain, cells, statics AND the dynamic
    /// list (the other creatures, the player) — so the ring is client physics
    /// (§3.15.6). A creature whose cell the surface does not hold keeps the
    /// motion-only step (`resident` answers false): a body in a cell with no
    /// floor would fall, and retail deactivates what is out of physics range
    /// rather than walking it on nothing.
    pub fn adopt_landscape(
        &mut self,
        land: &Arc<dyn ac_physics::collide::Landscape + Send + Sync>,
        resident: &dyn Fn(u32) -> bool,
    ) {
        self.land = Some(land.clone());
        for m in self.motions.values_mut() {
            // CO2's step gate, on the body's CURRENT cell: a body whose cell the one surface
            // does not hold steps motion-only. The surface itself is the one landscape.
            m.sim.land = if resident(m.sim.obj.position.objcell.raw()) {
                Some(land.clone())
            } else {
                None
            };
            // Item OB1: CO5h's "create seat" (a second `SetPositionSimple` the first
            // time the creature had a surface) is gone — `remote-objects.md` §3.1
            // step 5: `enter_world(pos)` is the create's ONLY placement. Run on the
            // body the first placement had just seated (contact plane, `CONTACT`,
            // `ON_WALKABLE` set), the seat's probe pushed the Holtburg Town Network
            // portal 0.261 m into its dais and spiralled it 4 m off.
        }
    }

    /// **Item FX10** — the one loaded landscape as the residency holds it now (the App's
    /// `Landscapes::handle`), for this frame's placements.
    pub fn set_landscape(&mut self, land: &Arc<dyn ac_physics::collide::Landscape + Send + Sync>) {
        self.land = Some(land.clone());
    }

    /// Item CO5 (the gate's use only): `SetPositionSimple(pos, 1)` on one
    /// tracked creature now — the placement over her adopted surface.
    pub fn blip_now(&mut self, id: u32, pos: Position) -> Option<ac_physics::sim::Placement> {
        let m = self.motions.get_mut(&id)?;
        let pl = m.sim.set_position_simple(pos);
        log_placement("blip_now (xtask)", id, m.sim.obj.state, &pl);
        Motions::sync(m);
        Some(pl)
    }

    /// A tracked creature's live position (her sim's), for the shadow list.
    pub fn position(&self, id: u32) -> Option<Position> {
        self.motions.get(&id).map(|m| m.sim.obj.position)
    }

    /// `HandleUpdateTarget` for every creature following `target`: its position and its
    /// `cached_velocity`, which the follower projects by its own quantum (item PB3,
    /// `movement.md` §3.8.3 (f)).
    pub fn retarget(&mut self, target: u32, pos: Position, vel: glam::Vec3) {
        for m in self.motions.values_mut() {
            if m.sim.moveto.followed == Some(target) {
                m.sim.moveto.retarget(pos, vel, self.clock);
            }
        }
    }

    /// Item PB3 — a tracked creature's `cached_velocity` (`CPhysicsObj::get_velocity`, +0x150).
    pub fn cached_velocity(&self, id: u32) -> Option<glam::Vec3> {
        self.motions.get(&id).map(|m| m.sim.obj.cached_velocity)
    }

    /// **Item DG3b/DG9 — one `0xF748 UpdatePosition` for a tracked creature**
    /// (`movement.md` §3.11 / §3.11.1). A repeated read (`updates` unchanged)
    /// does nothing. Then `CPhysicsObj::MoveOrTeleport`'s gates and law:
    ///
    /// * **`has_contact == 0` ⇒ DROPPED** (§3.11.1 gate 4): an airborne
    ///   creature's position is not interpolated;
    /// * **≥ 96 m from the player ⇒ PLACED whole** (§3.11.1 gate 5,
    ///   `MAX_PHYSICS_DISTANCE`): far objects are placed with their received
    ///   frame, never walked;
    /// * beyond `GetAutonomyBlipDistance` ⇒ **blip** (`SetPositionSimple`, the
    ///   whole `Frame`);
    /// * else, if a §3.8 node (a MoveTo or a turn) is RUNNING ⇒ the CLIENT
    ///   PREDICTION owns her position and heading (`keep_heading =
    ///   is_moving_to()` is true); the wire heading is not applied, and a stall
    ///   bumps the 4-strike counter;
    /// * else ⇒ set §3.11's interpolation node with `keep_heading = false`: she
    ///   walks toward it in [`step`] AND turns to its heading — **§3.11.1's law:
    ///   a received `0xF748` applies its heading iff no node is running.** DG3b's
    ///   permanent `node_owns_heading` latch (a node owning the heading forever)
    ///   was the DG9 defect — it discarded the `0xF748`s that aim an attacker.
    #[allow(clippy::too_many_arguments)]
    pub fn receive_position(
        &mut self,
        id: u32,
        cell: u32,
        frame: Frame,
        updates: u32,
        has_contact: bool,
        teleport_newer: bool,
        player_pos: Position,
    ) {
        // Item FX10: the one landscape (cloned before the body is borrowed).
        let one_land = self.land.clone();
        let Some(m) = self.motions.get_mut(&id) else {
            return;
        };
        // Item CO5b STEP 3: the directory is re-read every rendered frame (411
        // times a second at 417 fps in the recorded jam log — 99.8 % of its lines
        // were one message repeated), so the instrument speaks only for a NEW
        // message: a repeated `updates` prints nothing.
        let recv_for_log = position_of(cell, &frame);
        let logging = updates != m.recv_updates
            && jam_in_range(
                self.jam_log || self.jam_sink,
                Some(&player_pos),
                self.selected,
                m,
            );
        let head = if logging {
            let held = m.sim.obj.position;
            let o = recv_for_log.frame.origin;
            let h = held.frame.origin;
            // Item RS1: the server's spot, the DRAWN spot, the gap between them, and the
            // gate the update takes (appended by each arm below).
            format!(
                "{} 0xF748 recv {:#010x} [{:.3} {:.3} {:.3}] drawn {:#010x} [{:.3} {:.3} {:.3}] d_held={:.3} d_player={:.3} hdg recv={:.1} drawn={:.1} q={} moving_to={}",
                jam_head(&self.names, id, m.last_now),
                cell,
                o.x,
                o.y,
                o.z,
                held.objcell.raw(),
                h.x,
                h.y,
                h.z,
                held.distance(&recv_for_log),
                player_pos.distance(&recv_for_log),
                recv_for_log.frame.heading(),
                held.frame.heading(),
                m.sim.obj.interp.as_ref().map_or(0, |i| i.len()),
                !m.sim.moveto.is_idle()
            )
        } else {
            String::new()
        };
        if updates == m.recv_updates {
            return;
        }
        m.recv_updates = updates;
        // Item RC1 — `remote-objects.md` §3.5: an object left with no cell by a failed
        // create placement takes `MoveOrTeleport`'s gate 3 (`cell == NULL`): the
        // teleport arm, a sliding placement (`0x1012`) at the new position, whatever
        // its `has_contact` says. Item GS1: gate 2 — a NEWER teleport stamp (compared
        // in the directory) — takes the same arm (`collision.md` §3.10.1 (c) 3): a
        // snap, never the interpolation's slide.
        if m.unplaced || teleport_newer {
            let arm = if teleport_newer {
                "0xF748 (MoveOrTeleport gate 2, newer teleport stamp)"
            } else {
                "0xF748 (MoveOrTeleport gate 3, no cell)"
            };
            let before = m.sim.obj.interpreted.forward_command;
            let to = position_of(cell, &frame);
            // Item FX10 — `world/objects.md` §3.8.1 / `remote-objects.md` §3.2: the cell is
            // found FROM THE NEW POINT in the ONE loaded landscape (`cells.md` §3.8.1) — never
            // a per-body surface keyed on the cell the body is leaving. Item OB1: a new cell
            // the one landscape does not hold is no cell (§3.5) — not placed, no cell.
            let Some(l) = one_land.as_deref().filter(|l| cell_held(*l, &to)) else {
                log_unheld(arm, id, m.sim.obj.state, &to);
                return;
            };
            if let Some(i) = m.sim.obj.interp.as_mut() {
                i.stop();
            }
            let rep = m.sim.obj.set_position_simple(to, Some(l));
            log_placement(arm, id, m.sim.obj.state, &rep);
            // Item OBJM4 (`remote-objects.md` §3.5 PRECISION A·R485): a refused placement
            // writes nothing — gate 3's body stays with no cell, gate 2's keeps the cell it
            // had; an adopted one is in its cell on this call (the cell list's event).
            let was = m.unplaced;
            m.unplaced = m.unplaced && !rep.free;
            if m.unplaced != was {
                self.unplaced_rev += 1;
            }
            self.cell_changes.push(id);
            Motions::sync(m);
            Motions::note_forward(id, before, m, "the teleport arm's placement");
            if logging {
                jam_emit(
                    self.jam_log,
                    self.jam_sink,
                    &mut self.jam_lines,
                    format!("{head} gate=teleport-arm"),
                );
            }
            return;
        }
        // §3.11.1 gate 4: a non-contact (airborne) position is DROPPED.
        if !has_contact {
            if logging {
                jam_emit(
                    self.jam_log,
                    self.jam_sink,
                    &mut self.jam_lines,
                    format!("{head} gate=no-contact-drop"),
                );
            }
            return;
        }
        let recv = position_of(cell, &frame);
        // §3.11.1 gate 5: a creature ≥ MAX_PHYSICS_DISTANCE (96 m) from the local
        // player is PLACED whole — its received frame applied, never interpolated.
        // QM1: the compare is `player_distance` (+0x20) — the object's OWN
        // distance as the last sweep wrote it (§7.2 A9), never staler than one
        // sweep — not the received position's.
        // Item RB2: no fallback — before the first sweep it is FLT_MAX (§3.1, #351).
        let far = m.sim.obj.player_distance;
        if far >= ac_physics::time::MAX_PHYSICS_DISTANCE {
            m.place(cell, frame);
            m.target = None;
            m.strikes = 0;
            Motions::sync(m);
            if logging {
                jam_emit(
                    self.jam_log,
                    self.jam_sink,
                    &mut self.jam_lines,
                    format!("{head} gate=>=96m-place"),
                );
            }
            return;
        }
        // §3.11: measured from the NEWEST already-queued destination (the
        // tail node) and only from the live position when the queue is empty;
        // the threshold is the object's own cell's (indoors 20 m for a
        // creature — never 25 m, that arm is pointer identity with the local
        // player's object), 100 m outdoors.
        let blip =
            ac_physics::object::autonomy_blip_distance(false, m.sim.obj.position.objcell.raw());
        if self.pre_dg3b_blip_each_update {
            m.place(cell, frame);
            m.target = None;
            m.strikes = 0;
            Motions::sync(m);
            if logging {
                jam_emit(
                    self.jam_log,
                    self.jam_sink,
                    &mut self.jam_lines,
                    format!("{head} gate=blip-each-update(pre-dg3b)"),
                );
            }
            return;
        }
        if !self.pre_co5_smooth {
            // **Item CO5 — the interpolation queue** (`movement.md` §3.11 /
            // §3.11.1, `collision.md` §3.15.9(c) 1–2): `MoveOrTeleport` →
            // `InterpolateTo(pos, keep_heading = IsMovingTo())` and
            // `ConstrainTo(obj's own position, start, max)`. A position received
            // while a §3.8 node RUNS is queued too — with `keep_heading`, so the
            // node's own heading stands and the walk carries no rotation
            // (§3.11.1 (2)/(3)); DG3b's "prediction owns her position" is
            // replaced by the stated queue, DG9's heading law kept exactly.
            let curr = m.sim.obj.position;
            let keep = !m.sim.moveto.is_idle() || m.latched;
            let cell_id = curr.objcell.raw();
            m.sim.obj.constraint.constrain_to(
                ac_physics::object::start_constraint_distance(false, cell_id),
                ac_physics::object::max_constraint_distance(false, cell_id),
            );
            m.keep_heading = keep;
            if self.pre_dg3b_reset_heading && keep {
                // The un-turning sabotage (DG3b): force the wire heading over
                // the node's.
                m.sim.obj.position.frame = recv.frame;
            }
            let Some(i) = m.sim.obj.interp.as_mut() else {
                return;
            };
            let gate = match i.interpolate_to(&curr, recv, keep, blip) {
                ac_physics::interp::Received::Reached { apply_heading } => {
                    // §3.11.1 (1): within DESIRED_DISTANCE of her own position,
                    // the received heading is applied iff no node runs.
                    if apply_heading {
                        // `CPhysicsObj::set_heading(pos.frame.get_heading())`
                        // — the heading, not the whole quaternion (§3.11.1 (1)).
                        m.sim.obj.position.frame.set_heading(recv.frame.heading());
                        "reached(heading applied)"
                    } else {
                        "reached(heading kept: node running)"
                    }
                }
                ac_physics::interp::Received::Queued => {
                    if keep {
                        "queued(keep_heading: node heading := current)"
                    } else {
                        "queued"
                    }
                }
                ac_physics::interp::Received::QueuedBlip => {
                    "queued-blip(> blip distance: counter 4)"
                }
            };
            Motions::sync(m);
            if logging {
                let q = m.sim.obj.interp.as_ref().map_or(0, |i| i.len());
                jam_emit(
                    self.jam_log,
                    self.jam_sink,
                    &mut self.jam_lines,
                    format!("{head} gate={gate} q_after={q}"),
                );
            }
            return;
        }
        if logging {
            jam_emit(
                self.jam_log,
                self.jam_sink,
                &mut self.jam_lines,
                format!("{head} gate=pre-co5-smooth(sabotage)"),
            );
        }
        // ---- the pre-CO5 path (DG3b's node walk), the `pre_co5_smooth` sabotage ----
        let from = m.target.unwrap_or(m.sim.obj.position);
        let far = from.distance(&recv);
        if !far.is_finite() || far > blip {
            m.place(cell, frame);
            m.target = None;
            m.strikes = 0;
            Motions::sync(m);
            return;
        }
        if !m.sim.moveto.is_idle() {
            // Prediction owns her. §3.11's stall: a new position while the old
            // node is unreached.
            let owed = m.target.map_or(far, |t| m.sim.obj.position.distance(&t));
            if owed >= MIN_DISTANCE_TO_REACH {
                m.strikes += 1;
                if m.strikes >= FAIL_STRIKES {
                    m.place(cell, frame);
                    m.target = None;
                    m.strikes = 0;
                    Motions::sync(m);
                    return;
                }
            } else {
                m.strikes = 0;
            }
            if self.pre_dg3b_reset_heading {
                // The un-turning sabotage: force the wire heading over the
                // turn node's — she does the footwork but never faces round.
                m.sim.obj.position.frame = recv.frame;
                Motions::sync(m);
            }
            return;
        }
        // §3.11.1: `keep_heading = is_moving_to()` at this instant — here the
        // node list is empty (the branch above returned while a node runs), so
        // it is FALSE and the received heading WILL be applied as she walks in.
        m.keep_heading = false;
        m.target = Some(recv);
    }

    /// **Item DG3b — §3.11's interpolation node walk** for one idle creature:
    /// move her toward the received `Position` at `max_speed · dt`, completing
    /// the node within `DESIRED_DISTANCE`. Origin toward the target and heading
    /// slerped by the same fraction; the objcell is adopted on completion.
    /// Runs only when no §3.8 node steers her (then the prediction owns her).
    fn smooth(m: &mut Motion, dt: f32) {
        if !m.sim.moveto.is_idle() {
            return;
        }
        let Some(target) = m.target else {
            return;
        };
        let offset = m.sim.obj.position.get_offset(&target);
        let dist = offset.length();
        if !dist.is_finite() || dist < DESIRED_DISTANCE {
            // §3.11.1 effect 1: within `DESIRED_DISTANCE` of the received
            // position, apply its heading UNLESS `keep_heading`, and stop. This
            // is the one place a received heading is applied — the attacking
            // creature, standing in place, aimed at the player by the position
            // stream. With `keep_heading` (a node running) the current heading
            // is held instead (the node owns it).
            let held = m.sim.obj.position.frame.quat();
            m.sim.obj.position = target;
            if m.keep_heading || m.latched {
                if let Some(f) = ac_types::frame::Frame::new(m.sim.obj.position.frame.origin, held)
                {
                    m.sim.obj.position.frame = f;
                }
            }
            m.target = None;
            m.strikes = 0;
            return;
        }
        let cap = ac_physics::rates::max_speed(m.sim.obj.inq_run_rate()) * dt;
        let step = dist.min(cap.max(0.0));
        let t = if dist > 0.0 {
            (step / dist).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let new_origin = m.sim.obj.position.frame.origin + offset / dist * step;
        // §3.11.1 effect 3: the per-step offset rotates toward the received
        // heading, UNLESS `keep_heading` (a node running) zeroes that rotation.
        // In this client the interpolation node runs only when no §3.8 node is
        // active, so `keep_heading` is false and the received heading is applied
        // — DG9: an attacking creature turns to face the player as the server
        // aims it through the position stream. (A running node steers the
        // heading itself, in the sim step, not here.)
        let q = if m.keep_heading || m.latched {
            m.sim.obj.position.frame.quat()
        } else {
            ac_types::frame::Frame::interpolate_rotation(
                &m.sim.obj.position.frame,
                &target.frame,
                t,
            )
        };
        if let Some(f) = ac_types::frame::Frame::new(new_origin, q) {
            m.sim.obj.position.frame = f;
        }
    }

    /// Sync the drawn `cell`/`frame`/`style`/`command` from the integrated
    /// object after a step or an apply.
    fn sync(m: &mut Motion) {
        let pos = m.sim.obj.position;
        m.cell = pos.objcell.raw();
        let q = pos.frame.quat();
        m.frame = Frame {
            origin: pos.frame.origin.to_array(),
            quat: [q.w, q.x, q.y, q.z],
        };
        m.style = m.sim.obj.interpreted.current_style;
        m.command = m.sim.obj.interpreted.forward_command;
    }

    /// **Item DG3 — her OWN table's ground rates** (`animation.md` §3.5's law:
    /// `rate = MotionData.velocity + Σ pos_frames/(high−low+1)·framerate`, per
    /// unit speed; omega likewise from the frames' z-rotation). One entry per
    /// cycle and per modifier, keyed `(style, command)`; the fallbacks are
    /// `RateTable::ground_rate`'s.
    /// **Item PU1** — DG3's builder over ANY table by its DID: the player's
    /// own `MTABLE` rates (`PhysicsObj::substate_table`). `None` when the
    /// record does not parse.
    pub(crate) fn rate_table_for(
        &mut self,
        records: &mut Records<'_>,
        mtable: u32,
    ) -> Option<RateTable> {
        let table = self.table(records, DataId::new(mtable))?;
        Some(self.build_rate_table(records, &table))
    }

    fn build_rate_table(&mut self, records: &mut Records<'_>, table: &MotionTable) -> RateTable {
        let mut rt = RateTable {
            default_style: table.default_style,
            ..Default::default()
        };
        // **Item DG3e (§3.15.8)** — `seq.velocity`/`seq.omega` are the MotionData's
        // OWN six-float vectors (velocity zero for every locomotion command in the
        // shipped data — only the two `SideStepRight` tables carry one; omega the
        // turn cycles). The `pos_frames` root motion is applied per frame by the
        // queue from the PLAYING node (`MotionInterp::step_root`), so a rootless
        // link moves the body zero. The `pos_frames` cycle AVERAGE is still
        // computed here as `pos_frame_rate` — the FALLBACK translation for an
        // object with no animation queue (a test); production uses the per-frame
        // path.
        let mut rate_of = |md: &ac_dat::motion::MotionData| -> Rate {
            let vel = md.velocity.map_or(glam::Vec3::ZERO, glam::Vec3::from);
            let omega = md.omega.map_or(glam::Vec3::ZERO, glam::Vec3::from);
            let mut pf_rate = glam::Vec3::ZERO;
            if let Some(ad) = md.anims.first() {
                if let Some(anim) = self.anim(records, ad.anim_id) {
                    if let Some(pf) = &anim.pos_frames {
                        let (low, high) = ad.clamped(anim.num_frames());
                        let n = (high - low + 1).max(1) as f32;
                        let mut so = glam::Vec3::ZERO;
                        for i in low..=high {
                            if let Some(f) = pf.get(i as usize) {
                                so += glam::Vec3::from(f.origin);
                            }
                        }
                        pf_rate = so / n * ad.framerate;
                    }
                }
            }
            Rate {
                velocity: vel,
                omega,
                pos_frame_rate: pf_rate,
            }
        };
        for md in &table.cycles {
            let (style, cmd) = (md.key >> 16, md.key & 0xFFFF);
            // The key packs the style's low word; restore the full style word so
            // `(style, command)` matches what `state_rate` looks up.
            let style = restyle(style, table);
            rt.cycles.insert((style, full_cmd(cmd)), rate_of(md));
        }
        for md in &table.modifiers {
            let (style, cmd) = (md.key >> 16, md.key & 0xFFFF);
            let style = if style == 0 { 0 } else { restyle(style, table) };
            rt.modifiers.insert((style, full_cmd(cmd)), rate_of(md));
        }
        rt
    }

    /// `CPartArray::UpdateParts` for one object at its sequence's current
    /// frame — the animation's own `AFrame`s in object-local space (an
    /// identity object frame and unit scale), which `drawn_transforms`
    /// composes with the real frame and scale once.
    fn pose(&mut self, m: &mut Motion) {
        let Some((did, frame)) = m.mi().current() else {
            return;
        };
        if m.posed_anim == did.raw() && m.posed_frame == frame {
            return;
        }
        let Some(anim) = m.anims.get(&did.raw()).cloned() else {
            return;
        };
        let identity = Frame {
            origin: [0.0; 3],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        ac_world::animpose::pose(&identity, &anim, frame as f32, [1.0; 3], &mut m.parts);
        m.posed_anim = did.raw();
        m.posed_frame = frame;
    }

    /// `CPhysics::UseTime` over every tracked creature (`animation.md` §3.11,
    /// `frame.md` §3.4): each object's own stepper chunks the elapsed time
    /// into physics steps; per step `HandleMovement` then `CSequence::update`
    /// (`PhysicsObj::step_motion`'s order); then the pose. Answers the hooks
    /// every crossed frame queued (§3.4.2 step 2 — `direction` 0 or the play
    /// direction), per creature, for the effects world's pass 2.
    pub fn step(&mut self, now: f64) -> Vec<(u32, Vec<AnimHook>)> {
        self.step_with(now, true, None)
    }

    /// **Item CO5f — `CPhysics::UseTime`'s object order** (`collision.md`
    /// §3.15.6, A·R213): the sweep walks `CObjectMaint`'s `LongHash` —
    /// 128 buckets, `bucket = ((id >> 8) ^ id) & 127`, "buckets 0 … 127
    /// ascending and each chain head-first", a new node pushed at the FRONT
    /// of its chain. "So the per-quantum order is a fixed function of the
    /// object id — not creation order, not cell order, not distance from the
    /// player" — and the local player is an ordinary entry in it
    /// (§3.15.9(f) 15: "with the local player interleaved in it — not all
    /// creatures then the player"). Every tracked creature, plus `player`
    /// when given, at its slot.
    pub fn step_order(&self, player: Option<u32>) -> Vec<u32> {
        // (bucket ascending, newest first within it): the player is the
        // oldest node (`seq` 0) — created at login, before the creatures
        // around him [DERIVED — §3.15.6 states push-front and the player's
        // own object precedes the creates his login receives].
        let mut rows: Vec<(u32, u64, u32)> = self
            .motions
            .values()
            .filter(|m| !self.invisible.contains(&m.id))
            .map(|m| (Motions::bucket(m.id), m.seq, m.id))
            .collect();
        if let Some(p) = player {
            if !self.motions.contains_key(&p) {
                rows.push((Motions::bucket(p), 0, p));
            }
        }
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        rows.into_iter().map(|r| r.2).collect()
    }

    /// **Item CO5h — the player's own step, one line per quantum he did not
    /// move freely** (the instrument): his verdict, the blocker and the
    /// blocker's stick state — `armed d=…` (steering: retreating or closing),
    /// `lapsed` (tracked, stick expired — an inert body until the shard's next
    /// `0xF74C`), or `no-stick` (never stuck). Printed by the owner after his
    /// step at his slot in the sweep; the range gate is the creatures'.
    pub fn jam_player_step(
        &mut self,
        now: f64,
        before: &Position,
        after: &Position,
        v: &ac_physics::object::StepVerdict,
    ) {
        if !(self.jam_log || self.jam_sink) || self.pre_co5h_partial_line {
            return;
        }
        let moved = (after.frame.origin - before.frame.origin).length();
        // **Item QM2** — print on EVERY quantum, a free step included. Until
        // QM2 a step that hit nothing printed nothing, so the log showed his
        // position only on the quanta he was blocked or slid: between two
        // printed lines he could cross a creature with no record at all, and
        // the entering step of every overlap episode in the recorded
        // `acre-44e8f06-20260922-005913.log` fell in one of those gaps.
        let verdict = if v.blocked && v.sphere_slide.is_some() {
            slid_blocked_token(v)
        } else if v.blocked {
            "COLLIDED"
        } else if v.sphere_slide.is_some() {
            "SLID"
        } else {
            "OK"
        };
        let (by, blocker) = match (v.blocked_by_object, v.blocked_by_static) {
            (Some(g), _) => {
                let state = match self.motions.get(&g) {
                    Some(m) => match m.sim.obj.sticky.as_ref() {
                        Some(st) if st.is_stuck() => format!(
                            "armed d={:+.3} remaining={:.2}",
                            st.last.map_or(f32::NAN, |l| l.d),
                            st.deadline - now
                        ),
                        _ => match m.unstuck_at {
                            Some(t) => format!("lapsed since={t:.3} ({:.2} s)", now - t),
                            None => "no-stick".to_string(),
                        },
                    },
                    None => "untracked".to_string(),
                };
                let d = self
                    .motions
                    .get(&g)
                    .map(|m| {
                        let r = m.sim.obj.body.spheres.first().map_or(0.436, |s| s.radius);
                        m.sim.obj.position.distance(after) - r - self.player_radius
                    })
                    .unwrap_or(f32::NAN);
                (format!("{g:#010x}"), format!("blocker={state} gap={d:+.3}"))
            }
            (None, Some((did, idx))) => (
                format!("static {did:#010x}/{idx}"),
                "blocker=static".to_string(),
            ),
            (None, None) if v.collided_env => {
                ("the environment".to_string(), "blocker=env".to_string())
            }
            _ if verdict == "OK" => ("nothing".to_string(), "blocker=none".to_string()),
            _ => ("?".to_string(), "blocker=?".to_string()),
        };
        let o = after.frame.origin;
        // **Item QM2** — the blocker's position AS HIS WALK TESTED IT beside
        // the position it actually holds this quantum. A surface carrying a
        // stale copy of a creature shows as a non-zero Δ here instead of being
        // inferred from the geometry afterwards (`collision.md` §3.15.6: each
        // body sees its neighbours at their post-step or pre-step positions,
        // decided by the GUIDs — never at a position older than that).
        let tested = match (v.blocked_by_object, v.blocked_at) {
            (Some(g), Some(t)) => {
                let live = self
                    .motions
                    .get(&g)
                    .map(|m| m.sim.obj.position.frame.origin);
                match live {
                    // the tested centre is the sphere's, the live origin the
                    // body's: compare in the plane, which is what a ring turns on
                    Some(l) => format!(
                        " tested [{:.3} {:.3}] live [{:.3} {:.3}] Δ={:.3}",
                        t.x,
                        t.y,
                        l.x,
                        l.y,
                        ((t.x - l.x).powi(2) + (t.y - l.y).powi(2)).sqrt()
                    ),
                    None => format!(" tested [{:.3} {:.3}] live untracked", t.x, t.y),
                }
            }
            _ => String::new(),
        };
        let line = format!(
            "player step {verdict} by {by} t={now:.3} {blocker} moved={moved:.3} attempts={} walks={} at [{:.3} {:.3}]{tested}",
            v.insert_attempts, v.cell_walks, o.x, o.y
        );
        // Item PH1: a free quantum reaches the console only under
        // `--trace-steps`; the sink keeps it either way.
        let free = verdict == "OK" && blocker == "blocker=none";
        let to_console = self.trace_steps || !free;
        if let Some(c) = self.console_capture.as_mut().filter(|_| to_console) {
            c.push(line.clone());
        }
        jam_emit(
            self.jam_log && to_console,
            self.jam_sink,
            &mut self.jam_lines,
            line,
        );
    }

    /// Item CO5h's sabotage knob on every tracked creature (`parity
    /// wedge-opens` [j] only): `PhysicsObj::sabotage_transition_on_equal_origin`.
    pub fn sabotage_transition_on_equal_origin(&mut self, on: bool) {
        for m in self.motions.values_mut() {
            m.sim.obj.sabotage_transition_on_equal_origin = on;
        }
    }

    /// `HashBase`'s bucket of an object id (§3.15.6): `((id >> 8) ^ id) & 127`.
    /// **Item SW2** — the local player's position as the sweep holds it at the current slot
    /// (`quantum.md` §3.1 step 2: an entry after his reads his new position, one before it
    /// his last).
    pub fn player_pos(&self) -> Option<Position> {
        self.player_pos
    }

    pub fn bucket(id: u32) -> u32 {
        ((id >> 8) ^ id) & 127
    }

    /// The sweep with the local player interleaved at his bucket slot: `player`
    /// is his id and the callback that steps him (returning his position before
    /// and after, and his velocity — so the creatures after him in the order see
    /// him where he NOW stands, and the sticky target reads his live position).
    /// **Item PH2:** `creatures` is the one sweep's gate (`physics/frame.md`
    /// §3.4) — `false` runs the player's callback alone (his sim gates itself)
    /// and steps no creature; the table stands as the last sweep left it.
    pub fn step_with(
        &mut self,
        now: f64,
        creatures: bool,
        player: Option<(u32, PlayerStep<'_>)>,
    ) -> Vec<(u32, Vec<AnimHook>)> {
        let (player_id, mut player_cb) = match player {
            Some((id, cb)) => (Some(id), Some(cb)),
            None => (None, None),
        };
        let ids: Vec<u32> = self.step_order(player_id);
        let mut entry = |_id: u32, m: &Motions, walk: &WalkSoFar| match player_cb.as_mut() {
            Some(cb) => match cb(m, &walk.moves) {
                Some((before, after, vel)) => EntryStep::Moved { before, after, vel },
                None => EntryStep::Nothing,
            },
            None => EntryStep::Nothing,
        };
        self.walk(now, creatures, &ids, player_id, &mut entry)
    }

    /// **Item SW2 — the one sweep's order** (`collision.md` §3.15.6, `quantum.md` §1 item 1):
    /// every entry the sweep steps — the tracked creatures, the local player, and `others`
    /// (the gravity bodies and the doors) — by GUID bucket ascending, and within a bucket the
    /// newest node first, on the ONE creation sequence `seq` every kind shares.
    pub fn sweep_order(
        &self,
        player: Option<u32>,
        others: &[u32],
        seq: &dyn Fn(u32) -> u64,
    ) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .motions
            .values()
            .filter(|m| !self.invisible.contains(&m.id))
            .map(|m| m.id)
            .collect();
        if let Some(p) = player {
            if !self.motions.contains_key(&p) {
                ids.push(p);
            }
        }
        ids.extend(
            others
                .iter()
                .copied()
                .filter(|g| !self.motions.contains_key(g)),
        );
        ids.sort_by(|a, b| {
            Motions::bucket(*a)
                .cmp(&Motions::bucket(*b))
                .then(seq(*b).cmp(&seq(*a)))
        });
        ids.dedup();
        ids
    }

    /// **Item SW2 — the one sweep**: `ids` in order, every entry stepped at its slot — a
    /// tracked creature by her own `update_object` here, every other entry (the player, a
    /// gravity body, a door) by `entry` — each seeing the changes the entries before it made
    /// ([`WalkSoFar`]). `creatures` is the sweep's gate (`physics/frame.md` §3.4): `false`
    /// steps the player's entry alone (his sim gates itself) and nothing else.
    pub fn step_sweep(
        &mut self,
        now: f64,
        creatures: bool,
        ids: &[u32],
        player_id: Option<u32>,
        entry: SweepEntry<'_>,
    ) -> Vec<(u32, Vec<AnimHook>)> {
        self.walk(now, creatures, ids, player_id, entry)
    }

    fn walk(
        &mut self,
        now: f64,
        creatures: bool,
        ids: &[u32],
        player_id: Option<u32>,
        entry: SweepEntry<'_>,
    ) -> Vec<(u32, Vec<AnimHook>)> {
        let mut out = Vec::new();
        self.clock = now;
        // Item CO5: the moves already made this tick — `(id, start cell, new
        // cell, origin delta)` — so a creature stepped later sees the earlier
        // ones where they NOW stand (`MovedOverlay`), as retail's live object
        // list does; two creatures blipped in one tick cannot share a spot.
        // Item SW2: and every door re-posed earlier in the sweep.
        let mut walk = WalkSoFar::default();
        for &id in ids {
            let is_player = Some(id) == player_id;
            if !is_player && !self.motions.contains_key(&id) {
                // Item SW2: a gravity body or a door — an ordinary entry at its slot.
                if !creatures {
                    continue;
                }
                match entry(id, &*self, &walk) {
                    EntryStep::Moved { before, after, .. } => {
                        let delta = after.frame.origin - before.frame.origin;
                        if delta != glam::Vec3::ZERO || after.objcell != before.objcell {
                            walk.moves
                                .push((id, before.objcell.raw(), after.objcell.raw(), delta));
                        }
                    }
                    EntryStep::Replaced(r) => walk.replaced.push(r),
                    EntryStep::Nothing => {}
                }
                continue;
            }
            if is_player {
                // §3.15.6 item 4: "The local player earns one extra thing and
                // nothing else … It is otherwise an ordinary entry."
                // Item CO5h: the moves made before his slot — §3.15.6: the
                // player is an ordinary entry, last in the recorded fight, and
                // "a creature sees some of its neighbours at their POST-step
                // positions and the rest at their PRE-step positions" — so he
                // sees every creature stepped before him where it NOW stands.
                // Until CO5h he stepped on the start-of-tick surface: a drudge
                // that had just retreated was still a wall for him, and one
                // that had just closed was not there yet — he stepped into it
                // and stood inside its contact the next quantum (26 % of his
                // discards in the recording).
                if let EntryStep::Moved { before, after, vel } = entry(id, &*self, &walk) {
                    self.player_pos = Some(after);
                    self.player_vel = vel;
                    let delta = after.frame.origin - before.frame.origin;
                    if delta != glam::Vec3::ZERO || after.objcell != before.objcell {
                        walk.moves
                            .push((id, before.objcell.raw(), after.objcell.raw(), delta));
                    }
                    // QM1 step 25 on HIS quantum: the sticky feed to his voyeurs.
                    self.feed_voyeurs(id, &after, vel, now);
                }
                continue;
            }
            if !creatures {
                continue;
            }
            let Some(mut m) = self.motions.remove(&id) else {
                continue;
            };
            // Item RC1: no cell — `update_object` returns at once (§3.5).
            if m.unplaced {
                self.motions.insert(id, m);
                continue;
            }
            let start = m.sim.obj.position;
            let node_before = !m.sim.moveto.is_idle();
            // QM1 (`quantum.md` §3.1 step 2): `update_object` reads the
            // player's `m_position` as it stands at this slot.
            m.sim.player = self.player_pos;
            // Item CO5c: the sticky target as the object list knows it this
            // frame (`GetObjectA` — the player or a tracked creature).
            m.sim.obj.sticky_live = m
                .sim
                .obj
                .sticky
                .as_ref()
                .and_then(|st| self.resolve_target(st.target))
                .map(|(p, v, _)| (p, v));
            // Item FX10: the same-tick overlay wraps the ONE landscape, for a body CO2's gate
            // lets step on it.
            if !walk.is_empty() && m.sim.land.is_some() {
                if let Some(base) = self.land.as_ref() {
                    m.sim.land = Some(walk.overlay(base.clone()));
                }
            }
            // `CPhysics::UseTime`: the MoveTo machine then `CSequence::update`,
            // over her own per-object clock (no render sweep), integrating the
            // animation's root motion (§3.5). A step error leaves her where she
            // was — the next `0xF748` re-places her.
            // §3.11's `dt`: the render-frame elapsed, not the physics quantum.
            let dt = (now - m.last_now).max(0.0) as f32;
            m.last_now = now;
            // Item CO5: the interpolation queue walks her INSIDE `step_object`'s
            // quanta (`PhysicsObj::step_in` — the offset through the transition,
            // the ladder, the blip's placement at the quantum's top); nothing
            // moves her origin outside the transition.
            let placements = m.sim.obj.placements;
            if self.sabotage_surviving_normal && m.sim.obj.sliding_normal.is_none() {
                m.sim.obj.sliding_normal = m.kept_normal;
            }
            let contact_before = m.sim.obj.contact();
            let forward_before = m.sim.obj.interpreted.forward_command;
            m.stepped = m.sim.step_object(now).map_or(0, |r| r.steps);
            // Item TOUCH1: her collision reports (§3.7.1) go to no slot — dropped at
            // her own step, no walk.
            m.sim.obj.collision_reports.clear();
            // Item TOUCH2: her folded-`DoCollision` plays (§3.14.4), at her own step.
            Self::owe_default_script_plays(&mut self.default_script_plays, id, &mut m.sim.obj);
            Motions::note_forward(
                id,
                forward_before,
                &m,
                "the quantum (HitGround / LeaveGround / MoveTo / blip)",
            );
            // Item RC2 — one line per ethereal body's stepped frame that moved it
            // or changed its contact: the planes its environment walk left
            // (`remote-objects.md` §3.7: the environment collides an ethereal
            // mover; only bodies pass).
            if m.sim.obj.state & ac_physics::object::state_bits::ETHEREAL != 0
                && m.stepped > 0
                && (m.sim.obj.position != start || m.sim.obj.contact() != contact_before)
            {
                let o = &m.sim.obj;
                let p = o.position.frame.origin;
                let plane = |c: Option<ac_physics::collide::transition::ContactPlane>| {
                    c.map_or("none".to_string(), |c| {
                        let n = c.plane.normal;
                        format!("n [{:.3} {:.3} {:.3}] d {:.3}", n.x, n.y, n.z, c.plane.d)
                    })
                };
                println!(
                    "ethereal: {id:#010x} state {:#x} quanta {} {:#010x} z {:.3} -> {:#010x} [{:.3} {:.3} {:.3}] contact {} walkable {} plane {} last_known {} sliding {}",
                    o.state,
                    m.stepped,
                    start.objcell.raw(),
                    start.frame.origin.z,
                    o.position.objcell.raw(),
                    p.x,
                    p.y,
                    p.z,
                    o.contact(),
                    o.on_walkable(),
                    plane(o.contact_plane),
                    plane(o.last_known_contact_plane),
                    o.sliding_normal
                        .map_or("none".to_string(), |n| format!("[{:.3} {:.3} {:.3}]", n.x, n.y, n.z)),
                );
            }
            if self.sabotage_surviving_normal {
                m.kept_normal = m.sim.obj.sliding_normal.or(m.kept_normal);
            }
            if self.pre_co5_smooth {
                // The pre-CO5 sabotage: DG3b's origin-moving walk, no transition.
                Motions::smooth(&mut m, dt);
            } else if m.sim.obj.placements != placements {
                // Item OB1: the quantum's placement is §5's blip.
                if let Some(pl) = m.sim.obj.last_placement {
                    log_placement(
                        "the quantum's blip (InterpolationManager, SetPositionSimple 0x1012)",
                        id,
                        m.sim.obj.state,
                        &pl,
                    );
                }
                // A blip planted her with the node's whole frame (§3.11.1): the
                // per-position `keep_heading` starts over.
                m.sim.last_placement = m.sim.obj.last_placement;
                m.keep_heading = false;
                m.latched = false;
            }
            // Item CO5c: §3.8's Sticky bit — the MoveTo's arrival hands off to
            // `StickTo` with the followed object's radius and position.
            if let Some(gid) = m.sim.moveto.sticky_handoff.take() {
                if !self.pre_co5c_ignore_sticky {
                    let (pos, radius) = match self.resolve_target(gid) {
                        Some((p, _, r)) => (Some(p), r),
                        None => (None, 0.0),
                    };
                    m.sim.obj.stick_to(gid, radius, pos, now);
                }
            }
            // QM1 step 25 on HER quantum: the feed to whoever is stuck to her.
            if m.stepped > 0 {
                let (pos, vel) = (m.sim.obj.position, m.sim.obj.cached_velocity);
                self.feed_voyeurs(id, &pos, vel, now);
            }
            // Item CO5b — the instrument: the quantum's state changes.
            if jam_in_range(
                self.jam_log || self.jam_sink,
                self.player_pos.as_ref(),
                self.selected,
                &m,
            ) {
                let head = jam_head(&self.names, id, now);
                let events = m
                    .sim
                    .obj
                    .interp
                    .as_mut()
                    .map(|i| i.take_events())
                    .unwrap_or_default();
                for e in events {
                    let line = match e {
                        ac_physics::interp::Event::Reached { distance } => {
                            format!("{head} node reached d={distance:.3} heading applied=no")
                        }
                        ac_physics::interp::Event::Failed {
                            node_fail_counter,
                            ratio,
                            distance,
                        } => {
                            format!("{head} node FAILED n={node_fail_counter} progress={ratio:.2} to-go={distance:.3}")
                        }
                    };
                    jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
                }
                if m.sim.obj.placements != placements {
                    if let Some(pl) = m.sim.obj.last_placement {
                        let o = pl.placed.frame.origin;
                        let r = pl.requested.frame.origin;
                        let placed = if !pl.free {
                            "none(stays)".to_string()
                        } else if pl.ring == 0 {
                            "spot".to_string()
                        } else {
                            format!("ring {} heading {}", pl.ring, pl.heading)
                        };
                        let line = format!(
                            "{head} BLIP spot-env={} placed={} at {:#010x} [{:.3} {:.3} {:.3}] from [{:.3} {:.3} {:.3}] moved={:.3} hdg carried={:.1}",
                            if pl.initial_env_ok { "ok" } else { "blocked" },
                            placed,
                            pl.placed.objcell.raw(), o.x, o.y, o.z, r.x, r.y, r.z,
                            (o - r).length(),
                            pl.placed.frame.heading()
                        );
                        jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
                    }
                }
                // Item CO5c: the sticky manager's changes.
                let sticky_events = m
                    .sim
                    .obj
                    .sticky
                    .as_mut()
                    .map(|s| s.take_events())
                    .unwrap_or_default();
                for e in sticky_events {
                    let line = match e {
                        ac_physics::sticky::Event::Stuck { target, target_radius, armed } => format!(
                            "{head} STICKY armed -> {target:#010x} r_target={target_radius:.3} armed={armed} (1.0 s)"
                        ),
                        ac_physics::sticky::Event::Steer(st) => format!(
                            "{head} sticky steer d={:+.3} scalar={:+.3} bearing={:.1} from_cache={}",
                            st.d, st.scalar, st.bearing, st.from_cache
                        ),
                        ac_physics::sticky::Event::Refreshed { moved } => {
                            format!("{head} sticky target refreshed (moved {moved:.3})")
                        }
                        ac_physics::sticky::Event::Unstuck(u) => format!("{head} UNSTUCK by {u:?}"),
                    };
                    jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
                }
                for u in std::mem::take(&mut m.sim.obj.unsticks) {
                    let line = format!("{head} UNSTUCK by {u:?}");
                    jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
                    m.unstuck_at = Some(now);
                }
                if m.sim.obj.is_stuck() {
                    m.unstuck_at = None;
                }
                // Item CO5d: a sticky steer the transition refused or slid —
                // the verdict and the blocker, one line per such quantum.
                if m.sim.obj.is_stuck() && m.stepped > 0 {
                    let v = &m.sim.obj.last_step;
                    let d = m
                        .sim
                        .obj
                        .sticky
                        .as_ref()
                        .and_then(|st| st.last)
                        .map_or(f32::NAN, |st| st.d);
                    let steer = m.sim.obj.last_sticky_offset.length();
                    let moved = (m.sim.obj.position.frame.origin - start.frame.origin).length();
                    if v.blocked || v.sphere_slide.is_some() {
                        // COLLIDED: refused outright; DISCARDED: still SLID_TS on
                        // the third attempt — the step restored whole
                        // (§3.15.9(f) 3), the last slide's target named.
                        let verdict = if v.blocked && v.sphere_slide.is_some() {
                            slid_blocked_token(v)
                        } else if v.blocked {
                            "COLLIDED"
                        } else {
                            "SLID"
                        };
                        let by = match (v.blocked_by_object, v.blocked_by_static) {
                            (Some(g), _) => format!("{g:#010x}"),
                            (None, Some((did, idx))) => format!("static {did:#010x}/{idx}"),
                            (None, None) if v.collided_env => "the environment".to_string(),
                            _ => "?".to_string(),
                        };
                        // Item CO5e: the mover's and the blocker's positions, so
                        // a log gives the hit angle directly.
                        let me = m.sim.obj.position.frame.origin;
                        let other = v
                            .blocked_by_object
                            .and_then(|g| self.resolve_target(g))
                            .map(|(p, _, _)| p.frame.origin);
                        // Item CO5h: the three writers of the quantum's ONE
                        // offset frame, each as it was produced; item QM1: the
                        // frame the transition walked is the LAST writer's
                        // alone (`frame=<writer>`), never their sum
                        // (`quantum.md` §7.1 W1) — CO5h's `total` column is
                        // retired.
                        let sk = m.sim.obj.last_sticky_offset;
                        let rt = m.sim.obj.last_root_offset;
                        let ip = m.sim.obj.last_interp_offset;
                        let fr = m.sim.obj.last_offset;
                        let writer = m.sim.obj.last_offset_writer.name();
                        let anim = m.playing().map_or("none".to_string(), |(a, f)| {
                            format!("{:#010x} f{f}", a.raw())
                        });
                        let where_ = format!(
                            "me [{:.3} {:.3}] blocker {}",
                            me.x,
                            me.y,
                            other.map_or("[?]".to_string(), |o| format!("[{:.3} {:.3}]", o.x, o.y))
                        );
                        let line = if self.pre_co5h_partial_line {
                            format!("{head} sticky step {verdict} by {by} at d={d:+.3} (steer {steer:.3} m, moved {moved:.3} m) {where_}")
                        } else {
                            format!(
                                "{head} sticky step {verdict} by {by} at d={d:+.3} (steer {steer:.3} m, moved {moved:.3} m) {where_} sticky=[{:+.3} {:+.3}] root=[{:+.3} {:+.3}] interp=[{:+.3} {:+.3}] frame={writer} [{:+.3} {:+.3}] anim={anim}",
                                sk.x, sk.y, rt.x, rt.y, ip.x, ip.y, fr.x, fr.y
                            )
                        };
                        jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
                    }
                }
                let node_after = !m.sim.moveto.is_idle();
                if node_before != node_after {
                    let line = format!(
                        "{head} MoveTo/TurnTo node {} (followed {:?}) drawn hdg={:.1}",
                        if node_after { "begin" } else { "end" },
                        m.sim.moveto.followed,
                        m.sim.obj.position.frame.heading()
                    );
                    jam_emit(self.jam_log, self.jam_sink, &mut self.jam_lines, line);
                }
            } else {
                if let Some(i) = m.sim.obj.interp.as_mut() {
                    i.events.clear();
                }
                if let Some(st) = m.sim.obj.sticky.as_mut() {
                    st.events.clear();
                }
                if !m.sim.obj.unsticks.is_empty() {
                    m.unstuck_at = Some(now);
                }
                m.sim.obj.unsticks.clear();
                if m.sim.obj.is_stuck() {
                    m.unstuck_at = None;
                }
            }
            if m.sim.land.is_some() {
                m.sim.land = self.land.clone();
            }
            let end = m.sim.obj.position;
            let delta = end.frame.origin - start.frame.origin;
            if delta != glam::Vec3::ZERO || end.objcell != start.objcell {
                walk.moves
                    .push((id, start.objcell.raw(), end.objcell.raw(), delta));
            }
            if end.objcell != start.objcell {
                self.cell_changes.push(id);
            }
            let ev = m.sim.obj.take_motion_events();
            let mut hooks = Vec::new();
            for c in &ev.crossings {
                let Some(anim) = m.anims.get(&c.anim.raw()).cloned() else {
                    continue;
                };
                let Some(f) = anim.part_frame(c.frame) else {
                    continue;
                };
                hooks.extend(
                    f.hooks
                        .iter()
                        .filter(|h| h.direction == 0 || h.direction == c.dir)
                        .cloned(),
                );
            }
            if !hooks.is_empty() {
                out.push((id, hooks));
            }
            Motions::sync(&mut m);
            self.pose(&mut m);
            self.motions.insert(id, m);
        }
        out
    }
}

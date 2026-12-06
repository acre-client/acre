//! The moving object: the sequence integrator and one physics step. From
//! `specs/physics/movement.md` §3.6 (the integration pipeline) driven by
//! `specs/physics/frame.md` §3.4 (the timestep), and — with a landscape —
//! `specs/physics/collision.md` §3.2/§3.7 (the ballistic step and the adoption of a
//! transition).
//!
//! One step is:
//!
//! ```text
//! UpdatePositionInternal(quantum) -> offset:
//!   offset = identity
//!   apply_physics(offset, quantum):  offset.origin += dt · velocity   (LOCAL)
//!                                    offset.rotate(dt · omega)        (local axis-angle)
//!   if NOT on_walkable: offset.origin ×= 0    # airborne: animation does not translate
//!   else                offset.origin ×= scale
//!   new = position.frame ∘ offset             # Frame::combine
//! ```
//!
//! so on flat ground the per-step displacement is `R(frame) · v_local · quantum`.

use glam::Vec3;

use ac_types::frame::Frame;
use ac_types::position::Position;

use std::collections::BTreeMap;

use crate::collide::transition::{CollidedObject, ContactPlane, TransitionInput, TransitionResult};
use crate::collide::{ballistic, consts, Body, Landscape, PlaneWalk};
use crate::command::{command, HoldKey};
use crate::rates::{self, Rate};
use ac_world::motionqueue::{InterpretedCommands, MotionEvents, MotionInterp};

use crate::state::{
    apply_raw_movement, contact_allows_move, InterpretedMotionState, RawMotionState,
};
use crate::time::{StepOutcome, Stepper};

/// `transient_state` bits (`movement.md` §3.4/§3.6, `collision.md` §3.1).
pub mod transient {
    pub const CONTACT: u32 = 0x1;
    pub const ON_WALKABLE: u32 = 0x2;
    pub const SLIDING: u32 = 0x4;
    pub const WATER_CONTACT: u32 = 0x8;
    pub const STATIONARY_FALL: u32 = 0x10;
    pub const STATIONARY_STOP: u32 = 0x20;
    pub const STATIONARY_STUCK: u32 = 0x40;
    /// Only active objects are stepped (`frame.md` §3.4).
    pub const ACTIVE: u32 = 0x80;
    /// `CHECK_ETHEREAL_TS` — a `set_ethereal(0)` found an overlap; retried
    /// at the top of every quantum (`quantum.md` §3.2 step 6).
    pub const CHECK_ETHEREAL: u32 = 0x100;
}

/// `PhysicsState` bits this crate reads (`collision.md` §3.1).
pub mod state_bits {
    /// `STATIC_PS` — `set_active(1)` refuses it (`quantum.md` §3.1 step 3).
    pub const STATIC: u32 = 0x1;
    pub const ETHEREAL: u32 = 0x4;
    /// `HIDDEN_PS` — a portal-space body: no animation clock, no scaling, no
    /// ballistics; the managers still run (`quantum.md` §3.3, §7.2 A10).
    pub const HIDDEN: u32 = 0x4000;
    /// `FROZEN_PS` — `update_object`'s third gate (`quantum.md` §3.1).
    pub const FROZEN: u32 = 0x1000000;
    pub const REPORT_COLLISIONS: u32 = 0x8;
    pub const MISSILE: u32 = 0x40;
    /// `ALIGNPATH_PS` — the nose follows the path (`collision.md` §3.14.2).
    pub const ALIGNPATH: u32 = 0x100;
    /// `PATHCLIPPED_PS` — a server label the client never reads (§3.14.1); the
    /// path-clip comes from `MISSILE_PS`.
    pub const PATHCLIPPED: u32 = 0x200;
    /// `NODRAW_PS` — the impact `0xF74B` hides the husk (§3.14.5).
    pub const NODRAW: u32 = 0x20;
    /// `IGNORE_COLLISIONS_PS`.
    pub const IGNORE_COLLISIONS: u32 = 0x10;
    /// `REPORT_COLLISIONS_AS_ENVIRONMENT_PS` — `report_object_collision` hands a
    /// contact with such an object to `report_environment_collision` (§3.15.5),
    /// and `report_object_collision_end` reports nothing for it (§3.7.1).
    pub const REPORT_COLLISIONS_AS_ENVIRONMENT: u32 = 0x20_0000;
    /// `SCRIPTED_COLLISION_PS` — play the stored `default_script` on impact
    /// (§3.14.4).
    pub const SCRIPTED_COLLISION: u32 = 0x8000;
    /// Gravity-bound: the object needs contact to move (§3.4).
    pub const GRAVITY: u32 = 0x400;
    pub const LIGHTING_ON: u32 = 0x800;
    pub const INELASTIC: u32 = 0x20000;
    pub const EDGE_SLIDE: u32 = 0x400000;
    pub const SLEDDING: u32 = 0x800000;
    /// The constructor's default (`collision.md` §3.1): EDGE_SLIDE | LIGHTING_ON |
    /// GRAVITY | REPORT_COLLISIONS.
    pub const DEFAULT: u32 = EDGE_SLIDE | LIGHTING_ON | GRAVITY | REPORT_COLLISIONS;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PhysicsError {
    /// The (style, command) pair is outside the rate table the specs publish. Refusing
    /// beats standing still or guessing — see `rates`' module docs.
    #[error("no specced ground rate for style {style:#010X} command {command:#010X}")]
    NoRate { style: u32, command: u32 },
    /// `adjust_to_outside` left the world.
    #[error("position left the world: cell {cell:#010X}")]
    OffWorld { cell: u32 },
    /// A step produced a frame the client's own `IsValid` gate rejects.
    #[error("integration produced an invalid frame")]
    InvalidFrame,
    /// A collision operation was asked for without a collision surface to run it on.
    #[error("no landscape: this operation needs a collision surface (collision.md §3.5)")]
    NoLandscape,
    /// The position has no ground under it in the loaded landscape — placement cannot
    /// snap a body onto a cell that is not there (§3.10).
    #[error("no ground under cell {cell:#010X}")]
    NoGround { cell: u32 },
    /// `movement.md` §3.7: a jump the motion machine refuses, with retail's
    /// own reason code. Nothing about the body changes on a refusal.
    #[error("jump refused: {0}")]
    JumpRefused(JumpRefusal),
    /// `DoMotion`'s own error codes (`movement.md` §3.4): `0x45` = more than six
    /// pending actions.
    #[error("motion refused: error code {code:#x}")]
    MotionRefused { code: u32 },
}

/// `movement.md` §3.7 / §3.7.1's refusal codes for the two halves of a jump —
/// the three the release's ladder can answer for a local player: the ground
/// test (0x24), the charge gate's burden (0x49) and the no-jump command sets
/// (0x48). The ladder's 0x47 arms are constant-false / constant-true for a
/// player with a `PlayerDesc` and no server-installed constraint (§3.7.1 (3),
/// (7)) — exact without a variant; the head pending motion's stored error
/// ((4)) is [`JumpRefusal::PendingForbids`], the code verbatim (item LG2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum JumpRefusal {
    /// `jump_is_allowed` arm 2: under `IsCreature` ∧ `GRAVITY_PS` the transient
    /// state must carry **both** `CONTACT_TS` and `ON_WALKABLE_TS` (§3.7.1 (2),
    /// A·R200 — two `test al,imm8`, not one). The mid-air jump, and the jump
    /// off a contact steeper than the walkable gate.
    #[error("0x24: no ground contact")]
    NoContact,
    /// The charge gate's first test, `CWeenieObject::CanJump` → `load < 2.0`
    /// (§3.7.1 (5)): the carried burden is at or above twice the capacity.
    #[error("0x49: too loaded to jump")]
    TooLoaded,
    /// The charge gate's forward-command set (`Fallen`, `[0x41000012, 0x41000014]`,
    /// `Sanctuary` in 11.6096 — §3.7) or `motion_allows_jump`'s (§3.7.2).
    #[error("0x48: the forward command forbids a jump")]
    ForwardForbids,
    /// `jump_is_allowed` arm 4 (§3.7.1 (4)): the HEAD pending motion's stored
    /// `jump_error_code` is non-zero — *"the motion the body is about to play
    /// already forbids a jump"* — returned verbatim (0x48 in practice). Item
    /// LG2 (U51).
    #[error("{0:#x}: the head pending motion forbids a jump")]
    PendingForbids(u32),
    /// `jump_is_allowed` arm 3 (§3.7.1 (3)): `IsFullyConstrained` — the leash's
    /// accumulator past 0.9 × max (§3.11.2 (j), item LH1).
    #[error("0x47: fully constrained")]
    FullyConstrained,
}

impl JumpRefusal {
    pub fn code(self) -> u32 {
        match self {
            JumpRefusal::NoContact => 0x24,
            JumpRefusal::TooLoaded => 0x49,
            JumpRefusal::ForwardForbids => 0x48,
            JumpRefusal::PendingForbids(code) => code,
            JumpRefusal::FullyConstrained => 0x47,
        }
    }
}

/// `CWeenieObject::CanJump` → `CACQualities::CanJump` (`movement.md` §3.7.1 (5)):
/// `load < 2.0`, **strict** — a load of exactly 2.0 is refused; the extent
/// argument is ignored. `load` is the caller's `InqLoad` (`inventory.md` §3.13).
pub fn can_jump(load: f32) -> bool {
    load < 2.0
}

/// A successful placement's transition tail (`collision.md` §3.7's adopt body, item FX4):
/// the sliding normal, the stationary-fall counter, the kill flag, the collision normal and
/// (item TOUCH1) the `collide_object[]` list `adopt_placement` hands to
/// `handle_all_collisions`. An unheld spot (no probe ran) has none.
#[derive(Debug, Clone, PartialEq, Default)]
struct AdoptTail {
    sliding_normal: Option<Vec3>,
    frames_stationary_fall: u32,
    kill_velocity: bool,
    collision_normal: Option<Vec3>,
    collisions: Vec<CollidedObject>,
    /// Item TOUCH2 — `collided_with_environment`, `[hac.env_landing]`'s input.
    collided_env: bool,
}

impl AdoptTail {
    fn of(r: &TransitionResult) -> AdoptTail {
        AdoptTail {
            sliding_normal: r.sliding_normal,
            frames_stationary_fall: r.frames_stationary_fall,
            kill_velocity: r.kill_velocity,
            collision_normal: r.collision_normal,
            collisions: r.collisions.clone(),
            collided_env: r.collided_env,
        }
    }
}

/// **Item TOUCH1 — `CPhysicsObj::CollisionRecord`** (`collision.md` §3.7.1, A·R182): one
/// 16-byte record of `collision_table`, keyed by the OTHER object's id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollisionRecord {
    /// `PhysicsTimer::curr_time` at the moment of the touch — refreshed by every
    /// `clobber` (an ordinary contact lingers 1.0 s past its LAST touch).
    pub touched_time: f64,
    /// The OTHER object's `state & ETHEREAL_PS` at the touch.
    pub ethereal: bool,
}

/// **Item TOUCH1** — what `collision.md` §3.7.1 / §3.15.5's report path handed to a
/// weenie slot, in order. The slots' bodies in the client are `DoCollision
/// (ObjCollisionProfile)` = `mov eax,1 ; ret 4` (`+0x50`) and `DoCollisionEnd` = `ret 4`
/// (`+0x58`): nothing on the wire, nothing in state. The list exists so the owner can
/// SAY what retail would have reported (a log line); no rule reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionReport {
    /// `report_object_collision` reached a slot: `+0x54` (`missile` — I am a MISSILE, an
    /// `AtkCollisionProfile`) or `+0x50` (an `ObjCollisionProfile`). `mirror`: the OTHER
    /// object's slot, with my id (§3.15.5's second half).
    Start {
        other: u32,
        mirror: bool,
        missile: bool,
        prev_has_contact: bool,
    },
    /// The other carries `REPORT_COLLISIONS_AS_ENVIRONMENT_PS`: the contact went to
    /// `report_environment_collision` instead (§3.15.5's first arm).
    AsEnvironment { other: u32 },
    /// `report_object_collision_end` reached slot `+0x58` (`ret 4`); `mirror` as above.
    End { other: u32, mirror: bool },
}

/// `handle_all_collisions(collisions, prev_contact, prev_on_walkable)`'s input (§3.7,
/// `quantum.md` §3.6 step 23): the transition's `COLLISIONINFO` fields it reads, and the
/// two saved bits.
struct Collisions<'a> {
    /// `collide_object[]` — every object `add_object` recorded.
    collisions: &'a [CollidedObject],
    /// The `CONTACT` bit before the adopt — `track_object_collision`'s second argument.
    prev_contact: bool,
    frames_stationary_fall: u32,
    kill_velocity: bool,
    collision_normal: Option<Vec3>,
    /// The `ON_WALKABLE` bit before the adopt — the bounce gate, and the landing half of
    /// `[hac.env_landing]` (item TOUCH2).
    was_on_walkable: bool,
    /// `COLLISIONINFO::collided_with_environment` — the other half of `[hac.env_landing]`.
    collided_env: bool,
}

/// `CSequence`'s physics half (`movement.md` §3.6, `animation.md` §3.5): a local
/// velocity and omega, set from the motion table by `add_motion` and accumulated by
/// `combine_motion`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sequence {
    /// Object-local m/s — the MotionData's own six-float `velocity` (§3.15.8):
    /// zero for every locomotion command, the sidestep slide only.
    pub velocity: Vec3,
    /// Object-local rad/s.
    pub omega: Vec3,
    /// **Item DG3e (§3.15.8)** — the average ground rate the PLAYING animation's
    /// `pos_frames` integrate to, applied ONLY when the object has no animation
    /// queue (the FALLBACK; production uses `MotionInterp::step_root` per frame).
    pub pos_frame_rate: Vec3,
}

impl Sequence {
    /// `CSequence::apply_physics(offset, dt)` (§3.6): translate along the **local**
    /// velocity, then rotate about the local axis-angle `dt · omega`.
    pub fn apply_physics(&self, offset: &mut Frame, dt: f32) {
        offset.origin += self.velocity * dt;
        offset.rotate(self.omega * dt);
    }

    pub fn from_rate(r: Rate) -> Sequence {
        Sequence {
            velocity: r.velocity,
            omega: r.omega,
            pos_frame_rate: r.pos_frame_rate,
        }
    }
}

/// A physics object: its pose, its motion state, and — since C4.2 — its collision
/// state.
///
/// A step run **without** a landscape applies its animation offset directly (the
/// sphere-less path of `movement.md` §3.6, which is what `phys-track` replays); a step
/// run **with** one integrates gravity and puts the candidate frame through the
/// transition machine (`collision.md` §3.2–§3.7), which is what decides where the body
/// really ends up and what it is standing on.
#[derive(Debug, Clone)]
pub struct PhysicsObj {
    /// The object's own id — what `FindObjCollisions` skips as "the mover
    /// itself" (§3.15.1) and what a report names. 0 for a body with none.
    pub id: u32,
    /// The mover's weenie, as `OBJECTINFO::init` seeds the four bits
    /// `IS_IMPENETRABLE / IS_PLAYER / IS_PK / IS_PKLITE` (§3.15.3) — and
    /// `IsCreature`, which the TARGET side reads.
    pub weenie: crate::collide::Weenie,
    /// The weenie's PWD `_monarch` (`+0x128`) — the housing barrier's
    /// `IsAllowedIn(id, monarch)` argument (`collision.md` §3.16.3, item HB1).
    pub monarch: u32,
    /// `ACCWeenieObject::CanBypassMoveRestrictions()` — `_bitfield & BF_ADMIN` AND
    /// `& BF_IMMUNE_CELL_RESTRICTIONS` (§3.16.3 step 3), as the caller reads
    /// them off the object's create and its Bool 25 updates.
    pub bypass_move_restrictions: bool,
    pub position: Position,
    /// `PhysicsState` bits; [`state_bits::GRAVITY`] is the one motion reads.
    pub state: u32,
    pub transient: u32,
    /// `m_scale` — the draw/physics scale applied to the animation offset (§3.6).
    pub scale: f32,
    /// The object's `my_run_rate` (§3.4, §3.10) — what an asker falls back to
    /// when the weenie answers "no" to `InqRunRate` (§3.5).
    pub run_rate: f32,
    /// `ACCWeenieObject::InqRunRate`'s answer (§3.5, A·R153): `Some` only for the
    /// local player (`IsThePlayer`) whose qualities answer — `CACQualities::InqRunRate`,
    /// a pure function of the qualities, which the caller keeps equal to it before
    /// any movement can be (re)applied. `None` for every other object. Read only
    /// through [`PhysicsObj::inq_run_rate`].
    pub weenie_run_rate: Option<f32>,
    pub raw: RawMotionState,
    pub interpreted: InterpretedMotionState,
    pub sequence: Sequence,
    /// The object's **global** velocity — ballistic, set at jump takeoff (§3.7) and
    /// integrated by [`crate::collide::ballistic`] on every step run with a landscape.
    pub velocity: Vec3,
    /// `cached_velocity = get_offset(old, new) / quantum` (§3.6).
    pub cached_velocity: Vec3,
    pub stepper: Stepper,
    /// `standing_longjump` (§3.7): while set, forward/sidestep motions are neither
    /// started nor stopped, so the charge posture is kept.
    pub standing_longjump: bool,
    /// **Item MS1** — a missile's create `OMEGA` (`collision.md` §3.14.1): a
    /// global-axes tumble applied every step (`Frame::grotate(omega·dt)`, §3.14.6
    /// point 3). Zero for a non-missile and for an align-path missile (the two
    /// are disjoint on the wire). It is the body's `m_omegaVector`: item RJ1's
    /// `0xF74E` `set_omega` (`messages-inbound.md` §3.7.10) is its second writer.
    pub missile_omega: Vec3,
    /// **Item MS1** — `ALIGNPATH_PS`: the nose follows this tick's displacement
    /// (`set_vector_heading`, full pitch, §3.14.2) before the transition. False
    /// for a tumbling or a plain missile.
    pub missile_align: bool,

    // ---- collision state (`collision.md` §3.1) --------------------------------------
    /// The collision body: the setup's scaled spheres and step heights.
    pub body: Body,
    /// `m_accelerationVector` — gravity, or zero while standing (§3.2).
    pub acceleration: Vec3,
    pub friction: f32,
    pub elasticity: f32,
    /// The surface the body is standing on, with the cell it came from (§3.5).
    pub contact_plane: Option<ContactPlane>,
    pub last_known_contact_plane: Option<ContactPlane>,
    pub sliding_normal: Option<Vec3>,
    /// `jumped_this_frame` — set by a takeoff, cleared each tick (§3.2/§3.11).
    pub jumped_this_frame: bool,
    /// `MovementManager::HitGround` / `LeaveGround` edge counts (§3.7/§3.11). Kept as
    /// counters because they are the only externally visible trace of the landing
    /// machinery, and tests assert on them.
    /// How many validated steps reported `COLLISIONINFO::collided_with_environment`
    /// — a wall, a building, or an indoor cell's own physics BSP (`collision.md`
    /// §3.9/§3.12(a) step 6). Monotonic; nothing here resets it.
    ///
    /// It exists because a live leg has to be able to say *"the body was stopped
    /// by something"* and not merely *"the body did not go far"*. Distance alone
    /// is satisfiable for the wrong reason — a walk that simply ran out of time
    /// looks identical — and B.2's first live run passed its wall check that way.
    pub env_collisions: u32,
    /// How many validated steps were rejected by a DYNAMIC object —
    /// `collision.md` §3.13 row 3, the `add_object` side of the recording
    /// tail. Monotonic like [`PhysicsObj::env_collisions`], and kept separate
    /// from it on purpose: §3.13 says a door does NOT set
    /// `collided_with_environment`, so a leg that read `env_collisions` to
    /// mean "the door stopped me" would count walls and never doors.
    pub obj_collisions: u32,
    /// The last dynamic object that rejected a step, if any ever did.
    pub last_obj_collision: Option<u32>,
    /// **Item MV1** — the `CPartArray` dimensions `GetRadius` / `GetHeight` read
    /// (`movement.md` §3.8.2 (c)): the Setup's bounding-cylinder `radius` / `height` and
    /// the part array's scale. `None` = no part array (both answer 0.0).
    pub part_array: Option<PartArray>,
    /// What the most recent transition said — the verdict of the LAST step,
    /// whichever way it went. A live leg reads it per tick to print *why* the
    /// body did or did not move; the counters above say how often.
    pub last_step: StepVerdict,
    /// The touched-cell array of the last transition (`TransitionResult::cells`,
    /// item DG2) — reporting only, beside [`Self::last_step`].
    pub last_cells: Vec<u32>,
    /// **Sabotage knob, production never sets it** (item C1b): run the
    /// pre-C1b "reduced" `edge_slide` so a gate can show it failing by name.
    pub sabotage_reduced_edge_slide: bool,
    /// **Sabotage knob, production never sets it** (item C1c): the pre-C1c
    /// one-level touched-cell walk.
    pub sabotage_one_level_walk: bool,
    /// **Sabotage knob, production never sets it** (item MV1): keep the
    /// pre-MV1 seeding of the transition's CONTACT/ON_WALKABLE bits from the
    /// object even when the velocity LEAVES the contact plane.
    pub sabotage_keep_contact_when_leaving: bool,
    /// **Sabotage knob, production never sets it** (item JP1): skip
    /// `jump_is_allowed`, accepting a jump in the air as the pre-JP1 client did.
    pub sabotage_accept_airborne_jump: bool,
    /// How many transitions this body has run. A caller printing per tick
    /// reads it to know a tick actually happened between two reads.
    pub steps_run: u64,
    pub hit_ground_count: u32,
    /// **Item RC3 — `CPhysicsObj::last_move_was_autonomous`** (`movement.md` §3.4,
    /// §3.10): half of `apply_current_movement`'s raw-arm test (item DP1: the other
    /// half is [`PhysicsObj::weenie_is_the_player`]). For an object other than the
    /// player it is the inbound movement's `autonomous` byte (§3.10: "for other
    /// objects `last_move_was_autonomous` is recorded"); the player's own input keeps
    /// it set (`TakeControlFromServer`, §3.9).
    pub last_move_was_autonomous: bool,
    /// **Item DP1 — `CMotionInterp::weenie_obj` as `apply_current_movement` asks it**
    /// (`movement.md` §3.4, A·R394): `None` = no weenie attached (`weenie_obj` +0x04
    /// null); `Some(is)` = the weenie's `IsThePlayer` answer (vtable +0x14 — its own
    /// id against the player's). Every create attaches its weenie before the create's
    /// movement is applied (`ACCObjectMaint::CreateObject`), so the caller sets
    /// `Some(false)` on a created object as it builds the body and `Some(true)` on the
    /// local player; a body built by [`PhysicsObj::standing`] has none.
    pub weenie_is_the_player: Option<bool>,
    pub leave_ground_count: u32,
    /// Item C1: the object's motion table path — `CPartArray` →
    /// `MotionTableManager` and the `CMotionInterp` FIFO beside it
    /// (`animation.md` §3.15–§3.16). `None` for an object with no table
    /// attached (every replayed capture, every test); with one, every
    /// `apply_interpreted_movement` issues its four commands here and every
    /// step clocks the sequence in §3.13's NULL-offset mode — the body is still
    /// moved by [`PhysicsObj::sequence`]'s rates, the pose is read off this.
    pub motion_interp: Option<MotionInterp>,
    /// **Item DG3** — this object's OWN table's ground rates
    /// ([`crate::rates::RateTable`]), read by [`Self::refresh_sequence`] in
    /// place of the human table's §3.7 numbers. `None` is the player (and
    /// every human-table body): the spec's transcribed table.
    pub rate_table: Option<std::sync::Arc<crate::rates::RateTable>>,
    /// **Item PU1** — the PLAYER's own table's rates (his `MTABLE`, built by
    /// DG3's builder), read by [`Self::refresh_sequence`] ONLY where the
    /// transcribed human table (§3.7, locomotion) has no entry: a cyclic
    /// substate like `Pickup 0x40000018` (`movement.md` §3.2.1) is selected
    /// through `cycles[(style, cmd)]` then `cycles[(default_style, cmd)]`
    /// (`animation.md` §3.6). `None` for a creature (her `rate_table` is
    /// already her own) and for a body with no table attached.
    pub substate_table: Option<std::sync::Arc<crate::rates::RateTable>>,
    /// **Item DG3e's sabotage knob** (`parity root-motion` only): apply the
    /// per-command AVERAGE velocity (`pos_frame_rate`) EVERY step even with an
    /// animation queue attached — the pre-DG3e behaviour, which slides the body
    /// through a rootless stance link at the queued command's speed (DG3d's
    /// slide). Production leaves it false.
    pub sabotage_command_velocity: bool,
    /// **Item TP3, the sabotage arm** — the client's own pre-TP3 path, behind
    /// a name: skip [`Self::adopt_sequence_from_queue`] and leave
    /// `sequence.velocity` as `rates::state_rate`'s parallel constant. For
    /// `SideStepRight` that constant is `r.sidestep · speed`, answered
    /// whatever arm the queue took, so a sidestep-in-place is carried BOTH by
    /// the cycle animation's `pos_frames` and by a velocity of the same size
    /// — the doubling captured at `2b8835d` (measured 2.8947 m/s
    /// against `animation.md` §3.7's 1.4976). Not a hypothetical: it is the
    /// build the strafe was recorded in (item TP3).
    pub sabotage_summed_sidestep: bool,
    /// **Item CO3's sabotage knob** (`parity slide-normal` only): the sphere /
    /// cylsphere family's collision normal at the penetrating CHECK candidate —
    /// the pre-CO3 reading, the tree that catches. Production leaves it false.
    pub sabotage_normal_at_candidate: bool,
    /// **Item CO4's sabotage knob** (`parity portal-pass` only): an
    /// `ETHEREAL_PS`-alone target runs the full climb / slide family — the
    /// pre-CO4 arm that deflected the body round a portal. Production leaves
    /// it false.
    pub sabotage_ethereal_slides: bool,
    /// **Item CO6's sabotage knob** (`parity step-down-seat` only): CO1's
    /// cap-footprint step-down seat instead of §3.9.2's `step_sphere_down`
    /// bodies — the body parked at the dais's rim. Production leaves it false.
    pub sabotage_cap_footprint: bool,
    /// **Item CO5f's sabotage knob** (`parity wedge-opens` [g] only): the
    /// pre-CO5f transition — the object's sliding normal NOT seeded into the
    /// next quantum (`TransitionInput::uncarried_normal`), every quantum a raw
    /// offset, a pressed body a fixed point. Production leaves it false.
    pub sabotage_uncarried_normal: bool,
    /// **Item CO5h's sabotage knob** (`parity wedge-opens` [j] only): the
    /// pre-CO5h step — a quantum whose composed origin EQUALS the body's
    /// current one still runs the transition (a ground pass at the spot),
    /// where `movement.md` §3.11.2(g) has `UpdateObjectInternal` take
    /// `set_frame` only. Production leaves it false.
    pub sabotage_transition_on_equal_origin: bool,
    /// **Item CO5** — `InterpolationManager` (`movement.md` §3.11, §3.15.9(c)):
    /// a remote creature's queue of received positions, walked through the
    /// transition one capped offset per quantum. `None` for the local player
    /// and for any object the wire does not position.
    pub interp: Option<crate::interp::Interpolation>,
    /// **Item CO5** — `ConstraintManager`, the leash reset by each received
    /// position.
    pub constraint: crate::interp::Constraint,
    /// The last quantum's interpolation offset as it went into the transition
    /// (global, after the leash), for the gates.
    pub last_interp_offset: Vec3,
    /// The last blip's placement (item CO5), and how many have run.
    pub last_placement: Option<Placement>,
    pub placements: u32,
    /// **Item CO5c** — `StickyManager` (`movement.md` §3.11.2): `Some` while
    /// `sticky_object_id != 0`.
    pub sticky: Option<crate::sticky::Sticky>,
    /// The sticky target's live position and velocity this quantum, when the
    /// owner can resolve the object (`GetObjectA`); `None` steers on the cache.
    pub sticky_live: Option<(Position, Vec3)>,
    /// The sticky offset the last quantum applied (before the leash), for the
    /// gates.
    pub last_sticky_offset: Vec3,
    /// **Item CO5h** — the playing animation's root motion this quantum, in
    /// the world (`update_position_internal`'s `pos_frames` compose, §3.15.8),
    /// beside the two managed offsets: the WHOLE step is `root + interp +
    /// sticky` in one frame (`movement.md` §3.11.2(g)).
    pub last_root_offset: Vec3,
    /// The unsticks of the last step, for the instrument.
    pub unsticks: Vec<crate::sticky::Unstick>,
    /// Item HB1 — every housing-barrier refusal since the caller last took them
    /// (`collision.md` §3.16.3 step 6): one per refused `check_entry_restrictions`
    /// call, moved here from each adopted transition. The caller plays §3.16.7's
    /// script per entry through [`PhysicsObj::take_restriction_refusals`].
    pub restriction_refusals: Vec<crate::collide::transition::RestrictionRefusal>,
    /// **Item TOUCH1 — `CPhysicsObj::collision_table` @`0x15C`** (`collision.md` §3.7.1):
    /// the collision-report table keyed by the other object's id, created lazily by
    /// [`PhysicsObj::track_object_collision`] (retail: a `LongNIValHash` with 4 buckets;
    /// the container's walk order decides nothing). `None` until the first touch.
    pub collision_table: Option<BTreeMap<u32, CollisionRecord>>,
    /// **Item TOUCH1** — the reports the two sweeps handed to the weenie slots since the
    /// owner last took them ([`PhysicsObj::take_collision_reports`]). The slots do nothing
    /// in the client (§3.7.1); this is the owner's instrument.
    pub collision_reports: Vec<CollisionReport>,
    /// **Item TOUCH3 — `colliding_with_environment` (`CPhysicsObj+0x160`), the latch**
    /// (`collision.md` §3.14.4 "The latch", A·R513): the ctor writes 0; the ONLY other
    /// writers are [`PhysicsObj::report_environment_collision`] (set 1 on every un-latched
    /// call, before the missile clear) and [`PhysicsObj::handle_all_collisions`]' post-loop
    /// arm (the ONE reset: latched ⇒ `latch := ci.collided_with_environment ≠ 0`, nothing
    /// reported); the readers are those two bodies. Nothing else touches it — not
    /// `set_frame`, not `set_state` / `set_hidden`, not a teleport, not the wire.
    pub colliding_with_environment: bool,
    /// **Item TOUCH2** — the `play_default_script` calls the folded `ACCWeenieObject::
    /// DoCollision` body (slots `+0x4C` Env and `+0x54` Atk, §3.14.4) made since the owner
    /// last took them ([`PhysicsObj::take_default_script_plays`]); the owner plays the
    /// object's stored `default_script` out of its own `PETABLE` once per call.
    pub default_script_plays: u32,
    /// **Item TOUCH3 — the mirror's missile arm** (`collision.md` §3.15.5, A·R513): the
    /// OTHER objects whose weenie `+0x54` the mirror of
    /// [`PhysicsObj::report_object_collision`] called while their live word carried
    /// `MISSILE_PS` — and, the folded body's one test, `SCRIPTED_COLLISION_PS` — since the
    /// owner last took them ([`PhysicsObj::take_mirror_default_script_plays`]); each owes
    /// ITS stored `default_script` out of ITS own `PETABLE`, one play per entry. Reachable
    /// only through [`PhysicsObj::report_collision_start`] (an un-hide's re-read of a
    /// recorded gid's live word): no `collide_object[]` entry is a missile (§3.14.3).
    pub mirror_default_script_plays: Vec<u32>,
    /// **Item QM1** — `player_vector` (+0x14) / `player_distance` (+0x20):
    /// the vector from the local player TO this object and its length, written
    /// by [`PhysicsObj::update_object_gates`] every sweep before the 96 m gate
    /// reads them (`quantum.md` §3.1 step 2, §7.2 A9). `NAN` until the first
    /// sweep.
    pub player_vector: Vec3,
    pub player_distance: f32,
    /// **Item QM1** — the quantum's offset frame as the transition received it
    /// (its origin in the world, after the leash) and the writer that produced
    /// it (`quantum.md` §3.3: one frame, three writers, last wins).
    pub last_offset: Vec3,
    pub last_offset_writer: OffsetWriter,
    /// **Item QM1's sabotage knob** (`parity quantum-machine` only): the
    /// pre-QM1 composition — the interpolation step and the sticky steer ADDED
    /// onto the root motion (CO5h's `total = sticky + root + interp`), so a
    /// sticky retreat plus a run cycle double-counts. Production leaves it
    /// false.
    pub sabotage_summed_offset: bool,
    /// **Item QM1** — `movement_manager != NULL`: the object has been given a
    /// `MovementManager` (a `Sim` owns one; a motion command or a motion table
    /// makes one). `UpdatePhysicsInternal`'s rest arm deactivates a body at
    /// rest on a walkable only when it has NONE (`[uphi.rest_deact]` — a
    /// dropped item, never a creature or the player).
    pub movement_manager: bool,
    /// **Item QM1** — the step recorder for `parity quantum-machine` [a]: the
    /// `physics/quantum.md` §3 step numbers in the order this object ran them,
    /// appended while `Some`. `None` in production (nothing is recorded).
    pub trace: Option<Vec<u8>>,
}

/// **Item QM1 (`physics/quantum.md` §3.3, §7.1 W1)** — which of the offset
/// frame's three writers WON the quantum: the frame the transition was asked
/// to walk is this writer's alone. `Root` is the playing animation's root
/// motion (steps 8–9), `Interp` the interpolation step that REPLACED it
/// (step 10), `Sticky` the steer that REPLACED the origin and set the heading
/// (step 11). Never a sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum OffsetWriter {
    #[default]
    Root,
    Interp,
    Sticky,
}

impl OffsetWriter {
    pub fn name(self) -> &'static str {
        match self {
            OffsetWriter::Root => "root",
            OffsetWriter::Interp => "interp",
            OffsetWriter::Sticky => "sticky",
        }
    }
}

/// The verdict of one transition, as [`PhysicsObj::set_position_internal`]
/// recorded it (`collision.md` §3.7 adopts the position; this keeps the
/// reasons beside it).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StepVerdict {
    /// At least one step of the sweep was rejected.
    pub blocked: bool,
    /// `COLLISIONINFO::collided_with_environment` — a wall, a building, an
    /// indoor cell's own BSP (§3.9 / §3.12).
    pub collided_env: bool,
    /// The dynamic object that rejected a step (§3.13 row 3), if one did.
    pub blocked_by_object: Option<u32>,
    /// **Item QM2** — where that object stood when the walk tested it
    /// (`TransitionResult::blocked_at`), for the instrument's `tested`/`live` Δ.
    pub blocked_at: Option<Vec3>,
    /// The STATIC `(DID, index)` that rejected a step (§3.9), if one did (item CO1).
    pub blocked_by_static: Option<(u32, u32)>,
    /// `SPHEREPATH::hits_interior_cell` — the body was captured by an interior
    /// cell this step (§3.12(c)/(e)).
    pub hits_interior_cell: bool,
    /// Which body refused, when one did — the reason `blocked` alone cannot
    /// give (item C1). Reporting only.
    pub refusal: Option<crate::collide::transition::Refusal>,
    /// The last `edge_slide` of the step, when one ran (item C1b).
    pub slide: Option<crate::collide::transition::SlideReport>,
    /// The last `slide_sphere` against a sphere / cylsphere target (item CO3).
    pub sphere_slide: Option<crate::collide::transition::SphereSlide>,
    /// The ETHEREAL objects the step passed through, reported (item CO4) —
    /// up to four ids, zero-padded (the verdict is `Copy`).
    pub touched: [u32; 4],
    /// The last `step_sphere_down` seat of the step (item CO6).
    pub seat: Option<crate::collide::transition::SeatReport>,
    /// §3.9.3's clauses, counted (item CO6).
    pub check_walkable_runs: u32,
    pub climb_probes: u32,
    pub climb_lowered: u32,
    /// Item CO5f: the last step's `transitional_insert` attempt count (1..=3)
    /// and each attempt's starting origin (§3.9.1 item 9).
    pub insert_attempts: u32,
    pub attempt_origins: [Option<Vec3>; 3],
    /// Item CO5f: the last step's cell walks (`insert_into_cell`'s inner loop);
    /// item CO5g: the ground-seek probe's walks beside them.
    pub cell_walks: u32,
    pub probe_walks: u32,
}

/// What one `set_position_simple` did (item CO5, reporting — `collision.md` §3.15.9(c) 6–7).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub requested: Position,
    pub placed: Position,
    /// The requested spot's environment-only probe was clear.
    pub initial_env_ok: bool,
    /// Objects-on probes run: the spot, then the ring probes (271 for a
    /// fully jammed drudge); the environment-only precondition is not
    /// counted (`initial_env_ok`).
    pub probes: u32,
    /// The spiral ring (1-based) and heading index that won; 0 / 0 for the
    /// requested spot itself, and when none was free.
    pub ring: u32,
    pub heading: u32,
    /// A free spot was found (`false`: the environment precondition failed,
    /// or nothing within the spiral was free — the body stays put).
    pub free: bool,
    /// Item RC1: how far the environment probe's push-out moved the spot (m).
    pub pushed: f32,
    /// Item RC1: how far the ground snap moved the placed spot (m).
    pub snapped: f32,
    /// Item RC1: the placement left a contact plane (`CONTACT`).
    pub contact: bool,
    /// Item OB1: the spot's own objects-on probe (ring 0) was refused by the
    /// environment — why a placement spiralled.
    pub spot_blocked: bool,
    /// Item OB1: the object id that refused the spot's own probe, if one did.
    pub spot_blocker: Option<u32>,
}

/// `CPartArray`'s share of `GetRadius` / `GetHeight` (`movement.md` §3.8.2 (c)):
/// `Setup.radius` (`CSetup +0x64`), `Setup.height` (`+0x60`) and the part array's `scale.z`
/// (`+0x68`, written with `m_scale` by `SetScaleInternal`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartArray {
    pub setup_radius: f32,
    pub setup_height: f32,
    pub scale: f32,
}

impl PhysicsObj {
    /// `CPhysicsObj::GetRadius` → `CPartArray::GetRadius`: `Setup.radius × scale`, 0.0 with
    /// no part array (§3.8.2 (c)).
    pub fn get_radius(&self) -> f32 {
        self.part_array.map_or(0.0, |p| p.setup_radius * p.scale)
    }

    /// `CPhysicsObj::GetHeight` → `CPartArray::GetHeight`: `Setup.height × scale`, 0.0 with
    /// no part array.
    pub fn get_height(&self) -> f32 {
        self.part_array.map_or(0.0, |p| p.setup_height * p.scale)
    }

    /// **Item CO5 — `CPhysicsObj::SetPositionSimple(pos, 1)`, flags 0x1012**
    /// (`collision.md` §3.15.9(c) 5–7 as A·R211 states them, (f) 7): the blip
    /// is a PLACEMENT that may slide. `find_placement_position` first probes
    /// the requested spot as `INITIAL_PLACEMENT_INSERT` — §3.15.1 skips the
    /// whole object walk for it, environment only — as a PRECONDITION: not
    /// `OK_TS` ⇒ nothing is placed. Then `find_placement_pos` (objects ON):
    /// **ring 0 is the spot** — a full insert at the requested position, OK ⇒
    /// placed there, zero displacement; only an occupied spot spirals, under
    /// `placement_allows_sliding` (the 0x10 bit — always set for the blip):
    /// `r := local_sphere[0].radius` clamped up to 0.48 when 0.125 ≤ r < 0.48
    /// (below 0.125 the span halves to 2.0 m), `rings = ceil(span /
    /// (TRANSITIONAL_PERCENT_OF_RADIUS · r))`, `step = span / rings`, ring
    /// k+1 at radius (k+1)·step carrying `2·ceil(acc)` headings with `acc +=
    /// (step/r)·π` — for a drudge 9 rings of 0.4444 m to 4.0 m, 6/12/…/54
    /// headings, 270 ring probes, 271 with the spot. The first free spot wins
    /// (velocity cleared, the contact planes adopted); nothing free ⇒ the
    /// body stays put. Without a landscape the position is adopted as it is;
    /// a candidate in a cell the surface does not hold has no geometry to
    /// test (the transition declines) and is free by absence, as `step_in`
    /// adopts such a step.
    pub fn set_position_simple(
        &mut self,
        pos: Position,
        land: Option<&dyn Landscape>,
    ) -> Placement {
        use crate::collide::transition::{transition, Insert};
        self.placements += 1;
        let mut report = Placement {
            requested: pos,
            placed: pos,
            initial_env_ok: true,
            probes: 0,
            ring: 0,
            heading: 0,
            free: true,
            pushed: 0.0,
            snapped: 0.0,
            contact: false,
            spot_blocked: false,
            spot_blocker: None,
        };
        let Some(land) = land else {
            self.position = pos;
            self.velocity = Vec3::ZERO;
            self.last_placement = Some(report);
            return report;
        };
        // A candidate in a cell the surface does not hold has no geometry
        // to test (retail tracks the id with a NULL cell — §3.8): free by
        // absence, the probe declined.
        // [DERIVED — `collision.md` §3.15.9 (c) 7 (item CL3): `held` asks about the cell the
        // candidate's ORIGIN falls in; retail's probe starts in the REQUESTED cell and claims after.]
        let held = |p: &Position| {
            let id = p.outside_cell_id().unwrap_or(p.objcell.raw());
            land.cell(id).is_some() || land.env_cell(p.objcell.raw()).is_some()
        };
        let probe = |obj: &PhysicsObj, cand: &Position, insert: Insert| {
            if !held(cand) {
                return None;
            }
            let mut input = obj.placement_input();
            input.insert = insert;
            transition(&input, cand, cand, land)
        };
        // (c) 6 / `remote-objects.md` §3.3 steps 1–2 (item RC1): the requested spot,
        // environment only — a PRECONDITION that pushes a sphere out of a wall
        // (`placement_insert`, §3.4) rather than refusing it: OK or ADJUSTED adopts the
        // probe's spot; anything else fails the whole placement.
        let initial = probe(self, &pos, Insert::InitialPlacement);
        report.initial_env_ok = initial.as_ref().map_or(true, |r| !r.blocked);
        if !report.initial_env_ok {
            report.free = false;
            report.placed = self.position;
            if let Some(r) = &initial {
                self.placement_refused(r, land);
            }
            self.last_placement = Some(report);
            return report;
        }
        let spot = initial.as_ref().map_or(pos, |r| r.position);
        report.pushed = (spot.frame.origin - pos.frame.origin
            + ac_types::position::get_block_offset(pos.objcell.raw(), spot.objcell.raw()))
        .length();
        // (c) 7 / §3.3 step 3: ring 0 is the spot — objects on — then the spiral.
        type Landed = (
            Position,
            Option<crate::collide::transition::ContactPlane>,
            Option<crate::collide::transition::ContactPlane>,
            AdoptTail,
        );
        let mut landed: Option<Landed> = None;
        // The last refused probe's collision info — what a refusal's
        // `handle_all_collisions(ci, 0, 0)` reads (item TP6).
        let mut refused = None;
        report.probes += 1;
        match probe(self, &spot, Insert::Placement) {
            Some(res) if !res.blocked && res.blocked_by_object.is_none() => {
                landed = Some((
                    res.position,
                    res.contact_plane,
                    res.last_known,
                    AdoptTail::of(&res),
                ));
            }
            None => landed = Some((spot, None, None, AdoptTail::default())),
            Some(res) => {
                report.spot_blocked = res.blocked;
                report.spot_blocker = res.blocked_by_object;
                refused = Some(res);
            }
        }
        if landed.is_none() {
            let r0 = self.body.spheres.first().map_or(0.48, |s| s.radius);
            'rings: for (k, radius, headings) in placement_spiral(r0) {
                for j in 0..headings {
                    // **Item CL3 — `collision.md` §3.15.9 (c) 7 (A·R414)**: `v = cur ×
                    // get_vector_heading(H)`, `H` an identity frame given `set_heading(i × 360 /
                    // n)` — horizontal, compass heading (0 north, clockwise, `frame.md` §3.5);
                    // `adjust_offset` sees no contact plane and no live sliding normal there, so
                    // it is the identity and `v` goes straight onto the check position. The
                    // candidate is NOT re-celled before its probe: the probe walks the REQUESTED
                    // cell first and only its `OK` lets `check_other_cells` claim the cell (or
                    // `adjust_to_outside`); a COLLIDED there claims nothing. (A probe answering
                    // `INVALID_TS` — no traced path — is handled below as any non-free result.)
                    let mut h = ac_types::frame::Frame::IDENTITY;
                    h.set_heading(j as f32 * (360.0 / headings as f32));
                    let mut cand = spot;
                    cand.frame.origin += h.forward() * radius;
                    report.probes += 1;
                    match probe(self, &cand, Insert::Placement) {
                        Some(res) => {
                            if !res.blocked && res.blocked_by_object.is_none() {
                                report.ring = k;
                                report.heading = j;
                                landed = Some((
                                    res.position,
                                    res.contact_plane,
                                    res.last_known,
                                    AdoptTail::of(&res),
                                ));
                                break 'rings;
                            }
                            refused = Some(res);
                        }
                        None => {
                            // [DERIVED — §3.15.9 (c) 7 (item CL3): a candidate the surface does not hold is
                            // free with no probe; the § states only that a NULL `check_cell` answers COLLIDED.]
                            // No geometry to test (an unloaded cell): free by absence. No probe
                            // ran to claim a cell, so an outdoor id takes the claim's no-claimant
                            // arm, `adjust_to_outside` (item CL3).
                            if ac_types::position::is_outdoor_cell(cand.objcell.raw())
                                && !cand.adjust_to_outside()
                            {
                                continue;
                            }
                            report.ring = k;
                            report.heading = j;
                            landed = Some((cand, None, None, AdoptTail::default()));
                            break 'rings;
                        }
                    }
                }
            }
        }
        let Some((mut at, mut cp, mut lk, mut tail)) = landed else {
            report.free = false;
            report.placed = self.position;
            if let Some(r) = &refused {
                self.placement_refused(r, land);
            }
            self.last_placement = Some(report);
            return report;
        };
        // §3.3 step 4: the ground snap — only with `object_info.step_down` (not a
        // `MISSILE_PS` object): one `step_down(h, z_for_landing)` under a TRANSITION
        // insert; a failed step leaves the spot and clears the plane.
        if self.state & state_bits::MISSILE == 0 && held(&at) {
            let mut input = self.placement_input();
            input.insert = Insert::Transitional;
            let r = crate::collide::transition::placement_snap(
                &input,
                &at,
                land,
                self.placement_snap_height(),
            );
            report.snapped = (r.position.frame.origin - at.frame.origin).length();
            at = r.position;
            cp = r.contact_plane;
            lk = r.last_known;
            tail = AdoptTail::of(&r);
        }
        report.placed = at;
        report.contact = cp.is_some();
        self.adopt_placement(at, cp, lk, tail, land);
        self.last_placement = Some(report);
        report
    }

    /// `find_placement_position`'s snap height (`remote-objects.md` §3.3 step 4): the
    /// Setup's `step_down_height`, replaced by `r/2` for a single-sphere body whose
    /// `2r < h`, else halved when `h > 2r` (a two-sphere drudge: 1.400 → 0.700 m).
    pub fn placement_snap_height(&self) -> f32 {
        let r = self.body.spheres.first().map_or(0.0, |s| s.radius);
        let mut h = self.body.step_down_height;
        if self.body.spheres.len() == 1 && 2.0 * r < h {
            h = r / 2.0;
        } else if h > 2.0 * r {
            h /= 2.0;
        }
        h
    }

    /// `CPhysicsObj::SetPositionInternal(CTransition*)`'s adoption (`remote-objects.md`
    /// §3.5): the position, the contact plane → `CONTACT` iff valid, the water bit,
    /// `calc_acceleration`, then — with contact — `set_on_walkable` by the plane,
    /// whose 0 → 1 edge is `HitGround`: for a `GRAVITY` creature the links dropped and
    /// its current movement re-applied (the create's Falling substitute becomes its
    /// own command). Then (`collision.md` §3.7's adopt body, item FX4): the sliding normal
    /// and `SLIDING` (bit 4) from the transition, and `handle_all_collisions` — which also
    /// re-writes the STATIONARY bits from the transition's counter.
    fn adopt_placement(
        &mut self,
        at: Position,
        cp: Option<crate::collide::transition::ContactPlane>,
        lk: Option<crate::collide::transition::ContactPlane>,
        tail: AdoptTail,
        land: &dyn Landscape,
    ) {
        let was_on_walkable = self.on_walkable();
        let was_contact = self.contact();
        self.position = at;
        self.velocity = Vec3::ZERO;
        self.contact_plane = cp;
        self.last_known_contact_plane = lk;
        if cp.is_some() {
            self.transient |= transient::CONTACT;
        } else {
            self.transient &= !transient::CONTACT;
        }
        if cp.is_some_and(|c| c.is_water) {
            self.transient |= transient::WATER_CONTACT;
        } else {
            self.transient &= !transient::WATER_CONTACT;
        }
        self.calc_acceleration();
        let _ = self.set_on_walkable(cp.is_some_and(|c| c.plane.is_walkable()));
        self.sliding_normal = tail.sliding_normal;
        if tail.sliding_normal.is_some() {
            self.transient |= transient::SLIDING;
        } else {
            self.transient &= !transient::SLIDING;
        }
        self.handle_all_collisions(
            Collisions {
                collisions: &tail.collisions,
                prev_contact: was_contact,
                frames_stationary_fall: tail.frames_stationary_fall,
                kill_velocity: tail.kill_velocity,
                collision_normal: tail.collision_normal,
                was_on_walkable,
                collided_env: tail.collided_env,
            },
            &mut |id| land.object_state(id),
        );
    }

    /// A gravity-bound object standing on walkable ground at `position`.
    pub fn standing(position: Position, start_time: f64) -> PhysicsObj {
        PhysicsObj {
            id: 0,
            weenie: crate::collide::Weenie::default(),
            monarch: 0,
            bypass_move_restrictions: false,
            position,
            state: state_bits::DEFAULT,
            transient: transient::ACTIVE | transient::CONTACT | transient::ON_WALKABLE,
            scale: 1.0,
            run_rate: 1.0,
            weenie_run_rate: None,
            raw: RawMotionState::default(),
            interpreted: InterpretedMotionState::default(),
            sequence: Sequence::default(),
            velocity: Vec3::ZERO,
            cached_velocity: Vec3::ZERO,
            stepper: Stepper::new(start_time),
            standing_longjump: false,
            body: Body::player(),
            acceleration: Vec3::ZERO,
            friction: consts::DEFAULT_FRICTION,
            elasticity: consts::DEFAULT_ELASTICITY,
            contact_plane: None,
            last_known_contact_plane: None,
            sliding_normal: None,
            jumped_this_frame: false,
            env_collisions: 0,
            obj_collisions: 0,
            last_obj_collision: None,
            part_array: None,
            last_step: StepVerdict::default(),
            last_cells: Vec::new(),
            sabotage_reduced_edge_slide: false,
            sabotage_one_level_walk: false,
            sabotage_keep_contact_when_leaving: false,
            sabotage_accept_airborne_jump: false,
            steps_run: 0,
            hit_ground_count: 0,
            last_move_was_autonomous: true,
            weenie_is_the_player: None,
            leave_ground_count: 0,
            motion_interp: None,
            rate_table: None,
            substate_table: None,
            sabotage_command_velocity: false,
            sabotage_summed_sidestep: false,
            sabotage_normal_at_candidate: false,
            sabotage_ethereal_slides: false,
            sabotage_cap_footprint: false,
            sabotage_uncarried_normal: false,
            sabotage_transition_on_equal_origin: false,
            interp: None,
            constraint: crate::interp::Constraint::default(),
            last_interp_offset: Vec3::ZERO,
            last_placement: None,
            placements: 0,
            sticky: None,
            sticky_live: None,
            last_sticky_offset: Vec3::ZERO,
            last_root_offset: Vec3::ZERO,
            unsticks: Vec::new(),
            restriction_refusals: Vec::new(),
            collision_table: None,
            collision_reports: Vec::new(),
            colliding_with_environment: false,
            default_script_plays: 0,
            mirror_default_script_plays: Vec::new(),
            missile_omega: Vec3::ZERO,
            missile_align: false,
            // Item RB2 — `quantum.md` §3.1 (A·R380 #351): the ctor stores `player_vector :=
            // (0, 0, 1)` and `player_distance := FLT_MAX`; nothing else writes them before the
            // object's first `update_object`.
            player_vector: Vec3::Z,
            player_distance: f32::MAX,
            last_offset: Vec3::ZERO,
            last_offset_writer: OffsetWriter::Root,
            sabotage_summed_offset: false,
            movement_manager: false,
            trace: None,
        }
    }

    /// Record a `quantum.md` §3 step number (item QM1's trace).
    #[inline]
    pub fn tr(&mut self, step: u8) {
        if let Some(t) = self.trace.as_mut() {
            t.push(step);
        }
    }

    /// **Item QM1 — `update_object`'s gates, the player vector and
    /// `set_active`** (`physics/quantum.md` §3.1 steps 1–3, `frame.md` §3.4
    /// as A·R215 states it), run by the owner once per sweep BEFORE the
    /// ladder: `FROZEN_PS` clears `ACTIVE` and returns (the parent / no-cell
    /// gates are the owner's, which never hands such an object in); with a
    /// player object, `player_vector := get_offset(player, this)` and its
    /// length; `player_distance ≤ MAX_PHYSICS_DISTANCE` (96 m) →
    /// `set_active(1)` (which RESYNCS `update_time := cur_time` when the bit
    /// was clear — a body re-entering 96 m does not fast-forward the time it
    /// spent outside, §7.2 A7); farther, with the object maintainer active →
    /// one `AND` clears `ACTIVE`, and the ladder still runs (it commits the
    /// clock; the body under the `ACTIVE` guard is skipped). The local player
    /// is an ordinary entry: his own vector is `(0,0,0)`.
    pub fn update_object_gates(
        &mut self,
        player: Option<&Position>,
        cur_time: f64,
        obj_maint_active: bool,
    ) {
        self.tr(1);
        if self.state & state_bits::FROZEN != 0 {
            self.transient &= !transient::ACTIVE;
            return;
        }
        let Some(p) = player else {
            return;
        };
        self.tr(2);
        self.player_vector = p.get_offset(&self.position);
        self.player_distance = self.player_vector.length();
        if self.player_distance <= crate::time::MAX_PHYSICS_DISTANCE || !obj_maint_active {
            self.set_active(cur_time);
        } else {
            self.transient &= !transient::ACTIVE;
        }
    }

    /// `CPhysicsObj::set_active(1)` (`quantum.md` §3.1 step 3): refused for
    /// `STATIC_PS`; when `ACTIVE` was clear, `update_time := cur_time` first
    /// (the resync); then the bit.
    pub fn set_active(&mut self, cur_time: f64) {
        self.tr(3);
        if self.state & state_bits::STATIC != 0 {
            return;
        }
        if !self.is_active() {
            self.stepper.update_time = cur_time;
            self.stepper.phys_now = cur_time;
        }
        self.transient |= transient::ACTIVE;
    }

    /// **Item OBJM3 (U149) — `CPhysicsObj::prepare_to_enter_world`'s clock and bit**
    /// (`world/objects.md` §3.8.1, A·R381 [P]): `update_time := Timer::cur_time`, and the
    /// simulate bit `0x80` set unless the object is static (`state & 1`). Reached from
    /// `reenter_visibility` (the lost-cell drain) and `SetPositionInternal` with no cell (a
    /// lost object re-positioned); the lost-cell and destruction-queue halves are
    /// `acre::objmaint`'s. Unconditional, unlike [`Self::set_active`]'s resync.
    pub fn prepare_to_enter_world(&mut self, cur_time: f64) {
        self.stepper.update_time = cur_time;
        self.stepper.phys_now = cur_time;
        if self.state & state_bits::STATIC == 0 {
            self.transient |= transient::ACTIVE;
        }
    }

    /// `CPhysicsObj::calc_acceleration` (§3.2): gravity acts exactly when the object is
    /// gravity-bound and **not** standing.
    pub fn calc_acceleration(&mut self) {
        self.acceleration = ballistic::acceleration(
            self.state & state_bits::GRAVITY != 0,
            self.contact(),
            self.on_walkable(),
            self.state & state_bits::SLEDDING != 0,
        );
    }

    /// `CPhysicsObj::set_velocity` (§3.2): the 50 m/s cap, `jumped_this_frame`, ACTIVE.
    pub fn set_velocity(&mut self, v: Vec3) {
        self.velocity = ballistic::cap_velocity(v);
        self.jumped_this_frame = true;
        self.transient |= transient::ACTIVE;
    }

    /// `CPhysicsObj::set_local_velocity` (§3.2): the same, through the object frame.
    pub fn set_local_velocity(&mut self, v_local: Vec3) {
        let v = self.position.frame.local_to_global_vec(v_local);
        self.set_velocity(v);
    }

    /// The rate the `CMotionInterp` askers take (§3.5, A·R153): the weenie's
    /// `InqRunRate` answer, else the object's `my_run_rate`. Asked at each call,
    /// never cached — what persists is the interpreted state the last movement
    /// (re)application computed with it, so a rate change moves the speed only at
    /// the next `apply_raw` (a motion command or stop, a hold-key change, leaving
    /// or hitting the ground, exhaustion).
    pub fn inq_run_rate(&self) -> f32 {
        self.weenie_run_rate.unwrap_or(self.run_rate)
    }

    /// `CPhysicsObj::get_adjusted_max_speed` (`movement.md` §3.11.3 (d) 3, A·R338 `[A2]`
    /// / `[A5]`): the object's rate — the weenie's answer for the local player, else
    /// `my_run_rate` — REPLACED by `forward_speed / current_speed_factor` whenever the
    /// interpreted forward is `RunForward` (`current_speed_factor` is stored once, by
    /// `Create`, as 1.0), then × `run_anim_speed` 4.0. The interpolation's node step is
    /// capped at twice this: 8 × `forward_speed` m/s while he runs, 8 × `my_run_rate`
    /// (his last run's speed) after he stops.
    pub fn adjusted_max_speed(&self) -> f32 {
        const CURRENT_SPEED_FACTOR: f32 = 1.0;
        let rate = if self.interpreted.forward_command == command::RUN_FORWARD {
            self.interpreted.forward_speed / CURRENT_SPEED_FACTOR
        } else {
            self.inq_run_rate()
        };
        crate::rates::max_speed(rate)
    }

    pub fn on_walkable(&self) -> bool {
        self.transient & transient::ON_WALKABLE != 0
    }
    pub fn contact(&self) -> bool {
        self.transient & transient::CONTACT != 0
    }
    pub fn is_active(&self) -> bool {
        self.transient & transient::ACTIVE != 0
    }

    /// `CPhysicsObj::set_on_walkable` (§3.7/§3.11): the bit, its edge events, and the
    /// acceleration that follows from it.
    ///
    /// `HitGround` **re-applies the current movement** (§3.11) — that is what makes a
    /// body that was forced to `Falling` in mid-air start running again the instant it
    /// lands. The re-application can fail for a state the rate table does not cover,
    /// which is why this returns a result.
    pub fn set_on_walkable(&mut self, v: bool) -> Result<(), PhysicsError> {
        let was = self.on_walkable();
        if v {
            self.transient |= transient::ON_WALKABLE;
        } else {
            self.transient &= !transient::ON_WALKABLE;
        }
        self.calc_acceleration();
        match (was, v) {
            (false, true) => {
                self.hit_ground_count += 1;
                // `HitGround`: `RemoveLinkAnimations`, then
                // `apply_current_movement(0, 0)` (`animation.md` §3.16) — the
                // re-application is what clears the airborne pose on landing.
                // Both calls are gated on `GRAVITY_PS` (item RC3; §3.16: "gated on
                // the object being gravity-bound").
                if self.state & state_bits::GRAVITY != 0 {
                    if let Some(mi) = self.motion_interp.as_mut() {
                        mi.remove_link_animations();
                    }
                    self.apply_current_movement()?;
                }
            }
            (true, false) => {
                self.leave_ground_count += 1;
                // **Item RJ2 — `CMotionInterp::LeaveGround`** (`movement.md` §3.7.2's
                // non-player arm, `quantum.md` step 22, A·R398): no player gate —
                // weenie null or `IsCreature()`, and `GRAVITY_PS`. Then, in order:
                // `get_leave_ground_velocity` → `set_local_velocity` (a REPLACE),
                // `standing_longjump := 0`, `jump_extent := 0`,
                // `RemoveLinkAnimations`, `apply_current_movement(0, 0)`. The rate
                // path is unchanged by the re-apply: airborne, the animation
                // offset's origin is zeroed (§3.6).
                let creature_or_none = self.weenie_is_the_player.is_none() || self.weenie.creature;
                if creature_or_none && self.state & state_bits::GRAVITY != 0 {
                    let v = self.get_leave_ground_velocity();
                    self.set_local_velocity(v);
                    self.standing_longjump = false;
                    if let Some(mi) = self.motion_interp.as_mut() {
                        mi.remove_link_animations();
                    }
                    self.apply_current_movement()?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// **`CMotionInterp::get_leave_ground_velocity`** on the edge (`movement.md`
    /// §3.7.2, item RJ2): `v_local` = `get_state_velocity()` over the interpreted
    /// state, `v_local.z = get_jump_v_z()`; when all three components are below
    /// `F_EPSILON`, the current global velocity rotated into local axes (the
    /// momentum keep). `jump_extent` is written only by `CMotionInterp::jump`,
    /// `LeaveGround` (its clear) and `Create` (§3.7.2), so on this edge it is 0
    /// and `get_jump_v_z`'s first test (`extent < F_EPSILON`) answers 0.0. The
    /// local player's keyed jump ([`PhysicsObj::jump`]) sets its own takeoff after
    /// the edge, with the extent it was handed (§3.7.1–§3.7.2's local arm).
    fn get_leave_ground_velocity(&self) -> Vec3 {
        let mut v = rates::state_velocity(&self.interpreted, self.inq_run_rate());
        v.z = 0.0;
        let eps = crate::collide::F_EPSILON;
        if v.x.abs() < eps && v.y.abs() < eps && v.z.abs() < eps {
            v = self.position.frame.global_to_local_vec(self.velocity);
        }
        v
    }

    /// `movement.md` §3.4's owner test (item DP1, A·R394): the object has no weenie
    /// (`weenie_obj` null) or its weenie `IsThePlayer`. `apply_current_movement`'s
    /// raw arm and `move_to_interpreted_state`'s per-node autonomous filter both ask it.
    pub fn weenie_absent_or_the_player(&self) -> bool {
        self.weenie_is_the_player.unwrap_or(true)
    }

    /// **`CMotionInterp::apply_current_movement`** (`movement.md` §3.4; items RC3,
    /// DP1): `apply_raw_movement` only when the object has no weenie or its weenie
    /// `IsThePlayer`, AND `movement_is_autonomous`; every other object takes
    /// `apply_interpreted_movement`, re-applying the interpreted state AS-IS — a
    /// remote object's landing re-issues the server's command (a corpse's Dead,
    /// whatever autonomous bit its create carried), never the raw state's default
    /// `Ready`.
    pub fn apply_current_movement(&mut self) -> Result<(), PhysicsError> {
        if self.weenie_absent_or_the_player() && self.last_move_was_autonomous {
            return self.apply_raw();
        }
        let interp = self.interpreted.clone();
        self.apply_interpreted_movement(&interp);
        Ok(())
    }

    /// Replace the raw state (a player input edge, or an inbound raw movement) and
    /// re-run `apply_current_movement` (§3.4).
    pub fn set_raw_state(&mut self, raw: RawMotionState) -> Result<(), PhysicsError> {
        self.movement_manager = true;
        self.raw = raw;
        self.apply_raw()
    }

    /// `CMotionInterp::DoMotion(command, speed)` for a client-issued command with the
    /// raw-mirror bit `0x2000` — a key's or chat `Pose`'s (`movement.md` §3.9.2 (f) 4):
    ///
    /// - outside NonCombat (`current_style` ≠ `0x8000003D`): Crouch → `0x3F`, Sitting →
    ///   `0x40`, Sleeping → `0x41`, any command with the chat-emote bit `0x02000000` (every
    ///   held state and action) → `0x42`; Ready is never refused;
    /// - an action while six are already pending → `0x45`;
    /// - `DoInterpretedMotion` (the same body a server-sent action takes, §3.6): an action
    ///   without ground contact → `0x24`; a command the motion table cannot do → `0x43`;
    /// - success: `RawMotionState::ApplyMotion` — a stance / held state becomes
    ///   `forward_command` (speed 1.0, `forward_holdkey` Invalid, the SetHoldKey bit is set)
    ///   in BOTH states; an action is appended to both action lists as `{packed index, stamp,
    ///   autonomous = 1, speed}` so the next `MoveToState` carries it and `MotionDone`
    ///   erases it.
    pub fn do_motion(&mut self, command: u32, speed: f32, stamp: u16) -> Result<(), PhysicsError> {
        use crate::command::{class, command as cmd};
        // Item PB3 — `movement.md` §3.9 (A·R375 #716): `CPhysicsObj::DoMotion` writes
        // `last_move_was_autonomous` (+0xCC) := 1 — every local motion.
        self.last_move_was_autonomous = true;
        let action = command & class::ACTION != 0;
        if self.raw.current_style != cmd::NON_COMBAT {
            let code = match command {
                cmd::CROUCH => Some(0x3F),
                cmd::SITTING => Some(0x40),
                cmd::SLEEPING => Some(0x41),
                c if c & class::CHAT_EMOTE != 0 => Some(0x42),
                _ => None,
            };
            if let Some(code) = code {
                return Err(PhysicsError::MotionRefused { code });
            }
        }
        if action && self.raw.actions.len() >= 6 {
            return Err(PhysicsError::MotionRefused { code: 0x45 });
        }
        let gravity = self.state & state_bits::GRAVITY != 0;
        let (contact, walkable) = (self.contact(), self.on_walkable());
        let forward = self.interpreted.forward_command;
        if let Some(mi) = self.motion_interp.as_mut() {
            mi.do_interpreted_motion(
                command,
                speed,
                contact_allows_move(command, self.weenie.creature, gravity, contact, walkable),
                crate::state::queued_jump_error(command, forward),
            )
            .map_err(|code| PhysicsError::MotionRefused { code })?;
        }
        if action {
            let entry = crate::state::ActionEntry {
                command_index: crate::command::pack_index(command),
                stamp,
                autonomous: true,
                speed,
            };
            self.raw.actions.push(entry);
            self.interpreted.actions.push(entry);
        } else {
            self.raw.forward_command = command;
            self.raw.forward_speed = speed;
            self.raw.forward_holdkey = HoldKey::Invalid;
            self.interpreted.forward_command = command;
            self.interpreted.forward_speed = speed;
        }
        self.adopt_sequence_from_queue();
        Ok(())
    }

    /// `MovementManager::unpack_movement`'s one `CMotionInterp::DoMotion(style, params)`
    /// (`movement.md` §3.10; §3.4 ¶"The `0xF74C` style change, in order", A·R497; item
    /// STYLE1 over CS1): the payload's style, **only when it differs from the INTERPRETED
    /// state's `current_style`** (the `+0x48` getter — not raw's), before the type switch on
    /// every carrier. Inside `DoMotion`, after `DoInterpretedMotion(style)` (played with
    /// contact, not played without — a style is not contact-exempt), the two style arms of
    /// §3.4 ¶"The style arm in the two states" run in order:
    ///
    /// - **interpreted first** (`InterpretedMotionState::ApplyMotion`, bit `0x4000`): no
    ///   compare — `forward_command := Ready 0x41000003`, `current_style := style`;
    /// - **raw second** (`RawMotionState::ApplyMotion`, bit `0x2000`, on a 0 result): only
    ///   when raw's own `current_style` differs — `forward_command := Ready`, then the style;
    /// - neither writes the forward speed, raw's forward hold key, the sidestep or the turn
    ///   slots: `Ready` is left paired with the OLD forward speed.
    ///
    /// No `apply_current_movement` runs here (neither `DoMotion` nor `unpack_movement` calls
    /// it); the default params carry no `+0xCC` write (`CMotionInterp::DoMotion`, not
    /// `CPhysicsObj::DoMotion`). On a type-0 carrier `set_interpreted_state` then copies the
    /// server's state over the reset; on a MoveTo / TurnTo carrier both states hold `Ready`
    /// with the old speeds until the manager's first motion.
    pub fn do_motion_style(&mut self, style: u32) {
        if style == 0 || style == self.interpreted.current_style {
            return;
        }
        let gravity = self.state & state_bits::GRAVITY != 0;
        let (contact, walkable) = (self.contact(), self.on_walkable());
        let forward = self.interpreted.forward_command;
        let result = match self.motion_interp.as_mut() {
            Some(mi) => mi.do_interpreted_motion(
                style,
                1.0,
                contact_allows_move(style, self.weenie.creature, gravity, contact, walkable),
                crate::state::queued_jump_error(style, forward),
            ),
            None => Ok(()),
        };
        if result.is_ok() {
            // Interpreted first: unconditional.
            self.interpreted.forward_command = command::READY;
            self.interpreted.current_style = style;
            // Raw second: only when raw's own style differs.
            if self.raw.current_style != style {
                self.raw.forward_command = command::READY;
                self.raw.current_style = style;
            }
        }
        self.adopt_sequence_from_queue();
    }

    /// `CPhysicsObj::motions_pending` — the motion interpreter's pending-motion queue is
    /// not empty (`movement.md` §3.4: every `DoInterpretedMotion` queues a node,
    /// `MotionDone` pops it). `PlayerInReadyPosition`'s peace / magic / melee-mode arm
    /// (`types/enums.md` §6.3): a server stance motion makes it true (`ui/panels.md`
    /// §6.11.6.10 (a), item AR1).
    pub fn motions_pending(&self) -> bool {
        self.motion_interp
            .as_ref()
            .is_some_and(|mi| !mi.pending_motions().is_empty())
    }

    /// The raw state as the body holds it now — what a key edge edits (§3.9).
    pub fn raw_state(&self) -> &RawMotionState {
        &self.raw
    }

    /// `CMotionInterp::apply_raw_movement` + `apply_interpreted_movement` (§3.4):
    /// translate the raw state, push the result into the sequence, and issue it.
    ///
    /// **Item JUMP2 — `movement.md` §3.4 "The airborne Falling is played, never stored"
    /// (A·R496).** `apply_raw_movement` copies raw → interpreted (the `adjust_motion` /
    /// `apply_run_to_command` table: a held-run `WalkForward` is stored as `RunForward` ×
    /// run rate) BEFORE `apply_interpreted_movement` runs, and that call's one params block
    /// clears bit `0x4000` (`ModifyInterpretedState`): the no-contact `Falling 0x40000015`
    /// it issues plays on the body and `DoInterpretedMotion` never runs `ApplyMotion` for
    /// it. So the stored forward is the raw-derived command while airborne, and HitGround's
    /// interpreted arm (+0xCC = 0) re-issues THAT with contact, never `Falling`. Until
    /// JUMP2 the `Falling` was written into `interpreted` here, and a landing on the
    /// interpreted arm re-played it on the ground — the arms-up pose held until the next
    /// key edge. The contact gate is the play's: [`MotionInterp::apply_interpreted`]
    /// substitutes `Falling` for a forward `contact_allows_move` refuses (the no-contact
    /// shape: style, `Falling`, turn-or-stop).
    pub fn apply_raw(&mut self) -> Result<(), PhysicsError> {
        let interp = apply_raw_movement(&self.raw, self.inq_run_rate());
        self.interpreted = interp.clone();
        self.refresh_sequence()?;
        self.apply_interpreted_movement(&interp);
        Ok(())
    }

    /// Adopt a server-sent interpreted state (`move_to_interpreted_state`, §3.10):
    /// *"adopt style + movement, re-apply (§3.4)"*.
    pub fn set_interpreted_state(
        &mut self,
        interp: InterpretedMotionState,
    ) -> Result<(), PhysicsError> {
        self.movement_manager = true;
        self.interpreted = interp.clone();
        self.refresh_sequence()?;
        self.apply_interpreted_movement(&interp);
        // `move_to_interpreted_state` (§3.10 row 0), after the re-apply: *"walk
        // the action list … issuing each as `DoInterpretedMotion(command, speed,
        // autonomous-bit)`"* — the stamp gate and the player's autonomous filter
        // ran on the caller (`acre::movement`), so every entry here is an
        // accepted action. Item C2: this is how `LogOut 0x1000011E` reaches
        // §3.6's action arm and its link animation (`animation.md` §3.4.7).
        let gravity = self.state & state_bits::GRAVITY != 0;
        let creature = self.weenie.creature;
        let (contact, walkable) = (self.contact(), self.on_walkable());
        let forward = self.interpreted.forward_command;
        for a in &interp.actions {
            let Some(cmd) = crate::command::resolve_index(a.command_index) else {
                continue;
            };
            if let Some(mi) = self.motion_interp.as_mut() {
                let _ = mi.do_interpreted_motion(
                    cmd,
                    a.speed,
                    contact_allows_move(cmd, creature, gravity, contact, walkable),
                    crate::state::queued_jump_error(cmd, forward),
                );
            }
        }
        // Item TP3: an action's own MotionData may carry a velocity or omega
        // (§3.15.8); adopt the queue's answer after the list, as after the
        // four-command shape.
        self.adopt_sequence_from_queue();
        self.erase_completed_actions();
        Ok(())
    }

    /// `CMotionInterp::MotionDone`'s action half (`animation.md` §3.15.1): an
    /// action popped from the reporting FIFO is erased from BOTH motion states
    /// (`InterpretedMotionState::RemoveAction` / `RawMotionState::RemoveAction`)
    /// — and, item QM1, the object is UNSTUCK (`movement.md` §3.11.2 (h): *"a
    /// finished motion — `CMotionInterp::MotionDone+0x01D`, when the completed
    /// pending record carries `0x10000000`"*), inside the same `process_hooks`
    /// that fired the anim-done hook, before the transition.
    fn erase_completed_actions(&mut self) {
        let Some(mi) = self.motion_interp.as_mut() else {
            return;
        };
        let done = std::mem::take(&mut mi.events.actions_completed);
        if !done.is_empty() {
            self.unstick(crate::sticky::Unstick::MotionDone);
        }
        for cmd in done {
            let idx = crate::command::pack_index(cmd);
            if let Some(i) = self.raw.actions.iter().position(|a| a.command_index == idx) {
                self.raw.actions.remove(i);
            }
            if let Some(i) = self
                .interpreted
                .actions
                .iter()
                .position(|a| a.command_index == idx)
            {
                self.interpreted.actions.remove(i);
            }
        }
    }

    /// `CMotionInterp::apply_interpreted_movement`'s command half
    /// (`animation.md` §3.16; `movement.md` §3.4): *"up to four commands every
    /// time it runs, in this fixed order: the style, then either `Falling` (no
    /// contact) or the forward command, then the sidestep command or a
    /// `StopInterpretedMotion(SideStepRight)`, then the turn command or a
    /// `StopInterpretedMotion(TurnRight)`"* — each through `DoInterpretedMotion`
    /// with its own `contact_allows_move` verdict (§3.16 item 2). Nothing here
    /// touches [`PhysicsObj::sequence`]: the rates that move the body are
    /// [`PhysicsObj::refresh_sequence`]'s, before this.
    ///
    /// `movement.md` §3.4 CORRECTED (A·R185): *"the style is issued
    /// unconditionally and first — ahead of the `contact_allows_move` test, with
    /// no same-style compare anywhere in this function (the no-op lives in the
    /// motion table)"*, so a `{style, 0}` pair lands on BOTH queues every
    /// rebuild and drains at once. *"Three shapes, not one: contact (style,
    /// forward, sidestep-or-stop, turn-or-stop), no contact (style, `Falling`,
    /// turn-or-stop) — the sidestep slot is skipped entirely — standing long
    /// jump (style, `Ready` at 1.0, `SideStepRight` stop, turn-or-stop)."*
    fn apply_interpreted_movement(&mut self, interp: &InterpretedMotionState) {
        // `movement.md` §3.11.3 (a) 2 (A·R338, §3.4's writer list): the function BEGINS by
        // testing the interpreted forward against `RunForward` and, when equal, copies
        // `forward_speed` into `my_run_rate` — before any motion is issued. A remote
        // player's key run is the path: his `0xF74C` carries `RunForward` at his run rate
        // and nothing else, so `my_run_rate` holds his LAST run's speed until another run
        // or a MoveTo replaces it (the ctor seeds 1.0).
        if interp.forward_command == command::RUN_FORWARD {
            self.run_rate = interp.forward_speed;
        }
        let gravity = self.state & state_bits::GRAVITY != 0;
        let (contact, walkable) = (self.contact(), self.on_walkable());
        let creature = self.weenie.creature;
        let allows = |cmd: u32| contact_allows_move(cmd, creature, gravity, contact, walkable);
        // §3.7.1 (4): the code `DoInterpretedMotion` stores on each node it
        // queues, against THIS object's current forward command (item LG2, U51).
        let forward = self.interpreted.forward_command;
        let jump_error = |cmd: u32| crate::state::queued_jump_error(cmd, forward);
        let charging = self.standing_longjump;
        let Some(mi) = self.motion_interp.as_mut() else {
            return;
        };
        // Item C4: the four-command shape is `MotionInterp::apply_interpreted`,
        // the one body every creature's `0xF74C` goes through; this object
        // supplies its own contact answer and the long-jump charge.
        mi.apply_interpreted(
            &InterpretedCommands {
                style: interp.current_style,
                forward: interp.forward_command,
                forward_speed: interp.forward_speed,
                sidestep: interp.sidestep_command,
                sidestep_speed: interp.sidestep_speed,
                turn: interp.turn_command,
                turn_speed: interp.turn_speed,
            },
            &allows,
            &jump_error,
            charging,
        );
        self.adopt_sequence_from_queue();
    }

    /// **Item TP3 (`animation.md` §3.15.8)** — take `seq.velocity` and
    /// `seq.omega` from the ANIMATION QUEUE, which is the only place that
    /// knows which MotionData was appended.
    ///
    /// §3.15.8: *"Integrate the playing node's per-frame `pos_frames` for
    /// linear motion, and keep `seq.velocity` as the MotionData's own vector
    /// (zero for every locomotion command in the shipped data, non-zero only
    /// for sidestep); apply `seq.omega` every step regardless of the
    /// animation."* **The MotionData's own** — the entry
    /// `GetObjectSequence` actually chose, which `§3.6`'s
    /// `add_motion`/`combine_motion` have already scaled by the command speed
    /// inside [`MotionInterp`].
    ///
    /// Which entry that is, is not a constant of the command:
    /// `animation.md` §3.15.7 answer 2 has the human table's
    /// `cycles[(NC, SideStepRight)]` carrying one animation and **no**
    /// velocity, and `modifiers[SideStepRight]` animation-less with
    /// `(1.25, 0, 0)`. A sidestep **from standing** is taken by the cyclic
    /// arm and carried by its animation's `pos_frames`; a sidestep **laid
    /// over a locomotion cycle** is refused by `is_allowed`, falls through to
    /// the modifier arm, and is carried by that velocity with no animation of
    /// its own. The two are exclusive.
    ///
    /// Until TP3 this object took its velocity from
    /// [`crate::rates::ground_rate`], a parallel derivation off
    /// `animation.md` §3.7's rate table which answers `r.sidestep · speed` for
    /// `SideStepRight` **whatever arm the queue took** — so a sidestep-in-place
    /// got the animation's `pos_frames` through
    /// [`MotionInterp::step_root`] *and* a velocity of the same size, both
    /// into the one offset frame of `quantum.md` §3.3 step 8 that §7.1 W1 says
    /// is written, never summed. Measured at 2.8947 m/s against §3.7's
    /// 1.4976 — the strafe speed reported far too fast (item TP3).
    ///
    /// The rates table keeps `pos_frame_rate`: that is the FALLBACK for an
    /// object with no animation queue (item DG3e), which this never reaches.
    fn adopt_sequence_from_queue(&mut self) {
        if self.sabotage_summed_sidestep {
            return;
        }
        let Some(mi) = self.motion_interp.as_ref() else {
            return;
        };
        let (v, o) = (mi.seq.velocity, mi.seq.omega);
        self.sequence.velocity = Vec3::from(v);
        self.sequence.omega = Vec3::from(o);
        // §3.4/§4: a charging standing long jump moves nothing
        // ([`Self::refresh_sequence`] freezes the fallback for the same
        // reason). Turning is untouched — §3.4 freezes only the two
        // translating slots.
        if self.standing_longjump {
            self.sequence.velocity = Vec3::ZERO;
        }
    }

    /// Attach the object's motion table path (item C1) and issue the current
    /// interpreted state into it, so the sequence matches what the keys hold.
    pub fn attach_motion(&mut self, mi: MotionInterp) {
        self.movement_manager = true;
        self.motion_interp = Some(mi);
        let interp = self.interpreted.clone();
        self.apply_interpreted_movement(&interp);
    }

    /// Everything the motion path produced since the last drain (the frames
    /// left, for the hook queue; the `MotionDone` reports). Empty with no path.
    pub fn take_motion_events(&mut self) -> MotionEvents {
        self.motion_interp
            .as_mut()
            .map(MotionInterp::take_events)
            .unwrap_or_default()
    }

    /// `CPartArray::Update` → `CSequence::update` for one quantum
    /// (`quantum.md` §3.3 step 8): the clock, the root motion into
    /// `step_root`, the crossed frames' hooks QUEUED. The zero-animation
    /// drain (`CPartArray::HandleMovement`, step 27) runs AFTER the
    /// transition — [`PhysicsObj::handle_movement`]; until QM1 it ran here,
    /// at the top of the quantum.
    fn step_motion(&mut self, quantum: f32) {
        if let Some(mi) = self.motion_interp.as_mut() {
            mi.update(quantum);
        }
    }

    /// `CPhysicsObj::process_hooks` (`quantum.md` §3.3 step 15): the last act
    /// of `UpdatePositionInternal` — the anim-done hooks queued by step 8 fire
    /// (`AnimationDone` → `MotionDone`: the queue pop, the action erase and the
    /// action's unstick) BEFORE the candidate is tested against the world.
    fn process_hooks(&mut self) {
        self.tr(15);
        if let Some(mi) = self.motion_interp.as_mut() {
            mi.process_hooks();
        }
        self.erase_completed_actions();
    }

    /// `CPartArray::HandleMovement` → `MotionTableManager::UseTime` (`quantum.md`
    /// §3.7 step 27): the zero-animation drain, after the transition.
    fn handle_movement(&mut self) {
        self.tr(27);
        if let Some(mi) = self.motion_interp.as_mut() {
            mi.handle_movement();
        }
        self.erase_completed_actions();
    }

    /// `MotionTableManager::HandleExitWorld` (`animation.md` §3.15.3): the
    /// pending queue drained with `success = 0`, the sequence untouched — what
    /// the log-off's unfinished dissolve gets when the world goes away.
    pub fn handle_exit_world(&mut self, resolve: &mut dyn FnMut(u32) -> Option<u32>) {
        if let Some(mi) = self.motion_interp.as_mut() {
            mi.handle_exit_world();
        }
        self.erase_completed_actions();
        // §3.11.2(h): leaving the world unsticks.
        self.unstick(crate::sticky::Unstick::ExitWorld);
        // `CPhysicsObj::exit_world` is one of `report_collision_end`'s five callers and
        // passes `force = 1` (`world/portalspace.md` §8.1.2a's census; `collision.md`
        // §3.7.1) — the table emptied, every record's end reported. Its place among
        // `exit_world`'s other calls is not stated; a forced sweep's outcome does not
        // depend on it. Item TOUCH1.
        self.report_collision_end(true, resolve);
    }

    /// Push the interpreted state through the motion table into the sequence
    /// (§3.6's `add_motion`/`combine_motion` chain, rates from `animation.md` §3.7).
    pub fn refresh_sequence(&mut self) -> Result<(), PhysicsError> {
        // DG3: a creature's rates are its own table's (§3.5's law over its
        // MotionData + pos_frames); the player's are the spec's human table.
        // PU1: the player's locomotion stays on the human table as stated;
        // a command that table has no entry for (a non-locomotion substate —
        // `Pickup`) is selected through his OWN table (§3.6), which moves
        // nothing for a command it lacks — never a refusal of the whole apply.
        let rate = match &self.rate_table {
            Some(t) => t.state_rate(&self.interpreted),
            None => match (rates::state_rate(&self.interpreted), &self.substate_table) {
                (Some(r), _) => r,
                (None, Some(t)) => t.state_rate(&self.interpreted),
                (None, None) => {
                    return Err(PhysicsError::NoRate {
                        style: self.interpreted.current_style,
                        command: self.interpreted.forward_command,
                    })
                }
            },
        };
        self.sequence = Sequence::from_rate(rate);
        if self.standing_longjump {
            // §3.4/§4: while a standing jump is charging, forward/sidestep Do/Stop
            // calls **mutate the interpreted state without touching physics**. The
            // state keeps the direction (which is what the takeoff below reads); the
            // sequence does not move the object. Turning is untouched — §3.4 freezes
            // only the two translating slots.
            self.sequence.velocity = Vec3::ZERO;
            // DG3e: the fallback translation (`pos_frame_rate`, the no-animation
            // path) is frozen too, else a charging body without an animation queue
            // would creep forward.
            self.sequence.pos_frame_rate = Vec3::ZERO;
        }
        Ok(())
    }

    /// `CMotionInterp::is_standing_still` (§3.7's charge precondition) — **four EXACT
    /// tests, all required, no slot with a tolerance.**
    ///
    /// The forward slot must hold exactly `Ready` (0x41000003); the sidestep and turn
    /// slots must hold exactly **0**. Those are different values and the spec is
    /// explicit that they are not interchangeable: *"a forward slot holding 0, or a
    /// sidestep or turn slot holding `Ready`, is not standing still."* Both transient
    /// ground bits — `CONTACT` and `ON_WALKABLE` — must be held as well.
    ///
    /// (This accepted `0 || Ready` in all three slots until A·R81, which is strictly
    /// wider: it charged a standing long jump out of a forward slot that had never
    /// been driven to `Ready`, and out of a turn slot idling at `Ready`.)
    pub fn is_standing_still(&self) -> bool {
        self.interpreted.forward_command == command::READY
            && self.interpreted.sidestep_command == 0
            && self.interpreted.turn_command == 0
            && self.contact()
            && self.on_walkable()
    }

    /// `CMotionInterp::charge_jump` (§3.7): the jump key going **down**.
    ///
    /// Charging from a complete standstill sets `standing_longjump`, which freezes
    /// locomotion for the duration of the charge (see [`PhysicsObj::refresh_sequence`]).
    /// This is what makes the retail input players called a **shift-jump / charged
    /// directional jump** behave the way it does: hold jump, *then* press a direction —
    /// nothing moves while the power bar fills, and the direction is spent all at once
    /// on release. Returns whether the charge is a standing long jump.
    ///
    /// The power bar itself is the UI's (`ui/panels.md` §6.11.1) and the
    /// charge's clock the combat system's (§3.7.3) — `acre::jumpbar`.
    /// `load` is the character's `InqLoad`, the charge gate's 0x49 input.
    pub fn charge_jump(&mut self, load: f32) -> Result<bool, JumpRefusal> {
        self.jump_charge_is_allowed(load)?;
        self.standing_longjump = self.is_standing_still();
        Ok(self.standing_longjump)
    }

    /// `jump_charge_is_allowed` (§3.7, A·R200): two tests, in order —
    /// `CWeenieObject::CanJump` false ⇒ **0x49** ([`can_jump`]: `load < 2.0`),
    /// then the interpreted forward command in the no-charge set ⇒ **0x48**:
    /// **`Fallen 0x40000008`** and `[0x41000012, 0x41000014]` in both builds,
    /// plus **`Sanctuary 0x10000057` in 11.6096** (the build this client
    /// targets). `Dead 0x40000011` is NOT in the gate (the spec's earlier
    /// `Dead` was corrected to `Fallen`; item JH2). **The charge is not gated
    /// on ground contact** — §3.7 puts that test on the release
    /// (`jump_is_allowed`), so a charge begun on the ground and released in
    /// the air is refused at the release, with 0x24.
    pub fn jump_charge_is_allowed(&self, load: f32) -> Result<(), JumpRefusal> {
        if !can_jump(load) {
            return Err(JumpRefusal::TooLoaded);
        }
        let f = self.interpreted.forward_command;
        if f == command::FALLEN
            || (0x4100_0012..=0x4100_0014).contains(&f)
            || f == command::SANCTUARY
        {
            return Err(JumpRefusal::ForwardForbids);
        }
        Ok(())
    }

    /// `CMotionInterp::jump_is_allowed` (§3.7.1), the release's ladder — the
    /// first arm that fires wins:
    ///
    /// 1. no physics object ⇒ 0x24 — this IS the object, never fires;
    /// 2. **ground contact**: under `IsCreature()` (every body this sim drives is
    ///    the player, a creature) and `GRAVITY_PS`, the transient state must carry
    ///    **`CONTACT_TS` AND `ON_WALKABLE_TS`** ⇒ else 0x24 (A·R200: the same run
    ///    `contact_allows_move` ends with; a contact steeper than the walkable
    ///    gate is refused). Gravity off skips the test — retail's own escape;
    /// 3. `IsFullyConstrained` ⇒ 0x47 — the leash past 0.9 × max (§3.11.2 (j), item
    ///    LH1); false while no leash is armed;
    /// 4. the head pending motion's stored `jump_error_code` — the HEAD alone,
    ///    no count condition ⇒ that code verbatim ([`JumpRefusal::PendingForbids`];
    ///    the queue stores [`crate::state::queued_jump_error`] per push — item LG2);
    /// 5. [`PhysicsObj::jump_charge_is_allowed`] re-run ⇒ 0x49 / 0x48;
    /// 6. `motion_allows_jump(forward command)` ⇒ 0x48 ([`crate::state::motion_allows_jump`]);
    /// 7. `JumpStaminaCost` false ⇒ 0x47 — constant `true` for the player
    ///    (§3.7.1 (7): it reads no vital; zero stamina refuses nothing here).
    pub fn jump_is_allowed(&self, load: f32) -> Result<(), JumpRefusal> {
        if self.sabotage_accept_airborne_jump {
            return Ok(());
        }
        let gravity = self.state & state_bits::GRAVITY != 0;
        if gravity && !(self.contact() && self.on_walkable()) {
            return Err(JumpRefusal::NoContact);
        }
        // Arm 3 (§3.7.1 (3); §3.11.2 (j) LOCAL 2, item LH1): `IsFullyConstrained` — the
        // leash past 0.9 × max.
        if self.constraint.is_fully_constrained() {
            return Err(JumpRefusal::FullyConstrained);
        }
        // Arm 4 (§3.7.1 (4)): *"`pending.head.jump_error_code != 0 → return
        // it`; the test is on the head alone, with no count condition"*.
        if let Some(code) = self
            .motion_interp
            .as_ref()
            .and_then(|mi| mi.pending_motions().front())
            .map(|n| n.jump_error)
            .filter(|c| *c != 0)
        {
            return Err(JumpRefusal::PendingForbids(code));
        }
        self.jump_charge_is_allowed(load)?;
        if crate::state::motion_allows_jump(self.interpreted.forward_command) != 0 {
            return Err(JumpRefusal::ForwardForbids);
        }
        Ok(())
    }

    /// `CMotionInterp::jump(extent)` → `LeaveGround` → `get_leave_ground_velocity`
    /// (§3.7). Sets the takeoff velocity and clears ON_WALKABLE.
    ///
    /// The horizontal velocity is [`rates::state_velocity`] over the **interpreted
    /// state** — so a direction pressed during a charge launches with it even though
    /// the object never moved while charging. That is retail's own behaviour and the
    /// `phys-track` jump group measures it: 3.1200 m/s when a direction was pressed,
    /// 0 when none was.
    ///
    /// A step run with a landscape flies the arc and lands it (`collision.md` §3.11);
    /// one run without a landscape keeps the takeoff velocity and holds position —
    /// [`PhysicsObj::update_object`] reports the interval as unsimulated rather than
    /// pretending to fly it, which is the mode `phys-track` replays in.
    ///
    /// **Item PB3** — `jump_skill` is `None` when `InqJumpVelocity` failed (`movement.md` §3.7.2,
    /// A·R375 #266): *"The failed inquiry is not skill 0"* — `get_jump_v_z` returns **0.0**, so
    /// the body leaves the ground with its state velocity and no vertical component.
    pub fn jump(
        &mut self,
        extent: f32,
        jump_skill: Option<f32>,
        load: f32,
    ) -> Result<Vec3, JumpRefusal> {
        // §3.7: `jump_is_allowed` runs FIRST, and a refusal changes nothing —
        // no extent, no LeaveGround, no velocity (item JP1: the mid-air jump).
        self.jump_is_allowed(load)?;
        let extent = extent.clamp(rates::MIN_JUMP_EXTENT, 1.0);
        let mut v_local = rates::state_velocity(&self.interpreted, self.inq_run_rate());
        v_local.z = match jump_skill {
            Some(skill) => rates::jump_v_z(extent, rates::jump_height(load, skill, extent, 1.0)),
            None => 0.0,
        };
        // The charge is spent: locomotion unfreezes (the object is airborne anyway,
        // and §3.6 zeroes animation translation until it lands).
        self.standing_longjump = false;
        // §3.11's takeoff order: LeaveGround first, then the velocity, then gravity.
        // The `set_on_walkable` re-application cannot fire on the falling edge, so the
        // result is infallible here.
        let _ = self.set_on_walkable(false);
        self.transient &= !transient::CONTACT;
        self.contact_plane = None;
        // The takeoff velocity is local; the object's own velocity is global (§3.7).
        self.set_local_velocity(v_local);
        self.calc_acceleration();
        Ok(v_local)
    }

    /// `CPhysicsObj::UpdatePositionInternal(quantum, &out)` — **item QM1,
    /// `physics/quantum.md` §3.3 steps 7–12**: ONE local `Frame offset` and
    /// its writers, in the body's order, last wins:
    ///
    /// * **7** identity;
    /// * **8** (not `HIDDEN_PS`) `CPartArray::Update` → `CSequence::update`:
    ///   the PLAYING animation's root motion (`pos_frames`, item DG3e /
    ///   `animation.md` §3.15.8) and `apply_physics`' `velocity·dt` /
    ///   `omega·dt`; the hooks are queued, not run;
    /// * **9** `ON_WALKABLE` clear → `origin *= 0` (an airborne body gets no
    ///   root motion; the rotation stands); else `origin *= m_scale`;
    /// * **10** `InterpolationManager::adjust_offset` — when it acts, the
    ///   WHOLE frame is REPLACED by the node step (`Frame::operator=`);
    /// * **11** `StickyManager::adjust_offset` — when it acts, the origin is
    ///   STORED (the steer) and the frame's heading SET to the delta;
    /// * **12** `ConstraintManager::adjust_offset` — with a leash, `CONTACT`
    ///   and whatever is in the frame: accumulate its length, scale it.
    ///
    /// Retail's three writers never add (§7.1 W1): a remote creature walking
    /// a node does NOT also walk by its run cycle, and the root motion
    /// survives only on the quanta no manager writes — the failing-node
    /// quantum, the reached-node quantum, the no-node quantum, the unarmed
    /// sticky quantum (§7.1 W2). Until QM1 the three were summed
    /// (`total = root + interp + sticky`, CO5h's instrument) — 421 of the
    /// 2,296 stuck verdicts in the recorded `acre-5f41468-20260921-213317.log`
    /// carried a second writer's metres on top of the steer.
    ///
    /// Returns the offset frame (local); records the writer.
    pub fn update_position_internal(&mut self, quantum: f32) -> Frame {
        self.tr(7);
        let mut offset = Frame::IDENTITY;
        let hidden = self.state & state_bits::HIDDEN != 0;
        if !hidden {
            self.tr(8);
            self.step_motion(quantum);
            match &self.motion_interp {
                Some(mi) if !self.sabotage_command_velocity => {
                    offset.origin += Vec3::from(mi.step_root())
                }
                // No queue, or the DG3e sabotage: the per-command average
                // velocity (the pre-DG3e path that slides through a rootless
                // link).
                _ => offset.origin += self.sequence.pos_frame_rate * quantum,
            }
            // `apply_physics`: the sequence's six-float velocity·dt (zero for
            // every locomotion command in the shipped data; the sidestep slide
            // is the only non-zero one) and omega·dt (the turn cycles).
            self.sequence.apply_physics(&mut offset, quantum);
            self.tr(9);
            if !self.on_walkable() {
                offset.origin = Vec3::ZERO;
            } else {
                offset.origin *= self.scale;
            }
        }
        // The root motion this quantum produced, in the world (reporting).
        self.last_root_offset = self.position.frame.local_to_global_vec(offset.origin);
        self.last_interp_offset = Vec3::ZERO;
        self.last_sticky_offset = Vec3::ZERO;
        self.last_offset_writer = OffsetWriter::Root;
        // `PositionManager::adjust_offset` — NOT gated on `HIDDEN_PS`
        // (§7.2 A10): interpolation → sticky → constraint into the SAME frame.
        let summed = self.sabotage_summed_offset;
        let max_speed = crate::rates::max_speed(self.inq_run_rate());
        // `InterpolationManager::adjust_offset` reads `fUseAdjustedSpeed_` — 1 in `.data`,
        // never written — so retail ALWAYS caps the node step at 2 × the ADJUSTED speed
        // (`movement.md` §3.11.3 (d) 3, §3.11 A·R338): twice a runner's run speed.
        let node_speed = self.adjusted_max_speed();
        let curr = self.position;
        let stuck = self.sticky.as_ref().is_some_and(|s| s.is_stuck());
        let contact = self.contact();
        if let Some(i) = self.interp.as_mut() {
            if let Some(step) = i.adjust_offset(&curr, quantum, node_speed, stuck, contact) {
                self.tr(10);
                self.last_interp_offset = curr.frame.local_to_global_vec(step.origin);
                if summed {
                    // The sabotage: the node step ADDED to the root motion,
                    // its rotation slerped by the fraction (the pre-QM1 read).
                    let root = offset.origin;
                    offset = step;
                    offset.origin += root;
                } else {
                    // `[im.assign]` `Frame::operator=(&offset, step)`.
                    offset = step;
                }
                self.last_offset_writer = OffsetWriter::Interp;
            }
        }
        let my_radius = self.body.spheres.first().map_or(0.48, |s| s.radius);
        if let Some(st) = self.sticky.as_mut() {
            let live = self.sticky_live.as_ref().map(|(p, _)| p);
            if let Some(steer) = st.adjust_offset(&curr, my_radius, quantum, max_speed, live) {
                self.tr(11);
                self.last_sticky_offset = curr.frame.local_to_global_vec(steer.local_origin);
                if summed {
                    offset.origin += steer.local_origin;
                } else {
                    // `[sm.assign]`: three `MOV`s into the origin, then
                    // `Frame::set_heading(&offset, bearing − my heading)`.
                    offset.origin = steer.local_origin;
                }
                offset.set_heading(steer.heading_delta);
                self.last_offset_writer = OffsetWriter::Sticky;
            }
        }
        // `ConstraintManager::adjust_offset` (`[cm.gate]`): under `CONTACT` the origin
        // is scaled — whatever writer left it, the run's own root motion included — and
        // with or without contact its (scaled) length is accumulated (§3.11.2 (j) LOCAL
        // 1–2, item LH1). The velocity step comes after and is never leashed.
        if self.constraint.active {
            if contact {
                self.tr(12);
                offset.origin = self.constraint.adjust(offset.origin);
            } else {
                self.constraint.accumulate(offset.origin);
            }
        }
        offset
    }

    /// Apply one quantum, motion only. Returns the frame offset.
    ///
    /// Public because the drivers that own a step loop — [`crate::sim::Sim`] and the
    /// MoveTo manager's tests — must interleave the managers between steps exactly as
    /// `UpdateObjectInternal` does (§3.6: frame change first, managers after).
    pub fn step(&mut self, quantum: f32) -> Result<Frame, PhysicsError> {
        self.step_in(quantum, None)
    }

    /// One whole quantum over a collision surface WITHOUT a MoveTo manager
    /// between: `UpdateObjectInternal`'s candidate and adoption (steps 5–23,
    /// [`PhysicsObj::update_object_internal`]) then the manager ticks
    /// (steps 27–29, [`PhysicsObj::managers_use_time`], on the object's own
    /// clock as the wall clock). The stepping drivers that have a MoveTo
    /// manager run the two halves themselves with step 26 between.
    pub fn step_in(
        &mut self,
        quantum: f32,
        land: Option<&dyn Landscape>,
    ) -> Result<Frame, PhysicsError> {
        let off = self.update_object_internal(quantum, land)?;
        let wall = self.stepper.phys_now;
        self.managers_use_time(quantum, land, wall);
        Ok(off)
    }

    /// **`CPhysicsObj::UpdateObjectInternal(dt)` through `SetPositionInternal`
    /// — item QM1, `physics/quantum.md` §3.2–§3.6 (steps 5–23).** Under the
    /// `ACTIVE` guard (the caller's): (6) `jumped_this_frame := 0`; (7–12) the
    /// offset frame; (13) `combine` onto the body's frame; (14)
    /// `UpdatePhysicsInternal` — `v·dt + a·dt²/2` ADDED, the one composing
    /// writer, then `grotate(omega·dt)`; (15) `process_hooks`; (16)
    /// `Vector3::operator==` — the 0.2 mm box; then one of three arms: (17)
    /// no-move `set_frame` (rotation adopted, no transition, `cached_velocity
    /// := 0`), or arm C — `ALIGNPATH_PS` / `SLEDDING_PS` heading overrides on
    /// the CANDIDATE, (18–19) `transition`, NULL → (20) `set_frame(old origin,
    /// new rotation)` and `cached_velocity := 0`, else `cached_velocity :=
    /// get_offset(m_position, curr_pos) / dt` from the PRE-adopt position and
    /// (21–23) `SetPositionInternal`. Returns the offset frame.
    pub fn update_object_internal(
        &mut self,
        quantum: f32,
        land: Option<&dyn Landscape>,
    ) -> Result<Frame, PhysicsError> {
        self.tr(5);
        // Step 6: `CHECK_ETHEREAL` → `set_ethereal(0)` is the door's own
        // (`acre::doors`, §3.13.1 step 5); no tracked creature carries it.
        self.jumped_this_frame = false;
        let offset = self.update_position_internal(quantum);
        let old = self.position;
        // Step 13: `out := combine(m_position.frame, offset)` — the offset is
        // applied in the BODY's frame (`frame.md` §3.3).
        self.tr(13);
        let mut new_frame = Frame::combine(&self.position.frame, &offset);
        self.last_offset = new_frame.origin - self.position.frame.origin;
        let hidden = self.state & state_bits::HIDDEN != 0;
        if !hidden {
            // Step 14: `UpdatePhysicsInternal` — the ballistic term ADDED
            // onto the composed frame (`collision.md` §3.2), then the omega
            // rotation. Friction acts only through a contact plane.
            self.tr(14);
            // `[uphi.rest]` `|v|² ≤ 0` → the rest arm: `[uphi.rest_deact]` no
            // `movement_manager` and `ON_WALKABLE` → clear `ACTIVE` — a
            // resting, unmanaged body (a dropped item) deactivates itself here.
            if self.velocity.length_squared() <= 0.0 && !self.movement_manager && self.on_walkable()
            {
                self.transient &= !transient::ACTIVE;
            }
            if land.is_some() {
                let plane = if self.on_walkable() {
                    self.contact_plane.map(|c| c.plane.normal)
                } else {
                    None
                };
                let b = ballistic::step(
                    self.velocity,
                    self.acceleration,
                    quantum,
                    plane,
                    self.friction,
                    self.state & state_bits::SLEDDING != 0,
                );
                new_frame.origin += b.offset;
                self.velocity = b.velocity;
            }
            // **Item MS1** — the create `OMEGA` tumbles the missile about the
            // global axes (`collision.md` §3.14.6 point 3): `out.grotate(omega·dt)`.
            if self.missile_omega != Vec3::ZERO && quantum > 0.0 {
                new_frame.grotate(self.missile_omega * quantum);
            }
        }
        // Step 15: this quantum's hooks — `MotionDone`, the action's unstick —
        // BEFORE the transition (§7.2 A1).
        self.process_hooks();
        if !new_frame.is_valid() {
            return Err(PhysicsError::InvalidFrame);
        }
        // Step 16: `AC1Legacy::Vector3::operator==` — true iff |Δx|, |Δy|,
        // |Δz| ≤ F_EPSILON (0.2 mm) — `[veq.eps]`, §7.1 W4.
        self.tr(16);
        let d = (new_frame.origin - self.position.frame.origin).abs();
        let same_origin = d.max_element() <= crate::collide::F_EPSILON;
        if self.body.is_sphereless() {
            // Arm A — sphere-less (`quantum.md` §3.4 `[uoi.nosphere]`, tested
            // BEFORE the 0.2 mm box, item NS1): `part_array == NULL` or
            // `GetNumSphere() == 0`. `[uoi.nosphere_deact]`: no
            // `movement_manager` and `ON_WALKABLE` → clear `ACTIVE`;
            // `[uoi.nosphere_setframe]`: `newpos.origin := m_position.origin`,
            // `set_frame(newpos.frame)` — the rotation of steps 8–14 adopted,
            // the translation DISCARDED; `[uoi.cached0]` `cached_velocity := 0`.
            // No transition ever runs for such a body: a sign the shard creates
            // in the air stays there, whatever §3.2 integrated into `velocity`
            // (§3.15.10 (a)'s `dummy_sphere` is the transition's and the
            // placement's, never this step's).
            if !self.movement_manager && self.on_walkable() {
                self.transient &= !transient::ACTIVE;
            }
            self.tr(17);
            self.position.frame.set_rotate(new_frame.quat());
            self.last_step = StepVerdict::default();
            self.cached_velocity = Vec3::ZERO;
        } else if same_origin && !self.sabotage_transition_on_equal_origin {
            // Arm B — no-move: `set_frame` (the rotation adopted), nothing
            // else: no transition, no contact refresh, no ladder count.
            self.tr(17);
            self.position.frame.set_rotate(new_frame.quat());
            self.last_step = StepVerdict::default();
            self.cached_velocity = Vec3::ZERO;
        } else {
            // Arm C — move. `ALIGNPATH_PS` noses the CANDIDATE along the
            // path; else `SLEDDING_PS` with a velocity faces it along the
            // velocity (`[uoi.alignpath]` / `[uoi.sledding]`).
            if self.missile_align || self.state & state_bits::ALIGNPATH != 0 {
                let d = new_frame.origin - self.position.frame.origin;
                if d.length_squared() > 1e-12 {
                    new_frame.set_vector_heading(d);
                }
            } else if self.state & state_bits::SLEDDING != 0 && self.velocity != Vec3::ZERO {
                new_frame.set_heading(ac_types::frame::vector_get_heading(self.velocity));
            }
            match land {
                Some(land) => {
                    self.tr(18);
                    let candidate = Position::new(self.position.objcell, new_frame);
                    let input = self.transition_input();
                    self.tr(19);
                    match crate::collide::transition::transition(&input, &old, &candidate, land) {
                        Some(result) => {
                            // `[uoi.cached_velocity]`: measured from the
                            // PRE-adopt `m_position` to the walk's `curr_pos`.
                            self.cached_velocity = if quantum > 0.0 {
                                old.get_offset(&result.position) / quantum
                            } else {
                                Vec3::ZERO
                            };
                            self.tr(21);
                            self.set_position_internal(result, land)?;
                        }
                        None => {
                            // Step 20 — the refused arm (§7.2 A3): the old
                            // origin, the NEW rotation, `cached_velocity := 0`.
                            self.tr(20);
                            self.position.frame.set_rotate(new_frame.quat());
                            self.cached_velocity = Vec3::ZERO;
                            self.last_step = StepVerdict {
                                blocked: true,
                                refusal: Some(
                                    crate::collide::transition::Refusal::NoOffsetSurvives,
                                ),
                                ..StepVerdict::default()
                            };
                        }
                    }
                }
                None => {
                    // The motion-only path (no collision surface): the
                    // candidate adopted as it is, its outdoor cell renormalized
                    // from the origin — no transition ran to commit one.
                    self.position.frame = new_frame;
                    self.cached_velocity = if quantum > 0.0 {
                        old.get_offset(&self.position) / quantum
                    } else {
                        Vec3::ZERO
                    };
                    if ac_types::position::is_outdoor_cell(self.position.objcell.raw())
                        && !self.position.adjust_to_outside()
                    {
                        return Err(PhysicsError::OffWorld {
                            cell: self.position.objcell.raw(),
                        });
                    }
                }
            }
        }

        // Item FX7 — `quantum.md` §3.6 / `collision.md` §3.8 (A·R432): the body's cell is
        // the one `SetPositionInternal` adopts (`curr_pos.objcell_id`, the scan's last land
        // hit); nothing re-derives it from the origin after the step, so a body on a cell
        // line keeps its −x / −y pick (`[96 96]` in `0x…25` → `0x…24`).
        Ok(offset)
    }

    /// **The manager ticks after the adoption — item QM1, `physics/quantum.md`
    /// §3.7 steps 27–29** (step 26, `MovementManager::UseTime` = the MoveTo
    /// manager alone, is the driver's, run between the two halves; step 24
    /// `CheckDetection` has no client-visible effect, §7.4 U3; step 25's feed
    /// runs on the TARGET's quantum — the owner's): (27) `CPartArray::
    /// HandleMovement`, the zero-animation drain; (28) `InterpolationManager::
    /// UseTime` — the blip with `node_fail_counter > 3`: `SetPositionSimple
    /// (tail, 1)`; a placement that lands `StopInterpolating`s, one that does
    /// not is RETRIED next quantum with the head node still walked (§7.2 A2);
    /// (29) `StickyManager::UseTime` LAST — the expiry on the WALL clock
    /// `cur_time`, not the object's (§7.2 A14). `ConstraintManager::UseTime`
    /// is a `ret`.
    pub fn managers_use_time(&mut self, quantum: f32, land: Option<&dyn Landscape>, cur_time: f64) {
        self.handle_movement();
        // Step 25, the voyeur's own half: a target not updated for 10 s is
        // status 6 (the feed itself is the target's quantum — the owner's).
        if let Some(st) = self.sticky.as_mut() {
            if let Some(u) = st.targetting(quantum as f64) {
                self.unsticks.push(u);
                st.events.push(crate::sticky::Event::Unstuck(u));
                self.sticky = None;
            }
        }
        if self.interp.is_some() {
            self.tr(28);
        }
        if let Some(p) = self.interp.as_ref().and_then(|i| i.blip_target()) {
            let placed = self.set_position_simple(p, land);
            if let Some(i) = self.interp.as_mut() {
                i.blip_placed(placed.free);
            }
        }
        if self.sticky.is_some() {
            self.tr(29);
        }
        if let Some(u) = self.sticky.as_mut().and_then(|s| s.use_time(cur_time)) {
            self.unstick(u);
        }
    }

    /// **Item CO5c — `CPhysicsObj::stick_to_object` / `PositionManager::StickTo`**
    /// (§3.11.2(c)): a new stick unsticks first, then arms with the target's
    /// current position when the owner has it. The MoveTo is cancelled by the
    /// owner (`cancel_moveto`), so `IsMovingTo()` is false while stuck
    /// (§3.11.2(j)).
    ///
    /// `now` is `Timer::cur_time` at the `StickTo` — the deadline's one
    /// writer (item QM1: the timeout is on the wall clock, §3.11.2 (h)).
    pub fn stick_to(
        &mut self,
        target: u32,
        target_radius: f32,
        target_pos: Option<Position>,
        now: f64,
    ) {
        if self.sticky.is_some() {
            self.unstick(crate::sticky::Unstick::NewStick);
        }
        self.sticky = Some(crate::sticky::Sticky::stick_to(
            target,
            target_radius,
            target_pos,
            now,
        ));
    }

    /// **Item TOUCH1 — `CPhysicsObj::track_object_collision(other, prev_has_contact)`**
    /// (`collision.md` §3.7.1): build a [`CollisionRecord`] — `touched_time` =
    /// `PhysicsTimer::curr_time` (this body's physics now, `Stepper::phys_now`), `ethereal`
    /// = the OTHER's `state & ETHEREAL_PS` — and `clobber` it in under `other.id`, creating
    /// the table on the first touch. *"Clobber returning 'the key was already there' is
    /// what suppresses a re-report"*: a NEW key reports through
    /// [`PhysicsObj::report_object_collision`]; a present key is refreshed in silence and
    /// stays silent until its record is reaped.
    pub fn track_object_collision(&mut self, other: CollidedObject, prev_has_contact: bool) {
        let rec = CollisionRecord {
            touched_time: self.stepper.phys_now,
            ethereal: other.state & state_bits::ETHEREAL != 0,
        };
        let table = self.collision_table.get_or_insert_with(BTreeMap::new);
        let was_there = table.insert(other.id, rec).is_some();
        if !was_there {
            self.report_object_collision(other, prev_has_contact);
        }
    }

    /// **Item TOUCH1 — `CPhysicsObj::report_collision_end(int force)`** (`collision.md`
    /// §3.7.1): no table → return. Otherwise walk EVERY record with `dt = curr_time −
    /// touched_time`: `dt > 1.0` → delete; else an `ethereal` record → delete when `dt >
    /// 0.0`, else iff `force`; else iff `force`. Each deleted key is collected and, after the
    /// walk, goes through [`PhysicsObj::report_object_collision_end`]. So an ordinary contact
    /// lingers 1.0 s past its last touch, an ethereal one is dropped as soon as any time at
    /// all has passed, and `force = 1` (`set_hidden`, `exit_world`, `teleport_hook`,
    /// `leave_world`) empties the table in one call; `handle_all_collisions` alone passes 0.
    /// `resolve` is `CObjectMaint::GetObjectA` → the other's state word.
    pub fn report_collision_end(
        &mut self,
        force: bool,
        resolve: &mut dyn FnMut(u32) -> Option<u32>,
    ) {
        let Some(table) = self.collision_table.as_mut() else {
            return;
        };
        let now = self.stepper.phys_now;
        let mut ended: Vec<u32> = Vec::new();
        table.retain(|id, rec| {
            // `FCOM` against the literal 1.0f, then `FCOMP` against 0.0 — the double
            // compared as it is.
            let dt = now - rec.touched_time;
            let delete = if dt > 1.0 {
                true
            } else if rec.ethereal {
                dt > 0.0 || force
            } else {
                force
            };
            if delete {
                ended.push(*id);
            }
            !delete
        });
        for id in ended {
            self.report_object_collision_end(id, resolve);
        }
    }

    /// **Item TOUCH1 — `CPhysicsObj::report_collision_start()`** (`collision.md` §3.7.1):
    /// the mirror sweep with NO deletion — for every record whose key still resolves
    /// (`CObjectMaint::GetObjectA`; an id that no longer exists is skipped),
    /// `report_object_collision(other, transient_state & CONTACT)`. The table survives
    /// intact: *"I am tangible again — re-announce every contact I am still standing in"*
    /// (`set_hidden`'s way out, `world/portalspace.md` §8.1.2 / §8.1.2a).
    pub fn report_collision_start(&mut self, resolve: &mut dyn FnMut(u32) -> Option<u32>) {
        let Some(table) = self.collision_table.as_ref() else {
            return;
        };
        let has_contact = self.transient & transient::CONTACT != 0;
        let others: Vec<CollidedObject> = table
            .keys()
            .filter_map(|id| resolve(*id).map(|state| CollidedObject { id: *id, state }))
            .collect();
        for other in others {
            self.report_object_collision(other, has_contact);
        }
    }

    /// **Item TOUCH1 — `CPhysicsObj::report_object_collision(other, prev_has_contact)`**
    /// (`collision.md` §3.15.5), both directions, without the profiles: the other carries
    /// `REPORT_COLLISIONS_AS_ENVIRONMENT_PS` → [`PhysicsObj::report_environment_collision`]
    /// and return (item TOUCH2); MY side, gated on my `REPORT_COLLISIONS_PS`, my weenie
    /// (every object this client collides with has one) and the other NOT
    /// `IGNORE_COLLISIONS_PS` — a MISSILE builds an `AtkCollisionProfile` for slot `+0x54`
    /// (the folded `DoCollision` body, §3.14.4) and then clears `MISSILE|ALIGNPATH|
    /// PATHCLIPPED` from its own state (item TOUCH2: here, under the gate, as §3.15.5 puts
    /// it), anything else an `ObjCollisionProfile` for `+0x50` (`mov eax,1 ; ret 4`, §3.13);
    /// then the MIRROR with the roles swapped (the other's `REPORT_COLLISIONS_PS`, my
    /// `IGNORE_COLLISIONS_PS`). **The mirror's missile arm, exactly** (item TOUCH3, §3.15.5,
    /// A·R513): the OTHER's live word carries `MISSILE_PS` → its `AtkCollisionProfile{part =
    /// −1, id = my id, location}` to the OTHER's weenie `+0x54` — the folded body, which tests
    /// the OTHER's `SCRIPTED_COLLISION_PS` and plays the OTHER's `default_script`
    /// ([`PhysicsObj::mirror_default_script_plays`]) — and return at once; it writes NO
    /// state word: the one `&= 0xFFFFFCBF` is my side's, so a missile other keeps
    /// `MISSILE|ALIGNPATH|PATHCLIPPED` (the § CORRECTION of 2026-10-08). Live only from
    /// [`PhysicsObj::report_collision_start`]: no `collide_object` entry is a missile
    /// (`missile_ignore`'s first test, §3.14.3). §3.15.5's transposed-flags erratum on the
    /// mirror is moot with no profile.
    fn report_object_collision(&mut self, other: CollidedObject, prev_has_contact: bool) {
        if other.state & state_bits::REPORT_COLLISIONS_AS_ENVIRONMENT != 0 {
            self.collision_reports
                .push(CollisionReport::AsEnvironment { other: other.id });
            self.report_environment_collision(prev_has_contact);
            return;
        }
        if self.state & state_bits::REPORT_COLLISIONS != 0
            && other.state & state_bits::IGNORE_COLLISIONS == 0
        {
            let missile = self.state & state_bits::MISSILE != 0;
            self.collision_reports.push(CollisionReport::Start {
                other: other.id,
                mirror: false,
                missile,
                prev_has_contact,
            });
            if missile {
                // `CALL [eax+0x54]` — the Atk slot, the folded body; then the mask.
                self.weenie_do_collision();
                self.clear_missile_state();
            }
        }
        if other.state & state_bits::REPORT_COLLISIONS != 0
            && self.state & state_bits::IGNORE_COLLISIONS == 0
        {
            let other_missile = other.state & state_bits::MISSILE != 0;
            self.collision_reports.push(CollisionReport::Start {
                other: other.id,
                mirror: true,
                missile: other_missile,
                prev_has_contact,
            });
            if other_missile {
                // Item TOUCH3: `CALL [eax+0x54]` on the OTHER's weenie — the folded body
                // reads the OTHER's `phys->state` (`TEST AH,AH`) — then `RET 8`: no store.
                if other.state & state_bits::SCRIPTED_COLLISION != 0 {
                    self.mirror_default_script_plays.push(other.id);
                }
            }
        }
    }

    /// **Item TOUCH2 — `CPhysicsObj::report_environment_collision(prev_has_contact)`**
    /// (`collision.md` §3.14.4, for EVERY body — terrain, a static, a building, or an object
    /// carrying `REPORT_COLLISIONS_AS_ENVIRONMENT_PS`): (1) under my `REPORT_COLLISIONS_PS`
    /// and my weenie (every body here has one), the `EnvCollisionProfile{velocity,
    /// me_in_contact}` to slot `+0x4C` — the folded `DoCollision` body (the profile itself is
    /// not built: the body reads none of it); (2) `colliding_with_environment = 1`; (3) under
    /// my `MISSILE_PS`, `state &= 0xFFFFFCBF`. Callers: step 23's `[hac.env_landing]` and
    /// [`PhysicsObj::report_object_collision`]'s `AS_ENVIRONMENT` arm.
    ///
    /// **Item TOUCH3 — the latch gates the WHOLE body** (§3.14.4 "The latch", A·R513, the
    /// `+0x06` read): latched ⇒ return at once — no `+0x4C` call, no latch store, no missile
    /// clear. Un-latched: step 1 under its own gate, then the `+0x74` store (every un-latched
    /// call, whether or not step 1 reached the weenie), then step 3. The one reset is
    /// [`PhysicsObj::handle_all_collisions`]'.
    pub fn report_environment_collision(&mut self, _prev_has_contact: bool) {
        if self.colliding_with_environment {
            return;
        }
        if self.state & state_bits::REPORT_COLLISIONS != 0 {
            self.weenie_do_collision();
        }
        self.colliding_with_environment = true;
        if self.state & state_bits::MISSILE != 0 {
            self.clear_missile_state();
        }
    }

    /// **Item TOUCH2 — `ACCWeenieObject::DoCollision`, the ICF-folded body of slots `+0x4C`
    /// (Env) and `+0x54` (Atk)** (`collision.md` §3.14.4): `phys->state` carries
    /// `SCRIPTED_COLLISION_PS 0x8000` (`TEST AH,AH`) → `play_default_script()`; return 1.
    /// The play is the owner's (it holds the stored `default_script` and the `PETABLE`): one
    /// count per call on [`PhysicsObj::default_script_plays`].
    fn weenie_do_collision(&mut self) {
        if self.state & state_bits::SCRIPTED_COLLISION != 0 {
            self.default_script_plays = self.default_script_plays.saturating_add(1);
        }
    }

    /// **Item TOUCH2** — the missile's `state &= 0xFFFFFCBF` (`collision.md` §3.14.4, both
    /// reports): `MISSILE_PS`, `ALIGNPATH_PS` and `PATHCLIPPED_PS` cleared, `GRAVITY_PS`
    /// kept. `missile_align` is this body's copy of `ALIGNPATH_PS` (MS1) and goes with it.
    fn clear_missile_state(&mut self) {
        self.state &= !(state_bits::MISSILE | state_bits::ALIGNPATH | state_bits::PATHCLIPPED);
        self.missile_align = false;
    }

    /// Item TOUCH2: the `play_default_script` calls since the owner last took them.
    pub fn take_default_script_plays(&mut self) -> u32 {
        std::mem::take(&mut self.default_script_plays)
    }

    /// Item TOUCH3: the OTHER objects the mirror's missile arm handed a
    /// `play_default_script` since the owner last took them (§3.15.5), oldest first.
    pub fn take_mirror_default_script_plays(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.mirror_default_script_plays)
    }

    /// **Item TOUCH1 — `CPhysicsObj::report_object_collision_end(id)`** (`collision.md`
    /// §3.7.1): the other resolved through `CObjectMaint::GetObjectA` (an id that no longer
    /// exists: nothing — the same resolver `report_collision_start` skips on); returns
    /// without reporting when the other carries `REPORT_COLLISIONS_AS_ENVIRONMENT_PS`;
    /// otherwise, gated on each side's own `REPORT_COLLISIONS_PS` and its weenie, slot
    /// `+0x58` (`DoCollisionEnd` = `ret 4`) once with the other's id, once on the other with
    /// mine.
    fn report_object_collision_end(
        &mut self,
        id: u32,
        resolve: &mut dyn FnMut(u32) -> Option<u32>,
    ) {
        let Some(other_state) = resolve(id) else {
            return;
        };
        if other_state & state_bits::REPORT_COLLISIONS_AS_ENVIRONMENT != 0 {
            return;
        }
        if self.state & state_bits::REPORT_COLLISIONS != 0 {
            self.collision_reports.push(CollisionReport::End {
                other: id,
                mirror: false,
            });
        }
        if other_state & state_bits::REPORT_COLLISIONS != 0 {
            self.collision_reports.push(CollisionReport::End {
                other: id,
                mirror: true,
            });
        }
    }

    /// **Item TOUCH1 — `set_hidden`'s step 4 on THIS body** (`world/portalspace.md` §8.1.2,
    /// §8.1.2a): `set_state` has stored the incoming `word`; the way IN clears
    /// `REPORT_COLLISIONS_PS` — calling `report_collision_end(force = 1)` first, and only
    /// if it was set (the `JZ` skips both) — and sets `IGNORE_COLLISIONS_PS`
    /// unconditionally; the way OUT clears `IGNORE_COLLISIONS_PS`, re-arms
    /// `REPORT_COLLISIONS_PS` only if it is still clear and, in that same arm only, calls
    /// `report_collision_start`. The bit writes are the directory's as well
    /// (`ac-inventory` `write_state`, the same formula); this body's word ends equal to it.
    pub fn set_hidden_collisions(
        &mut self,
        hidden: bool,
        word: u32,
        resolve: &mut dyn FnMut(u32) -> Option<u32>,
    ) {
        self.state = word;
        if hidden {
            if self.state & state_bits::REPORT_COLLISIONS != 0 {
                self.report_collision_end(true, resolve);
                self.state &= !state_bits::REPORT_COLLISIONS;
            }
            self.state |= state_bits::IGNORE_COLLISIONS;
        } else {
            self.state &= !state_bits::IGNORE_COLLISIONS;
            if self.state & state_bits::REPORT_COLLISIONS == 0 {
                self.state |= state_bits::REPORT_COLLISIONS;
                self.report_collision_start(resolve);
            }
        }
    }

    /// Item TOUCH1: the ids the collision table holds — what an owner resolves before a
    /// sweep it drives itself (`set_hidden`, `teleport_hook`, `exit_world`, `leave_world`).
    pub fn collision_table_ids(&self) -> Vec<u32> {
        self.collision_table
            .as_ref()
            .map_or_else(Vec::new, |t| t.keys().copied().collect())
    }

    /// Item TOUCH1: the reports since the owner last took them, oldest first.
    pub fn take_collision_reports(&mut self) -> Vec<CollisionReport> {
        std::mem::take(&mut self.collision_reports)
    }

    /// `CPhysicsObj::unstick_from_object` — one of §3.11.2(h)'s rows.
    pub fn unstick(&mut self, why: crate::sticky::Unstick) {
        if self.sticky.take().is_some() {
            self.unsticks.push(why);
        }
    }

    /// `get_sticky_object_id() != 0`.
    pub fn is_stuck(&self) -> bool {
        self.sticky.as_ref().is_some_and(|s| s.is_stuck())
    }

    /// Item HB1: the housing-barrier refusals recorded since the last call,
    /// oldest first — the caller's `PlayScript` list (`collision.md` §3.16.7).
    pub fn take_restriction_refusals(
        &mut self,
    ) -> Vec<crate::collide::transition::RestrictionRefusal> {
        std::mem::take(&mut self.restriction_refusals)
    }

    /// **Item PST1 — `CPhysicsObj::set_state(word)`** (`remote-objects.md` §3.1 step 3,
    /// §3.7; `collision.md` §3.1, §3.14.5): the ONE body every object's `PhysicsState`
    /// word reaches the body by — a creature's and the player's, the create's
    /// (`set_description`) and each `0xF74B` / re-create. It ASSIGNS the whole word (no
    /// set/clear delta). The word handed in is the directory's after ITS `set_state`
    /// (`ac-inventory` `write_state`: `set_hidden`'s own bit writes, `portalspace.md`
    /// §8.1.2 steps 1 and 4, already on it); the three edges' other reactions (lights,
    /// part NoDraw, the hide scripts and link flush) are the App's, at the word's arrival.
    pub fn set_state(&mut self, word: u32) {
        self.state = word;
    }

    /// **Item TP5 — a placement's transition** (`remote-objects.md` §3.2, A·R380 `[R722]`):
    /// `SetPosition` never calls `get_object_info` — the only body that copies the object's
    /// contact plane, last-known plane and sliding normal and sets `CONTACT_OI` /
    /// `ON_WALKABLE_OI` / `EDGE_SLIDE_OI` / `PATH_CLIPPED_OI` — and the STATIONARY seed is
    /// `transition`'s, so a placement reads of the object only its spheres, `m_scale` and
    /// `OBJECTINFO::init`'s fields: "a blip on a STANDING body probes exactly as a fresh
    /// create at the same spot does". Also §3.15.9 (c) 7's clears before every probe (FX3).
    pub fn placement_input(&self) -> TransitionInput {
        let mut input = self.transition_input();
        input.contact = false;
        input.on_walkable = false;
        input.edge_slide = false;
        input.path_clipped = false;
        input.contact_plane = None;
        input.last_known = None;
        input.sliding_normal = None;
        input.velocity = Vec3::ZERO;
        input.frames_stationary_fall = 0;
        input
    }

    /// What the transition machine needs to know about this object (§3.3's
    /// `OBJECTINFO` + the object's planes).
    pub fn transition_input(&self) -> TransitionInput {
        TransitionInput {
            mover: crate::collide::transition::Mover {
                missile: self.state & state_bits::MISSILE != 0,
                ethereal: self.state & state_bits::ETHEREAL != 0,
                id: self.id,
                weenie: self.weenie,
                monarch: self.monarch,
                bypass_move_restrictions: self.bypass_move_restrictions,
            },
            // `collision.md` §3.15.10 (a) / §3.10: the Setup's spheres, or the
            // one-radius `dummy_sphere` at scale 1.0 when there are none — the
            // substitution is the transition's, never the object's (item NS1).
            body: self.body.for_transition(),
            contact: self.contact(),
            on_walkable: self.on_walkable(),
            edge_slide: self.state & state_bits::EDGE_SLIDE != 0,
            reduced_edge_slide: self.sabotage_reduced_edge_slide,
            one_level_walk: self.sabotage_one_level_walk,
            keep_contact_when_leaving: self.sabotage_keep_contact_when_leaving,
            normal_at_candidate: self.sabotage_normal_at_candidate,
            ethereal_slides: self.sabotage_ethereal_slides,
            cap_footprint_probe: self.sabotage_cap_footprint,
            uncarried_normal: self.sabotage_uncarried_normal,
            insert: crate::collide::transition::Insert::Transitional,
            step_down: self.state & state_bits::MISSILE == 0,
            // §3.14.1/§3.14.3: `PATH_CLIPPED_OI` comes from `MISSILE_PS`, so the
            // sweep stops at the first hit (no slide, no step-up).
            path_clipped: self.state & state_bits::MISSILE != 0,
            gravity: self.state & state_bits::GRAVITY != 0,
            contact_plane: self.contact_plane,
            last_known: self.last_known_contact_plane,
            sliding_normal: self.sliding_normal,
            // `collision.md` §3.7.2 (2) (A·R230): `CPhysicsObj::transition`
            // seeds the counter from the STATIONARY bits — STUCK over STOP
            // over FALL: `0x40 → 3`, else `0x20 → 2`, else `0x10 → 1`, else
            // the 0 `CTransition::init` wrote. `FALL|STOP` seeds 2. The bits
            // stand across a boxed quantum (no `handle_all_collisions` ran),
            // which is what carries the count over the box; at 3 they are
            // cleared, so a floored body seeds 0 (item WS1 — until then the
            // object's stored counter was handed back, 3 included).
            frames_stationary_fall: if self.transient & transient::STATIONARY_STUCK != 0 {
                3
            } else if self.transient & transient::STATIONARY_STOP != 0 {
                2
            } else if self.transient & transient::STATIONARY_FALL != 0 {
                1
            } else {
                0
            },
            velocity: self.velocity,
            // Item HB1: `GetGlobalVelocity`'s answer for the barrier's refusal
            // record — the measured walk rate, read before this quantum's
            // transition rewrites it.
            // DERIVED: `ACCWeenieObject::GetGlobalVelocity`'s body is unstated
            // (`collision.md` §3.16.3 names only the vslot); §3.16.9's walker at
            // 4.0 m/s must read 4.0, which is `cached_velocity` here (the ballistic
            // `velocity` is 0 while walking) — the same read §3.3's `get_velocity`
            // takes (item OP1).
            global_velocity: self.cached_velocity,
        }
    }

    /// `CPhysicsObj::SetPositionInternal(CTransition)` (§3.7): adopt the transition —
    /// the position, the planes, the contact bits, the landing edges, and
    /// `handle_all_collisions`' velocity response.
    pub fn set_position_internal(
        &mut self,
        r: TransitionResult,
        land: &dyn Landscape,
    ) -> Result<(), PhysicsError> {
        let was_on_walkable = self.on_walkable();
        // `quantum.md` §3.6: the old CONTACT and ON_WALKABLE bits are saved first — they
        // become `handle_all_collisions`' two arguments (step 23).
        let was_contact = self.contact();
        self.position = r.position;
        // Item HB1: the barrier's refusals ride out with the verdict, one per
        // refused call — the caller plays each (§3.16.7 "how often").
        self.restriction_refusals
            .extend(r.restriction_refusals.iter().copied());
        if r.collided_env {
            self.env_collisions = self.env_collisions.saturating_add(1);
        }
        if let Some(id) = r.blocked_by_object {
            self.obj_collisions = self.obj_collisions.saturating_add(1);
            self.last_obj_collision = Some(id);
        }
        self.last_step = StepVerdict {
            blocked: r.blocked,
            collided_env: r.collided_env,
            blocked_by_object: r.blocked_by_object,
            blocked_at: r.blocked_at,
            blocked_by_static: r.blocked_by_static,
            hits_interior_cell: r.hits_interior_cell,
            refusal: r.refusal,
            slide: r.slide,
            sphere_slide: r.sphere_slide,
            touched: {
                let mut t = [0u32; 4];
                for (slot, id) in t.iter_mut().zip(r.touched.iter()) {
                    *slot = *id;
                }
                t
            },
            seat: r.seat,
            check_walkable_runs: r.check_walkable_runs,
            climb_probes: r.climb_probes,
            climb_lowered: r.climb_lowered,
            insert_attempts: r.insert_attempts,
            cell_walks: r.cell_walks,
            probe_walks: r.probe_walks,
            attempt_origins: {
                let mut a = [None; 3];
                for (slot, o) in a.iter_mut().zip(r.attempt_origins.iter()) {
                    *slot = Some(*o);
                }
                a
            },
        };
        self.last_cells = r.cells;
        self.steps_run = self.steps_run.saturating_add(1);
        self.contact_plane = r.contact_plane;
        self.last_known_contact_plane = r.last_known;
        self.sliding_normal = r.sliding_normal;

        // CONTACT, then the water bit, then ON_WALKABLE with its edge events.
        if r.contact_plane.is_some() {
            self.transient |= transient::CONTACT;
        } else {
            self.transient &= !transient::CONTACT;
        }
        if r.contact_plane.is_some_and(|c| c.is_water) {
            self.transient |= transient::WATER_CONTACT;
        } else {
            self.transient &= !transient::WATER_CONTACT;
        }
        self.calc_acceleration();
        let walkable_before = self.on_walkable();
        match r.contact_plane {
            None => self.set_on_walkable(false)?,
            Some(cp) => self.set_on_walkable(cp.plane.is_walkable())?,
        }
        if walkable_before != self.on_walkable() {
            // Step 22: the walkable EDGE — `HitGround` / `LeaveGround` fired.
            self.tr(22);
        }
        if r.sliding_normal.is_some() {
            self.transient |= transient::SLIDING;
        } else {
            self.transient &= !transient::SLIDING;
        }

        // Step 23: `handle_all_collisions` (§3.7): the collision reports, then the
        // velocity response.
        self.tr(23);
        self.handle_all_collisions(
            Collisions {
                collisions: &r.collisions,
                prev_contact: was_contact,
                frames_stationary_fall: r.frames_stationary_fall,
                kill_velocity: r.kill_velocity,
                collision_normal: r.collision_normal,
                was_on_walkable,
                collided_env: r.collided_env,
            },
            &mut |id| land.object_state(id),
        );
        Ok(())
    }

    /// **Item TP6 — a refused placement writes nothing** (`remote-objects.md` §3.2, A·R416):
    /// `SetPositionInternal`'s failure arm is `handle_all_collisions(collision_info, 0, 0)` and
    /// the error — no position, frame, cell, contact plane or CONTACT / ON_WALKABLE / SLIDING
    /// write; the body stays where it was. That call's effects: the probe's object hit tracked,
    /// an environment hit reported, the collision normal's bounce (or zero, INELASTIC) against
    /// no previous walkable state, and the stationary bits cleared (`frames_stationary_fall` 0).
    fn placement_refused(&mut self, r: &TransitionResult, land: &dyn Landscape) {
        if r.collided_env {
            self.env_collisions = self.env_collisions.saturating_add(1);
        }
        if let Some(id) = r.blocked_by_object {
            self.obj_collisions = self.obj_collisions.saturating_add(1);
            self.last_obj_collision = Some(id);
        }
        // `handle_all_collisions(collision_info, 0, 0)`: the probe's object hits tracked
        // (`INITIAL_PLACEMENT` records none — `collide_object[]` is empty for it).
        self.handle_all_collisions(
            Collisions {
                collisions: &r.collisions,
                prev_contact: false,
                frames_stationary_fall: 0,
                kill_velocity: r.kill_velocity,
                collision_normal: r.collision_normal,
                was_on_walkable: false,
                collided_env: r.collided_env,
            },
            &mut |id| land.object_state(id),
        );
    }

    /// **`CPhysicsObj::handle_all_collisions(collisions, prev_contact, prev_on_walkable)`**
    /// (§3.7; `quantum.md` §3.6 step 23), in retail's order: every `collide_object` through
    /// [`PhysicsObj::track_object_collision`]; `report_collision_end(0)` — the per-frame
    /// reap (item TOUCH1); then the latch's two arms (item TOUCH3, `collision.md` §3.14.4
    /// "The rule", A·R513): **latched** (before this call, or by the object loop's
    /// as-environment handoff) ⇒ `latch := ci.collided_with_environment ≠ 0` — the `+0x89`
    /// store, the latch's ONE reset — and nothing is reported, even on a landing edge;
    /// **un-latched** ⇒ `[hac.env_landing]` `+0x09D` — an environment hit, or a landing
    /// (`prev_on_walkable == 0` and `ON_WALKABLE` now) → [`PhysicsObj::report_environment_collision`]
    /// (item TOUCH2), which latches; then the velocity response and stationary bits over
    /// the transition's `frames_stationary_fall`, its velocity kill and collision normal,
    /// with `was_on_walkable` the walkable state before the call (the bounce gate).
    fn handle_all_collisions(
        &mut self,
        ci: Collisions<'_>,
        resolve: &mut dyn FnMut(u32) -> Option<u32>,
    ) {
        for other in ci.collisions {
            self.track_object_collision(*other, ci.prev_contact);
        }
        self.report_collision_end(false, resolve);
        if self.colliding_with_environment {
            self.colliding_with_environment = ci.collided_env;
        } else if ci.collided_env || (self.on_walkable() && !ci.was_on_walkable) {
            self.report_environment_collision(ci.prev_contact);
        }
        let Collisions {
            frames_stationary_fall,
            kill_velocity,
            collision_normal,
            was_on_walkable,
            ..
        } = ci;
        // `collision.md` §3.7.2 (2) (A·R230), `handle_all_collisions` reads the
        // counter ONCE: `≥ 2` ⇒ `v := 0`, and at 3 ALL three bits are cleared
        // (`&= ~0x70`) and the response is over; `< 2` ⇒ the bounce arm; then
        // the bits by OR — 0 ⇒ cleared, 1 ⇒ `|= FALL`, 2 ⇒ `|= STOP`. The
        // `|= STUCK` store is reachable only for a counter outside 0..3 — dead
        // (the old reading wrote 2 → FALL, 3 → STOP, else STUCK, and cleared
        // at 1; quantum.md §4.6 CORRECTED). The bits ACCUMULATE: two blocked
        // quanta carry `FALL|STOP`, and `transition` re-seeds the next
        // counter from them (item WS1).
        const STATIONARY_BITS: u32 =
            transient::STATIONARY_FALL | transient::STATIONARY_STOP | transient::STATIONARY_STUCK;
        if frames_stationary_fall >= 2 {
            self.velocity = Vec3::ZERO;
            if frames_stationary_fall == 3 {
                self.transient &= !STATIONARY_BITS;
                return;
            }
            self.transient |= transient::STATIONARY_STOP;
        } else {
            if frames_stationary_fall == 0 {
                self.transient &= !STATIONARY_BITS;
            } else {
                self.transient |= transient::STATIONARY_FALL;
            }
            if kill_velocity {
                self.velocity = Vec3::ZERO;
            }
            // The bounce gate (§3.7 as A·R215 corrects it, `[hac.bounce_gate]`):
            // suppressed only when the body WAS `ON_WALKABLE`, IS still, and
            // is not sledding — ordinary walking never bounces; a body that
            // was walkable and is no longer (stepped off an edge into a hit)
            // does. Until QM1 the `now` half was missing (§7.1 W6).
            let walking =
                was_on_walkable && self.on_walkable() && self.state & state_bits::SLEDDING == 0;
            if !walking {
                if let Some(n) = collision_normal {
                    if self.state & state_bits::INELASTIC != 0 {
                        self.velocity = Vec3::ZERO;
                    } else {
                        let d = self.velocity.dot(n);
                        if d < 0.0 {
                            self.velocity -= n * ((1.0 + self.elasticity) * d);
                        }
                    }
                }
            }
        }
    }

    /// Run one zero-offset transition: no motion, but the contact plane and the
    /// contact/walkable bits are re-established from the ground under the body. This
    /// is the ground evaluation `SetPosition` ends with (§3.10).
    pub fn settle(&mut self, land: &dyn Landscape) -> Result<(), PhysicsError> {
        let here = self.position;
        let input = self.transition_input();
        if let Some(r) = crate::collide::transition::transition(&input, &here, &here, land) {
            self.set_position_internal(r, land)?;
        }
        Ok(())
    }

    /// `SetPosition`'s outdoor placement (§3.10), in the form the client needs to put a
    /// body on the ground: drop the origin onto the terrain surface (the standing law)
    /// and evaluate the contact there.
    pub fn place_on_ground(&mut self, land: &dyn Landscape) -> Result<(), PhysicsError> {
        let ground = land
            .ground_z(&self.position)
            .ok_or(PhysicsError::NoGround {
                cell: self.position.objcell.raw(),
            })?;
        self.position.frame.origin.z = ground + self.body.standing_offset();
        self.velocity = Vec3::ZERO;
        self.transient |= transient::CONTACT | transient::ON_WALKABLE;
        self.settle(land)
    }

    /// `CPhysicsObj::update_object(cur_time)` (`frame.md` §3.4): chunk the object's own
    /// elapsed time into fixed 0.2 s steps and run them.
    ///
    /// `quanta_scratch` is threaded through so a stepping loop allocates nothing.
    pub fn update_object(
        &mut self,
        cur_time: f64,
        quanta_scratch: &mut Vec<f64>,
    ) -> Result<StepReport, PhysicsError> {
        self.update_object_with(cur_time, quanta_scratch, None, |_, _, _| Ok(()))
    }

    /// [`PhysicsObj::update_object`] with the manager hook `UpdateObjectInternal` runs
    /// after each step's frame change (§3.6): `(object, phys_now, quantum)`, and the
    /// collision surface each step is transitioned over (`None` = motion only).
    ///
    /// **Item QM1 — the order per quantum is `physics/quantum.md` §3's:** the
    /// candidate and its adoption (steps 5–23), then `after_step` — step 26,
    /// `MovementManager::UseTime` = the MoveTo manager and nothing else (the
    /// motion interpreter has no per-quantum tick, §7.2 A6) — then the drain,
    /// the interpolation manager's `UseTime` and the sticky manager's LAST
    /// (steps 27–29). The ladder is `frame.md` §3.4's (step 4); the sticky
    /// expiry reads `cur_time`, the WALL clock.
    pub fn update_object_with<F>(
        &mut self,
        cur_time: f64,
        quanta_scratch: &mut Vec<f64>,
        land: Option<&dyn Landscape>,
        mut after_step: F,
    ) -> Result<StepReport, PhysicsError>
    where
        F: FnMut(&mut PhysicsObj, f64, f64) -> Result<(), PhysicsError>,
    {
        if !self.is_active() {
            self.stepper.update_time = cur_time;
            self.stepper.phys_now = cur_time;
            return Ok(StepReport {
                outcome: StepOutcome::Skipped,
                steps: 0,
                simulated: 0.0,
                airborne: !self.on_walkable(),
            });
        }
        self.tr(4);
        let outcome = self.stepper.plan(cur_time, quanta_scratch);
        let mut simulated = 0.0;
        let mut steps = 0usize;
        if outcome == StepOutcome::Stepped {
            // `phys_now` walks the chunks: code inside a step sees the simulated
            // instant of *that* step, not the wall clock (`frame.md` §3.4).
            // (`update_time` has already advanced by exactly the simulated total; a
            // dropped remainder means that is *not* `cur_time`.)
            let mut phys_now = self.stepper.update_time - quanta_scratch.iter().sum::<f64>();
            for &q in quanta_scratch.iter() {
                phys_now += q;
                self.stepper.phys_now = phys_now;
                self.update_object_internal(q as f32, land)?;
                after_step(self, phys_now, q)?;
                self.managers_use_time(q as f32, land, cur_time);
                simulated += q;
                steps += 1;
            }
        }
        Ok(StepReport {
            outcome,
            steps,
            simulated,
            airborne: !self.on_walkable(),
        })
    }
}

/// What one `update_object` did — the harness needs the distinction between "nothing
/// elapsed", "the gap was discarded" and "n steps ran".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StepReport {
    pub outcome: StepOutcome,
    pub steps: usize,
    /// Seconds actually simulated (≤ the elapsed delta; the remainder carries).
    pub simulated: f64,
    /// True while the object is off the ground — its translation is ballistic, which a
    /// step run **without** a landscape does not integrate.
    pub airborne: bool,
}

/// `CMotionInterp::set_hold_run` (§3.1): `(run != 0) + HoldKey_None`.
pub fn hold_key_for_run(run: bool) -> HoldKey {
    if run {
        HoldKey::Run
    } else {
        HoldKey::None
    }
}

/// `CTransition::find_placement_pos`'s rings (§3.15.9(c) 7) for a body whose
/// first sphere has radius `r0`: `(ring k, radius, headings)`, ring 1 (the
/// first ring, a full step out) first; ring 0 — the spot itself — is the
/// caller's.
pub fn placement_spiral(r0: f32) -> Vec<(u32, f32, u32)> {
    let (r, span) = if r0 < 0.125 {
        (r0, 2.0f32)
    } else if r0 < 0.48 {
        (0.48f32, 4.0f32)
    } else {
        (r0, 4.0f32)
    };
    let rings = (span / (crate::collide::consts::TRANSITIONAL_PERCENT_OF_RADIUS * r)).ceil() as u32;
    let step = span / rings as f32;
    (1..=rings)
        .map(|k| {
            let headings = 2 * ((k as f32 * (step / r) * std::f32::consts::PI).ceil() as u32);
            (k, k as f32 * step, headings)
        })
        .collect()
}

/// `CPhysicsObj::GetAutonomyBlipDistance` (`movement.md` §3.11, A·R204): a
/// four-constant table over two tests — POINTER identity with the local
/// player's own object, then the cell's low word (`< 0x100` is outdoors).
/// The distance a received position may be from the interpolation queue's
/// newest destination before the object is blipped (`SetPositionSimple`).
pub fn autonomy_blip_distance(is_player_object: bool, objcell_id: u32) -> f32 {
    let outdoors = objcell_id & 0xFFFF < 0x100;
    match (is_player_object, outdoors) {
        (_, true) => 100.0,
        (true, false) => 25.0,
        (false, false) => 20.0,
    }
}

/// `CPhysicsObj::GetStartConstraintDistance` — the same table's sibling
/// (`movement.md` §3.11): {10, 5, 10, 5} m.
pub fn start_constraint_distance(is_player_object: bool, objcell_id: u32) -> f32 {
    let _ = is_player_object;
    if objcell_id & 0xFFFF < 0x100 {
        10.0
    } else {
        5.0
    }
}

/// `CPhysicsObj::GetMaxConstraintDistance` — {50, 20, 50, 20} m.
pub fn max_constraint_distance(is_player_object: bool, objcell_id: u32) -> f32 {
    let _ = is_player_object;
    if objcell_id & 0xFFFF < 0x100 {
        50.0
    } else {
        20.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::frame::quat_for_heading;
    use ac_types::LandcellId;

    fn at(cell: u32, x: f32, y: f32, heading: f32) -> Position {
        Position::new(
            LandcellId(cell),
            Frame::new(Vec3::new(x, y, 0.0), quat_for_heading(heading)).unwrap(),
        )
    }

    fn runner(heading: f32, run_rate: f32) -> PhysicsObj {
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, heading), 0.0);
        o.run_rate = run_rate;
        o.set_raw_state(RawMotionState {
            current_holdkey: HoldKey::Run,
            forward_command: command::WALK_FORWARD,
            ..Default::default()
        })
        .unwrap();
        o
    }

    /// **`is_standing_still` is FOUR EXACT tests (`movement.md` §3.7, A·R81).**
    /// Forward **exactly** `Ready` (0x41000003); sidestep **exactly** 0; turn
    /// **exactly** 0; plus `CONTACT` and `ON_WALKABLE`. The spec is explicit that the
    /// two values are not interchangeable: *"a forward slot holding 0, or a sidestep
    /// or turn slot holding `Ready`, is not standing still."*
    ///
    /// This read `0 || Ready` in all three slots, which is strictly wider — so it
    /// armed a standing long jump out of states retail refuses one from. **That is
    /// what a charged jump reads**, so it is a jump-feel change and not only a
    /// predicate tidy-up.
    #[test]
    fn is_standing_still_is_four_exact_tests() {
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, 0.0), 0.0);
        o.transient |= transient::CONTACT | transient::ON_WALKABLE;

        // The one state that qualifies.
        o.interpreted.forward_command = command::READY;
        o.interpreted.sidestep_command = 0;
        o.interpreted.turn_command = 0;
        assert!(o.is_standing_still(), "Ready / 0 / 0 on walkable ground");

        // **A forward slot holding 0 is NOT standing still** — the old reading said
        // it was, and 0 is what a freshly seeded state carries.
        o.interpreted.forward_command = 0;
        assert!(!o.is_standing_still(), "forward 0 is not Ready");
        o.interpreted.forward_command = command::READY;

        // **A sidestep or turn slot holding Ready is NOT standing still** — the same
        // reading in the other direction, and the arm that let a turning character
        // charge a long jump.
        o.interpreted.sidestep_command = command::READY;
        assert!(!o.is_standing_still(), "sidestep Ready is not 0");
        o.interpreted.sidestep_command = 0;
        o.interpreted.turn_command = command::READY;
        assert!(!o.is_standing_still(), "turn Ready is not 0");
        o.interpreted.turn_command = 0;
        assert!(o.is_standing_still());

        // Both ground bits are required, and neither alone is enough.
        o.transient &= !transient::ON_WALKABLE;
        assert!(!o.is_standing_still(), "CONTACT without ON_WALKABLE");
        o.transient |= transient::ON_WALKABLE;
        o.transient &= !transient::CONTACT;
        assert!(!o.is_standing_still(), "ON_WALKABLE without CONTACT");
    }

    #[test]
    fn a_run_north_moves_four_run_rate_metres_per_second() {
        let mut o = runner(0.0, 2.0);
        let mut q = Vec::new();
        let r = o.update_object(1.0, &mut q).unwrap();
        assert_eq!(r.steps, 5, "1.0 s = five 0.2 s chunks");
        // 4.0 m/s × run_rate 2.0 × 1.0 s = 8 m north.
        assert!(
            (o.position.origin().y - 104.0).abs() < 1e-3,
            "{:?}",
            o.position
        );
        assert!((o.position.origin().x - 96.0).abs() < 1e-4);
    }

    /// `movement.md` §3.5 (A·R153), the invariant: the local player's rate is
    /// asked for at each movement (re)application and at no other time — no
    /// quality, enchantment or vitae handler is on that chain — so a buff landing
    /// mid-run moves the speed at the next re-apply, not on the tick.
    #[test]
    fn a_rate_change_mid_run_moves_the_speed_only_at_the_next_re_apply() {
        let mut o = runner(0.0, 1.0);
        o.weenie_run_rate = Some(2.0);
        let raw = o.raw.clone();
        o.set_raw_state(raw).unwrap();
        assert_eq!(
            o.interpreted.forward_speed, 2.0,
            "the weenie's answer, not my_run_rate"
        );
        // `update_object` takes the clock's time, not a delta.
        let mut q = Vec::new();
        o.update_object(0.4, &mut q).unwrap();
        // The buff lands between two ticks.
        o.weenie_run_rate = Some(2.647796);
        let y0 = o.position.origin().y;
        o.update_object(1.4, &mut q).unwrap();
        assert_eq!(o.interpreted.forward_speed, 2.0, "no re-apply, no change");
        assert!(
            (o.position.origin().y - y0 - 8.0).abs() < 1e-3,
            "still 4 × 2.0 m/s: {}",
            o.position.origin().y - y0
        );
        // A motion command re-applies the movement, and the rate is asked again.
        let raw = o.raw.clone();
        o.set_raw_state(raw).unwrap();
        assert!((o.interpreted.forward_speed - 2.647796).abs() < 1e-6);
        let y1 = o.position.origin().y;
        o.update_object(2.4, &mut q).unwrap();
        assert!(
            (o.position.origin().y - y1 - 4.0 * 2.647796).abs() < 1e-3,
            "{}",
            o.position.origin().y - y1
        );
        // With no weenie answer the object's own `my_run_rate` is asked — and
        // that is no longer the seeded 1.0: `movement.md` §3.11.3 (a) 2 (A·R338,
        // §3.4's writer list) has `apply_interpreted_movement` copy the
        // interpreted `forward_speed` into `my_run_rate` whenever the interpreted
        // forward is `RunForward`, so it "holds the LAST run's `forward_speed`" —
        // the re-apply above ran at 2.647796.
        assert_eq!(o.interpreted.forward_command, command::RUN_FORWARD);
        o.weenie_run_rate = None;
        assert_eq!(o.inq_run_rate(), o.interpreted.forward_speed);
        assert!((o.inq_run_rate() - 2.647796).abs() < 1e-6);
    }

    #[test]
    fn heading_east_moves_along_x() {
        let mut o = runner(90.0, 1.0);
        let mut q = Vec::new();
        o.update_object(1.0, &mut q).unwrap();
        assert!(
            (o.position.origin().x - 100.0).abs() < 1e-3,
            "{:?}",
            o.position
        );
        assert!((o.position.origin().y - 96.0).abs() < 1e-3);
    }

    #[test]
    fn crossing_a_cell_boundary_renumbers_the_cell() {
        let mut o = runner(90.0, 2.0);
        let start = o.position.objcell.raw();
        let mut q = Vec::new();
        // In one-second updates: a single 4 s delta would exceed HUGE_QUANTUM and be
        // discarded whole (frame.md §3.4).
        for t in 1..=4 {
            o.update_object(t as f64, &mut q).unwrap();
        } // 4 s at 8 m/s = 32 m east = one cell boundary + 8 m
        assert_ne!(o.position.objcell.raw(), start);
        assert_eq!(o.position.objcell.raw() >> 16, start >> 16, "same block");
        assert!((o.position.origin().x - 128.0).abs() < 1e-2);
    }

    #[test]
    fn a_turn_rotates_without_translating() {
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, 0.0), 0.0);
        o.set_raw_state(RawMotionState {
            turn_command: command::TURN_RIGHT,
            ..Default::default()
        })
        .unwrap();
        let mut q = Vec::new();
        o.update_object(1.0, &mut q).unwrap();
        assert!((o.position.origin() - Vec3::new(96.0, 96.0, 0.0)).length() < 1e-4);
        // −1.5 rad/s for 1 s = 85.94° clockwise.
        let h = o.position.frame.heading();
        assert!((h - 1.5f32.to_degrees()).abs() < 0.2, "heading {h}");
    }

    #[test]
    fn an_airborne_object_does_not_translate_by_animation() {
        let mut o = runner(0.0, 2.0);
        o.set_on_walkable(false).unwrap();
        let before = o.position.origin();
        let mut q = Vec::new();
        let r = o.update_object(1.0, &mut q).unwrap();
        assert!(r.airborne);
        assert_eq!(o.position.origin(), before);
    }

    /// Item JUMP2 — `movement.md` §3.4 (A·R496): the airborne `Falling` is PLAYED, never
    /// stored. The interpreted forward keeps the raw-derived command (a held-run
    /// `WalkForward` → `RunForward` × run rate), so a landing re-issues IT; the body
    /// itself gets no root motion while airborne (`quantum.md` §3.3 step 9).
    #[test]
    fn without_contact_falling_is_played_and_the_raw_derived_forward_is_stored() {
        let mut o = runner(0.0, 2.0);
        o.transient &= !transient::ON_WALKABLE;
        o.apply_raw().unwrap();
        assert_eq!(o.interpreted.forward_command, command::RUN_FORWARD);
        assert_eq!(o.interpreted.forward_speed, 2.0);
        let before = o.position.origin();
        let mut q = Vec::new();
        let r = o.update_object(1.0, &mut q).unwrap();
        assert!(r.airborne);
        assert_eq!(o.position.origin(), before);
    }

    #[test]
    fn jump_takes_off_at_the_state_velocity_with_the_v_z_law() {
        let mut o = runner(0.0, 2.0);
        let v = o
            .jump(1.0, Some(0.0), 0.0)
            .expect("standing: the jump is allowed");
        // Horizontal: the 3.12-constant law (running → 4·run_rate = 8, capped at 8).
        assert!((v.y - 8.0).abs() < 1e-3, "{v:?}");
        assert!((v.z - 2.6192).abs() < 1e-3, "{v:?}");
        assert!(!o.on_walkable());
    }

    #[test]
    fn a_charged_directional_jump_does_not_move_until_it_is_released() {
        // The retail input, as a test: hold jump from a standstill (the power bar
        // fills), *then* press forward. Nothing moves while charging — §3.4's
        // "mutate the interpreted state without touching physics" — and the direction
        // is spent all at once on release. This is why a standstill jump in the
        // captures takes off at 3.1200 m/s with no walk having been visible on the
        // wire: §3.9 also suppresses the MoveToState send while standing still, so
        // the press that produced the velocity leaves no trace.
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, 0.0), 0.0);
        o.run_rate = 2.0;
        assert!(
            o.charge_jump(0.0).expect("the charge is allowed"),
            "a standstill charge is a standing long jump"
        );

        // Press forward mid-charge.
        o.set_raw_state(RawMotionState {
            forward_command: command::WALK_FORWARD,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            o.interpreted.forward_command,
            command::WALK_FORWARD,
            "the interpreted state must record the direction"
        );
        assert_eq!(
            o.sequence.velocity,
            Vec3::ZERO,
            "...but physics must not move while the charge is held"
        );

        let before = o.position.origin();
        let mut q = Vec::new();
        for t in 1..=2 {
            o.update_object(t as f64 * 0.5, &mut q).unwrap();
        }
        assert_eq!(
            o.position.origin(),
            before,
            "a charging jumper stands still"
        );

        // Release: the charge is spent on the direction that was pressed.
        let v = o
            .jump(1.0, Some(0.0), 0.0)
            .expect("standing: the jump is allowed");
        assert!((v.y - 3.12).abs() < 1e-4, "takeoff {v:?}");
        assert!(!o.standing_longjump, "the charge is spent");
        assert!(!o.on_walkable());
    }

    /// A **prediction**, not a witnessed fact — pinned so it is falsifiable.
    ///
    /// Charging from a standstill with the Run key already held and then pressing
    /// forward is the one input combination no captured jump exercises. The spec's own
    /// machinery answers it anyway: `apply_raw_movement` runs `adjust_motion` /
    /// `apply_run_to_command` (§3.4) *before* the freeze suppresses translation, so the
    /// interpreted forward becomes `RunForward` at `run_rate`, and the takeoff reads
    /// that state — `4 · run_rate`, not 3.12. Nothing here guesses; this is what the two
    /// implemented rules compose to.
    ///
    /// If C4.3's live run against ACE disagrees, this test is the thing to revisit
    /// (and `client/BACKLOG.md` carries the same note).
    #[test]
    fn a_run_held_standing_charge_is_predicted_to_launch_at_the_run_speed() {
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, 0.0), 0.0);
        o.run_rate = 3.05905; // a rate measured from a captured running jump
        assert!(
            o.charge_jump(0.0).expect("the charge is allowed"),
            "standing: the freeze applies"
        );
        o.set_raw_state(RawMotionState {
            current_holdkey: HoldKey::Run,
            forward_command: command::WALK_FORWARD,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(o.interpreted.forward_command, command::RUN_FORWARD);
        assert_eq!(
            o.sequence.velocity,
            Vec3::ZERO,
            "still frozen while charging"
        );
        let v = o
            .jump(1.0, Some(0.0), 0.0)
            .expect("standing: the jump is allowed");
        assert!((v.y - 12.2362).abs() < 1e-3, "takeoff {v:?}");
    }

    #[test]
    fn a_standstill_jump_with_no_direction_pressed_takes_off_flat() {
        // The other half of the captured pair: charge, press nothing, release.
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, 0.0), 0.0);
        o.run_rate = 2.0;
        assert!(o.charge_jump(0.0).expect("the charge is allowed"));
        let v = o
            .jump(1.0, Some(0.0), 0.0)
            .expect("standing: the jump is allowed");
        assert_eq!(
            (v.x, v.y),
            (0.0, 0.0),
            "no direction, no horizontal velocity"
        );
        assert!(v.z > 2.0);
    }

    #[test]
    fn a_moving_jump_is_not_a_standing_long_jump() {
        // The taxonomy is binary: either the charge began from a standstill (the freeze)
        // or it began while moving, in which case locomotion is untouched — you keep
        // running while the bar fills, and can tap for a hop or hold for a full charge.
        // There is no third state in which a held Run key fails to move the character.
        let mut o = runner(0.0, 2.0);
        assert!(
            !o.charge_jump(0.0).expect("the charge is allowed"),
            "already running: no charge freeze"
        );
        // DG3e: a running body's forward rate is `pos_frame_rate` (the six-float
        // `velocity` is the sidestep-only term), and the charge did NOT freeze it.
        assert_eq!(
            o.sequence.pos_frame_rate.y, 8.0,
            "and locomotion keeps running"
        );
        let mut q = Vec::new();
        o.update_object(1.0, &mut q).unwrap();
        assert!(
            (o.position.origin().y - 104.0).abs() < 1e-3,
            "a running charge must not stop the run: {:?}",
            o.position
        );
    }

    #[test]
    fn the_charge_freeze_holds_indefinitely_and_only_blocks_movement_keys() {
        // Two properties of the standing charge, both observable in play: it is held
        // for as long as the jump key is down — there is no timeout or auto-release —
        // and what it blocks is *movement*. Turning is not frozen (§3.4 freezes the
        // forward and sidestep slots only), which is what lets a charged jump be aimed
        // before it is released.
        let mut o = PhysicsObj::standing(at(0x0102_0001, 96.0, 96.0, 0.0), 0.0);
        o.run_rate = 2.0;
        assert!(o.charge_jump(0.0).expect("the charge is allowed"));

        // Press forward and turn, both while charging.
        o.set_raw_state(RawMotionState {
            forward_command: command::WALK_FORWARD,
            turn_command: command::TURN_RIGHT,
            ..Default::default()
        })
        .unwrap();

        let origin = o.position.origin();
        let mut q = Vec::new();
        let mut t = 0.0;
        for _ in 0..100 {
            t += 0.1;
            o.update_object(t, &mut q).unwrap();
        }
        assert!(o.standing_longjump, "10 s later the charge is still held");
        assert_eq!(o.position.origin(), origin, "movement stayed blocked");
        assert!(
            o.position.frame.heading() > 1.0,
            "but the jumper could still turn to aim: heading {}",
            o.position.frame.heading()
        );

        // And the direction pressed 10 s ago is still what it launches with.
        let v = o
            .jump(1.0, Some(0.0), 0.0)
            .expect("standing: the jump is allowed");
        assert!((v.y - 3.12).abs() < 1e-4, "takeoff {v:?}");
    }

    #[test]
    fn the_same_inputs_produce_a_bit_identical_track() {
        // Determinism is a property this crate must be able to promise: the parity
        // harness replays captures and the sim must not wander between runs.
        let track = |()| {
            let mut o = runner(37.0, 2.3);
            let mut q = Vec::new();
            let mut out = Vec::new();
            let mut t = 0.0;
            for _ in 0..200 {
                t += 1.0 / 60.0;
                o.update_object(t, &mut q).unwrap();
                out.push((
                    o.position.objcell.raw(),
                    o.position.origin().to_array().map(f32::to_bits),
                    o.position.frame.quat().to_array().map(f32::to_bits),
                ));
            }
            out
        };
        assert_eq!(track(()), track(()));
    }
}

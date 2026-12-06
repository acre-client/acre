//! The transition machine: `CTransition` / `SPHEREPATH` / `OBJECTINFO` /
//! `COLLISIONINFO` (`specs/physics/collision.md` §3.3–§3.8).
//!
//! [`transition`] takes the old position, the candidate the integrator produced, and
//! the landscape, and answers: **where does the body actually end up, and what is it
//! standing on?** It walks the offset in sphere-radius-sized steps, inserts the body's
//! spheres into every touched cell, and lets each cell contribute collisions through
//! the contact law ([`Transition::validate_walkable`]) and the statics dispatch.
//!
//! # Reading order
//!
//! * [`Transition::run`] — `find_transitional_position`, the step loop (§3.4).
//! * [`Transition::adjust_offset`] — projecting the wanted offset onto the contact
//!   plane / sliding normal before it is applied (§3.4).
//! * [`Transition::transitional_insert`] — one candidate test: the cell walk, then the
//!   **ground seek** that makes walking downhill snap to the slope (§3.4).
//! * [`Transition::validate_walkable`] — the contact law itself (§3.5). This is the
//!   function the standing law comes out of.
//! * [`Transition::step_down`] — the ground-seek probe and its `walk_interp` budget
//!   (§3.6).
//! * [`Transition::validate_transition`] — adopt or reject a step; a blocked step is
//!   **not** a failed transition, the body just stays put (§3.7/§4).
//!
//! # Where this reads more into the spec than the spec says
//!
//! One place, marked DERIVED in the code (the penetrating-too-steep fallthrough
//! used to be the first: §3.5's `else` branch named no state and this read it as
//! blocked; A·R533's PRECISION paragraph states it — OK, no plane, no push, the
//! ground seek + `edge_slide` decide the step — and item SLOPE1 built that):
//!
//! 1. **`edge_slide` blocks rather than skirts.** `precipice_slide` needs the BSP
//!    walkable slot, which is §5's, and `cliff_slide`'s sign choice is unwitnessed;
//!    both change *where along a rim* a body ends up, not whether it falls, so the
//!    conservative outcome (the step is blocked; the body stops at the rim) is taken
//!    and the slide family is left to the follow-up.
//!
//! **The stationary-fall ladder used to be the third, and A·R81 settled it against
//! this reading.** It bumped only on a *blocked* step here, on the argument that a
//! literal §3.7 would ground every walking object; §3.7 now states the rule and it is
//! neither: the ladder counts a validation that **did not land** — a blocked step
//! without the `redo` re-promotion, **or an OK step whose check position equals the
//! current one** — and is reset by one that did. A walking object is never grounded
//! by it because its OK steps MOVE. The floor also lands on the **third** count, not
//! the second, which is what keeps `handle_all_collisions`' `≥ 2` velocity kill one
//! validation ahead of it.

use glam::{Quat, Vec3};

use ac_types::frame::Frame;
use ac_types::position::{get_block_offset, is_outdoor_cell, Position};
use ac_types::LandcellId;

use super::bsp;
use super::{
    consts, Body, Landscape, NPolyWalk, Plane, PlaneWalk, ShadowObj, Shape, Sphere, StaticObj,
    F_EPSILON,
};

/// `TransitionState` (§3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionState {
    Ok,
    Collided,
    Adjusted,
    Slid,
}
use TransitionState::*;

/// **Which body refused a step** — reported, never stored on the object as
/// state and never read by a rule.
///
/// `collided_env` and `blocked_by_object` already name two of the reasons a
/// sweep can stop; this names the rest, for the same stated purpose (§4: *"the
/// caller detects blockage by the distance actually travelled, but this makes
/// the reason legible"*). Item C1: a body standing on a building's raised floor
/// could not move in any direction and every one of the existing reasons was
/// clear, so "blocked" was the only word available for four different events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// §3.4.1's `adjust_offset` returned `(0,0,0)` — no offset survived the
    /// plane/slide projections and the body is pressed into what it stands on.
    /// Its fourth arm (a contact plane AND a live slide whose cross product is
    /// degenerate) is the one that can zero a horizontal command outright.
    NoOffsetSurvives,
    /// §3.6's `edge_slide`: a standing, edge-sliding body found no ground under
    /// the step and is stopped at the rim.
    EdgeSlide,
    /// §3.9/§3.12: a wall, a building, or a cell's own physics BSP —
    /// `COLLISIONINFO::collided_with_environment`.
    Environment,
    /// §3.13 row 3: a dynamic object rejected the step.
    Object,
    /// §3.16.3 (item HB1): a touched cell's `check_entry_restrictions` refused
    /// the player — the housing barrier, or a house object the client does not
    /// hold.
    Restriction,
    /// A non-OK state reached `validate_transition` with none of the above
    /// recorded. Not a diagnosis — a gap, and a row that prints it is asking
    /// for one.
    Unnamed,
}

/// **What `edge_slide` did** — reported beside [`Refusal`], never read by a
/// rule (item C1b). The `alcove-crossing` row compares it with §6.2's worked
/// example to the digit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlideReport {
    /// §3.6.1's arm, 1–5.
    pub arm: u8,
    /// `find_crossed_edge`'s edge index and its normal rotated to world, after
    /// the sign rule — `precipice_slide`'s hand-off to `slide_sphere`.
    pub crossed_edge: Option<(usize, Vec3)>,
    /// What `slide_sphere` (or `cliff_slide`) added to the check position.
    pub offset: Vec3,
    /// The state `edge_slide` wrote.
    pub state: TransitionState,
}

/// One `slide_sphere` of the step (item CO3): WHICH centre the normal was the
/// radial of, the normal, and the projection the terminal kept. `collision.md`
/// §3.9.1: the centre is `global_curr_center[index]` — the body's resting
/// centre when the quantum began — never the penetrating check candidate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SphereSlide {
    /// `global_curr_center[index]` — where the body stands, in the check
    /// position's block frame; the slid candidate is `curr + proj`.
    pub curr: Vec3,
    /// The centre the normal was taken at (`curr`, or the check candidate's
    /// sphere under the sabotage), in the check position's block frame.
    pub centre: Vec3,
    /// `true` when that centre was the CHECK candidate's (the pre-CO3 reading;
    /// the `parity slide-normal` sabotage), `false` for `global_curr_center`.
    pub at_candidate: bool,
    /// The path sphere's index (0, or 1 on §3.9.1's second-sphere arm).
    pub index: usize,
    /// The normal handed to the terminal (normalised).
    pub normal: Vec3,
    /// §3.6.1's `proj` — the part of the motion the slide kept.
    pub proj: Vec3,
    /// §3.9.1's arm the slide came from: 1 = step 7, the dz test refused the
    /// climb; 2 = step 8, `step_up` failed and `step_up_slide` ran the
    /// terminal; 3 = step 4's second-sphere hit.
    pub arm: u8,
}

/// One `step_sphere_down` seat of the step (item CO6, `collision.md` §3.9.2):
/// which body ran, what it read off the CHECK candidate, and what it did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeatReport {
    /// 1 = `CCylSphere::step_sphere_down`, 2 = `CSphere::step_sphere_down`,
    /// 3 = CO1's cap-footprint probe (the `cap_footprint_probe` sabotage).
    pub body: u8,
    /// The candidate sphere 0's XY distance from the target's axis / centre.
    pub radial: f32,
    /// §3.9.2's gate radius `radsum` (the cylinder's `r − ε + sphere.radius`;
    /// the sphere's `r_t + r_s − ε`).
    pub radsum: f32,
    /// `step_down_amt · walk_interp` — the budget scale, a denominator.
    pub scale: f32,
    /// The lift the body asked for (`climb` / `chord − disp.z`).
    pub lift: f32,
    /// `walk_interp` after the seat (or the value that was refused).
    pub walk_interp: f32,
    /// The contact plane's normal.
    pub normal: Vec3,
    pub is_water: bool,
    /// 1 = seated (ADJUSTED), 2 = the sphere's too-steep exit (OK, no plane),
    /// 3 = the budget refused it (COLLIDED), 4 = the gate missed (OK).
    pub outcome: u8,
}

/// `SPHEREPATH::insert_type` (item CO5, `collision.md` §3.15.9(c) 6–7):
/// the ordinary transitional insert; `INITIAL_PLACEMENT_INSERT`, which skips
/// the WHOLE object walk (§3.15.1 — environment only); and `PLACEMENT_INSERT`,
/// under which the sphere / cylsphere family answers a plain overlap
/// (§3.15.4's first dispatch row) and a hit is `COLLIDED`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Insert {
    #[default]
    Transitional,
    InitialPlacement,
    Placement,
}

/// The MOVER's identity for §3.15's walk: its own id (the third skip) and its
/// weenie (`OBJECTINFO::init`'s four bits — `IS_IMPENETRABLE`, `IS_PLAYER`,
/// `IS_PK`, `IS_PKLITE`, §3.15.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mover {
    pub id: u32,
    pub weenie: super::Weenie,
    /// The mover's `MISSILE_PS` — `OBJECTINFO::missile_ignore`'s second test
    /// (`collision.md` §3.14.3, item MS2).
    pub missile: bool,
    /// `object_info.ethereal := state & ETHEREAL_PS` (`OBJECTINFO::init`,
    /// `collision.md` §3.15.3; item RC2): §3.15.2 row 3's mover half — every
    /// NON-`STATIC_PS` object passes (recorded); the environment (cells,
    /// terrain, the statics) still collides (`remote-objects.md` §3.7).
    pub ethereal: bool,
    /// The mover weenie's PWD `_monarch` (`+0x128`; create field 29 or
    /// UpdateInstanceID 26) — what `CanMoveInto` hands `IsAllowedIn` as the
    /// mover's monarch (`collision.md` §3.16.2–§3.16.3, item HB1). 0 for none.
    pub monarch: u32,
    /// `ACCWeenieObject::CanBypassMoveRestrictions()` — `_bitfield & BF_ADMIN
    /// (0x100000)` AND `_bitfield & BF_IMMUNE_CELL_RESTRICTIONS (0x400000)`
    /// (§3.16.3 step 3): an admin with the immune flag walks through every
    /// barrier.
    pub bypass_move_restrictions: bool,
}

/// **One refused `check_entry_restrictions` call** (`collision.md` §3.16.3
/// step 6 → §3.16.7, item HB1): the house that refused the player and its
/// `_pscript`, with the mover's speed at that moment — the caller (which owns
/// the DAT, the option and the script queue) turns it into ONE `PlayScript`.
/// Recorded per refused call, per step, per touched restricted cell, exactly as
/// often as retail plays it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RestrictionRefusal {
    /// The cell's `restriction_obj` — the house object's IID.
    pub house: u32,
    /// The house weenie's `_pscript` (0 = `PS_Invalid`, plays nothing).
    pub pscript: u16,
    /// `|GetGlobalVelocity|` at the refusal — the input's `global_velocity`.
    pub speed: f32,
    /// True for §3.16.3 step 5's arm: the client holds no such object (or one
    /// without a weenie), so the refusal came BEFORE `CanMoveInto` and plays
    /// nothing; `pscript` is 0 then.
    pub unknown_house: bool,
}

/// `OBJECTINFO::targetID` (`+0x1C`) — `CTransition::CTransition` and `CTransition::init`
/// store 0 and nothing else writes it (`collision.md` §3.14.3, A·R279).
pub const MISSILE_TARGET_ID: u32 = 0;

/// What the object hands the machine (`OBJECTINFO` + the object's planes, §3.3).
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionInput {
    pub mover: Mover,
    /// The object's body ALREADY scaled by `m_scale` — its builder
    /// (`acre::bodies::body_of`, §3.1's `init_sphere(…, m_scale)`) applies
    /// the scale once; the machine never re-applies it (item GP1).
    pub body: Body,
    pub contact: bool,
    pub on_walkable: bool,
    /// `EDGE_SLIDE_PS` — set for players (§3.1's default state).
    pub edge_slide: bool,
    /// `step_down = !(state & MISSILE_PS)` (§3.3).
    pub step_down: bool,
    /// **Item MS1** — `PATH_CLIPPED_OI` (§3.14.3): stop the sweep at the first
    /// recorded collision (no slide/step-up); from the object's `MISSILE_PS`.
    pub path_clipped: bool,
    pub gravity: bool,
    pub contact_plane: Option<ContactPlane>,
    pub last_known: Option<ContactPlane>,
    /// **Item CO5f — the object's CARRIED sliding normal** (`collision.md`
    /// §3.4.1 as amended by A·R213, §3.15.9(f) 12): `CPhysicsObj+0x144` under
    /// the `SLIDING` transient, re-seeded by `get_object_info` into the next
    /// quantum's transition BEFORE `find_valid_position` runs — so step 0's
    /// `adjust_offset` projects with it (`v -= S(v·S)`, or drops it on
    /// `v·S ≥ 0`). `None` when the object carries none.
    pub sliding_normal: Option<Vec3>,
    /// **Sabotage knob, never set by production** (`parity wedge-opens` [g]):
    /// the pre-CO5f transition — every quantum opened with a raw offset, the
    /// object's normal never seeded, a body pressed against another body a
    /// fixed point. `true` ignores `sliding_normal` above.
    pub uncarried_normal: bool,
    pub frames_stationary_fall: u32,
    pub velocity: Vec3,
    /// What the mover weenie's `GetGlobalVelocity(&v)` answers (`collision.md`
    /// §3.16.3 step 6, item HB1) — the object's `cached_velocity`, the measured
    /// per-quantum displacement rate (§3.16.9's walker at 4.0 m/s reads 4.0
    /// here; `velocity` above is the BALLISTIC word and is 0 while walking).
    /// Read only by the barrier's refusal record.
    pub global_velocity: Vec3,
    /// **Sabotage knob, never set by production.** `true` runs the pre-C1b
    /// "reduced form" of `edge_slide` (arm 1, then COLLIDED for everything
    /// else) so the `alcove-crossing` row can show that form failing by name.
    pub reduced_edge_slide: bool,
    /// **Sabotage knob, never set by production.** `true` runs the pre-C1c
    /// one-level touched-cell walk (the doorway and nothing behind it) so the
    /// `alcove-crossing` row can show it failing by name.
    pub one_level_walk: bool,
    /// **Sabotage knob, never set by production.** `true` keeps the pre-MV1
    /// seeding of CONTACT/ON_WALKABLE from the object even when the velocity
    /// leaves the plane, so the `jump-rest` row can show that shape failing.
    pub keep_contact_when_leaving: bool,
    /// **Sabotage knob, never set by production (item CO3).** `true` takes the
    /// sphere / cylsphere family's collision normal at the penetrating CHECK
    /// candidate — the pre-CO3 reading, the catch reported at a tree (item CO2) — so
    /// `parity slide-normal` can show it failing by name. `collision.md`
    /// §3.9.1: the normal is the radial at `global_curr_center[index]`.
    pub normal_at_candidate: bool,
    /// **Sabotage knob, never set by production (item CO4).** `true` runs the
    /// pre-CO4 arm for an `ETHEREAL_PS`-alone target: the full climb / slide
    /// family (which MOVES the check candidate) instead of §3.15.4's plain
    /// overlap under `obstruction_ethereal` — the deflection reported at a
    /// portal — so `parity portal-pass` can show it failing by name.
    pub ethereal_slides: bool,
    /// **Sabotage knob, never set by production (item CO6).** `true` runs
    /// CO1's step-down seat for a sphere / cylsphere static — a probe centre
    /// OVER the cap (radial ≤ the cylinder's own radius) swept onto a tangent
    /// polygon — instead of §3.9.2's `step_sphere_down` bodies, so
    /// `parity step-down-seat` can show the body parked at the dais's rim by
    /// name.
    pub cap_footprint_probe: bool,
    /// The insert kind (item CO5): a placement probe skips or plain-overlaps
    /// the object walk; production steps are `Transitional`.
    pub insert: Insert,
}

/// A contact plane with the cell it came from and whether that cell was water (§3.3's
/// `COLLISIONINFO` triple).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContactPlane {
    pub plane: Plane,
    pub cell_id: u32,
    pub is_water: bool,
}

/// One entry of `COLLISIONINFO::collide_object[]` (`collision.md` §3.3): the other
/// object's id and its `PhysicsState` word at the moment the walk tested it —
/// what `CPhysicsObj::track_object_collision(other, …)` reads of `other`
/// (`state & ETHEREAL_PS` for the record, §3.7.1) and `report_object_collision`
/// gates on (§3.15.5). Item TOUCH1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollidedObject {
    pub id: u32,
    pub state: u32,
}

/// What the machine hands back — everything `SetPositionInternal` adopts (§3.7).
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionResult {
    pub position: Position,
    pub contact_plane: Option<ContactPlane>,
    pub last_known: Option<ContactPlane>,
    pub sliding_normal: Option<Vec3>,
    pub collision_normal: Option<Vec3>,
    pub collided_env: bool,
    pub frames_stationary_fall: u32,
    /// `validate_transition` kills the velocity when a blocked step had a known plane.
    pub kill_velocity: bool,
    /// At least one step of the sweep was blocked — the caller detects blockage by the
    /// distance actually travelled, but this makes the reason legible (§4).
    pub blocked: bool,
    /// `SPHEREPATH::hits_interior_cell` as the transition left it (§3.12(c)/(e)).
    ///
    /// Reported, not stored: the flag belongs to the path and dies with it, so no
    /// object carries it between steps. It is here because it is the one
    /// observable that says *the body was captured by an interior cell* — the
    /// door — and a gate that can only see the final `objcell_id` cannot tell
    /// the capture from a step that happened to end inside.
    pub hits_interior_cell: bool,
    /// §3.13's `add_object(target, result)` for the REJECTING arm: the id of the
    /// dynamic object whose non-OK state was stored and returned (row 3), or
    /// `None` when no dynamic object rejected a step.
    ///
    /// Reported for the same reason `blocked` is — the caller can see the body
    /// did not go far, and cannot see WHY. `env_collisions` names a wall; this
    /// names the door, and a live leg that prints it per tick can say which of
    /// the two stopped the body rather than inferring it from the distance.
    /// Row 2 (ethereal, passed and *reported*) is deliberately not recorded
    /// here: this is the object that rejected the step, not the last one
    /// touched.
    pub blocked_by_object: Option<u32>,
    /// **Item QM2 (the instrument)** — WHERE that object was when the walk
    /// tested it: its first sphere's centre, in the CHECK position's block
    /// frame. The owner compares it with the body's live position, so a
    /// surface holding a stale copy of a creature is visible as a Δ instead
    /// of being inferred. Reporting only; no rule reads it.
    pub blocked_at: Option<Vec3>,
    /// §3.9's STATIC target that rejected a step — `(DID, index)` — when one
    /// did (item CO1). Retail records a `STATIC_PS` hit as
    /// `collided_with_environment` and names nothing; this names it so a
    /// harness can say WHICH tree stopped the body. Reporting only.
    pub blocked_by_static: Option<(u32, u32)>,
    /// Which body refused, when one did (item C1). First writer wins within a
    /// step: the innermost reason is the informative one.
    pub refusal: Option<Refusal>,
    /// Every housing-barrier refusal of the transition, in order (item HB1,
    /// `collision.md` §3.16.3): one entry per refused `check_entry_restrictions`
    /// call — the caller plays one script per entry (§3.16.7).
    pub restriction_refusals: Vec<RestrictionRefusal>,
    /// The LAST `edge_slide` of the transition, when one ran (item C1b).
    pub slide: Option<SlideReport>,
    /// The LAST `slide_sphere` of the transition against a sphere / cylsphere
    /// target, when one ran (item CO3).
    pub sphere_slide: Option<SphereSlide>,
    /// **Item CO5f** — how many `transitional_insert` attempts the LAST step
    /// ran (1..=3), and the check origin each CELL WALK started from (§3.9.1
    /// item 9: a walk after a SLID starts from the slid candidate, never the
    /// original check position — `insert_into_cell`'s loop and
    /// `transitional_insert`'s both).
    pub insert_attempts: u32,
    pub attempt_origins: Vec<Vec3>,
    /// How many times the LAST step ran its own cell's `find_collisions`
    /// (`insert_into_cell`'s inner loop, summed over the attempts): 1 = OK
    /// first time, 2 = one slide/adjust then OK, … (§3.9.1 item 9) — the
    /// step's own inserts; `probe_walks` the ground-seek probe's (item CO5g:
    /// "a ground-seek probe costs two walks and returns OK").
    pub cell_walks: u32,
    pub probe_walks: u32,
    /// §3.13 row 2 / §3.15.2 row 3 (item CO4): the ETHEREAL objects the body
    /// passed THROUGH this transition — `COLLISIONINFO::add_object` with the
    /// result downgraded to `OK_TS`. Reported, never read by a rule (retail's
    /// `DoCollision` is empty).
    pub touched: Vec<u32>,
    /// `COLLISIONINFO::collide_object[]` (§3.3): every dynamic object
    /// `add_object` recorded this transition — row 3's ethereal touches (result
    /// overwritten `OK_TS`) and row 7's rejecting object alike — with the other
    /// object's state word as the walk read it. What `handle_all_collisions`
    /// hands to `track_object_collision`, one by one (§3.7, §3.7.1; item TOUCH1).
    pub collisions: Vec<CollidedObject>,
    /// The last `step_sphere_down` seat of the transition (item CO6).
    pub seat: Option<SeatReport>,
    /// §3.9.3's clauses, counted (item CO6): `check_walkable` entries, climb
    /// probes, and climb probes that lowered the candidate (always 0).
    pub check_walkable_runs: u32,
    pub climb_probes: u32,
    pub climb_lowered: u32,
    /// §3.8's touched-cell array as the transition's last step left it — the
    /// closure's members after §3.12(c)'s prune, in insertion order (item DG2).
    /// Reported, never read by a rule: a harness that prints it per quantum can
    /// say which cell the walk did and did not reach.
    pub cells: Vec<u32>,
}

/// Run one transition. `None` when no valid position was found at all — the caller
/// keeps the old origin and zeroes its cached velocity (§3.3).
pub fn transition(
    input: &TransitionInput,
    begin: &Position,
    end: &Position,
    land: &dyn Landscape,
) -> Option<TransitionResult> {
    // Indoors the machine is the same machine — `collision.md` §3.12: "Nothing
    // above changes shape indoors." What differs is which cell object answers
    // `find_collisions` and how the touched-cell array is built, and both live
    // below. A body in an interior cell that is **not loaded** still gets no
    // surface, and that is §3.8's ordinary "the id is tracked, the cell
    // contributes nothing" rather than a refusal.
    let mut t = Transition::new(input, begin, end, land);
    t.run();
    Some(t.finish())
}

/// **Item RC1 — `find_placement_position`'s ground snap** (`physics/remote-objects.md`
/// §3.3 step 4): `walkable_allowance := z_for_landing`, `insert_type := TRANSITION`,
/// then ONE `step_down(height, z_for_landing)` from `pos`; a failed step leaves the
/// spot where it was and clears the contact plane. The caller passes the height
/// (the Setup's `step_down_height`, halved when `> 2r`; `r/2` for a thin single
/// sphere) and skips the snap for a `MISSILE_PS` object (`object_info.step_down`
/// clear).
pub fn placement_snap(
    input: &TransitionInput,
    pos: &Position,
    land: &dyn Landscape,
    height: f32,
) -> TransitionResult {
    let mut t = Transition::new(input, pos, pos, land);
    t.insert = Insert::Transitional;
    t.contact_plane = None;
    t.cache_spheres();
    let b = t.save();
    if t.step_down(height, consts::Z_FOR_LANDING) {
        t.validate_transition(Ok);
    } else {
        t.restore(b);
        t.contact_plane = None;
    }
    t.finish()
}

/// The `ObjectInfoEnum` bits the camera's literal state word names
/// (`collision.md` §3.3's closed enumeration; `render/camera.md` §3.11).
pub mod object_info {
    /// `IS_VIEWER_OI` — `calc_num_steps`' camera arm (`camera.md` §3.11.1).
    pub const IS_VIEWER: u32 = 0x4;
    /// `PATH_CLIPPED_OI` — stop at the first step that records a collision
    /// normal (§3.4), and take `bsp.md` §3.1's `state & 8` arm.
    pub const PATH_CLIPPED: u32 = 0x8;
    /// `FREE_ROTATE_OI` — the step does not interpolate the orientation (§3.4).
    pub const FREE_ROTATE: u32 = 0x10;
    /// `PERFECT_CLIP_OI` — clip onto a point hit instead of rejecting the
    /// step (§3.3.1).
    pub const PERFECT_CLIP: u32 = 0x40;
    /// `SmartBox::update_viewer`'s literal `0x5C` — the only `init_object`
    /// call in the client that passes a literal state, and so the only body
    /// that is ever perfect-clipped (§3.3.1's closed setter census).
    pub const VIEWER: u32 = IS_VIEWER | PATH_CLIPPED | FREE_ROTATE | PERFECT_CLIP;
}

/// What [`viewer_transition`] hands back: `sphere_path.curr_pos` (its cell is
/// `curr_cell`), and the two facts a gate needs to say WHY it is there.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewerSweep {
    /// Where the eye sphere came to rest — `camera.md` §3.11's `set_viewer`
    /// argument, and `position.objcell` is its `viewer_cell`.
    pub position: Position,
    /// `calc_num_steps`' answer for this sweep (§3.11.1).
    pub num_steps: usize,
    /// A step was rejected — §3.4's `PATH_CLIPPED` stop fired.
    pub stopped: bool,
    /// `PERFECT_CLIP_OI` moved `check_pos` onto a contact at least once
    /// (`ADJUSTED_TS`, `collision.md` §3.3.1) — the eye rests TOUCHING what
    /// stopped it rather than a step short. Reported for `--debug-line`'s sweep
    /// state; nothing decides on it.
    pub clipped: bool,
    /// **Item CV1** — the sweep's `curr_cell` is NULL (its last committed step took
    /// §3.12.1 (d)'s no-cell arm): `viewer_cell := sphere_path.curr_cell` is NULL then.
    pub cell_null: bool,
}

/// **`SmartBox::update_viewer`'s transition** (`render/camera.md` §3.11): ONE
/// sphere of `radius` centred on the origin, swept from `begin` (the pivot) to
/// `end` (the sought eye) under the object-info word `state` — production
/// passes [`object_info::VIEWER`].
///
/// The machine is [`transition`]'s, unchanged, with the state word's four
/// consequences switched on and nothing else:
///
/// * **`IS_VIEWER`** — §3.11.1's step law: steps exactly one radius long,
///   `floor(n) + 1` of them, no `TRANSITIONAL_PERCENT_OF_RADIUS`;
/// * **`PATH_CLIPPED`** — §3.4's stop at the first recorded collision normal,
///   and `bsp.md` §3.1's `state & 8` arm (`sphere_intersects_solid_poly` →
///   `collide_with_pt`) in place of the landing/wall walks;
/// * **`FREE_ROTATE`** — the orientation is not interpolated (the sphere sits on
///   the origin, so it could not change a contact anyway);
/// * **`PERFECT_CLIP`** — §3.3.1: a point hit solves the exact contact and moves
///   `check_pos` onto it (`ADJUSTED_TS`) instead of rejecting the step.
///
/// The object is the player (`init_object(player, 0x5C)`), so the object-side
/// fields are the player's where they matter: not a missile (`step_down`), and
/// no stationary-fall ladder (§3.7: it needs `IS_VIEWER` clear). CONTACT is not
/// in the word, so the sweep starts airborne and the ground seek never runs
/// before a surface is touched.
pub fn viewer_transition(
    state: u32,
    radius: f32,
    begin: &Position,
    end: &Position,
    land: &dyn Landscape,
) -> Option<ViewerSweep> {
    let input = TransitionInput {
        mover: Mover::default(),
        body: Body {
            spheres: vec![Sphere {
                center: Vec3::ZERO,
                radius,
            }],
            step_up_height: 0.0,
            step_down_height: 0.0,
        },
        contact: false,
        on_walkable: false,
        edge_slide: false,
        step_down: true,
        gravity: false,
        contact_plane: None,
        last_known: None,
        sliding_normal: None,
        frames_stationary_fall: 0,
        velocity: Vec3::ZERO,
        global_velocity: Vec3::ZERO,
        path_clipped: state & object_info::PATH_CLIPPED != 0,
        reduced_edge_slide: false,
        one_level_walk: false,
        keep_contact_when_leaving: false,
        normal_at_candidate: false,
        ethereal_slides: false,
        uncarried_normal: false,
        cap_footprint_probe: false,
        insert: Insert::Transitional,
    };
    let mut t = Transition::new(&input, begin, end, land);
    t.is_viewer = state & object_info::IS_VIEWER != 0;
    t.path_clipped = state & object_info::PATH_CLIPPED != 0;
    t.free_rotate = state & object_info::FREE_ROTATE != 0;
    t.perfect_clip = state & object_info::PERFECT_CLIP != 0;
    t.run();
    let num_steps = t.num_steps_run;
    let clipped = t.perfect_clips > 0;
    let cell_null = t.curr_cell_null;
    let r = t.finish();
    Some(ViewerSweep {
        position: r.position,
        num_steps,
        stopped: r.blocked,
        clipped,
        cell_null,
    })
}

pub struct Transition<'a> {
    mover: Mover,
    body: Body,
    on_walkable: bool,
    contact: bool,
    edge_slide: bool,
    obj_step_down: bool,
    gravity: bool,

    begin: Position,
    end: Position,
    /// The last position known good (`curr_pos`).
    curr: Position,
    /// The candidate under test (`check_pos`).
    check: Position,
    /// `check`'s spheres, in `check`'s block frame.
    spheres: Vec<Sphere>,
    low: Vec3,

    contact_plane: Option<ContactPlane>,
    last_known: Option<ContactPlane>,
    sliding_normal: Option<Vec3>,
    collision_normal: Option<Vec3>,
    collided_env: bool,
    frames_stationary_fall: u32,

    // SPHEREPATH's probe state.
    p_step_down: bool,
    p_step_up: bool,
    p_check_walkable: bool,
    /// `SPHEREPATH`'s **BSP-walkable slot** (§3.3's `walkable` polygon +
    /// `walkable_up`/`walkable_check_pos`).
    ///
    /// Filled by one thing only — `bsp.md` §3.4's `step_sphere_down`, on the
    /// cell's own tree, with the sphere it has just LIFTED — and read by one
    /// thing only: [`Transition::check_walkable`]'s arm 2. A NULL slot is not
    /// "no ground": §3.6 is explicit that it confirms *untested*, which is why
    /// **outdoors nothing probes** on open terrain (it records no polygon); a
    /// static's tread does — its part tree is swept by the same
    /// [`Transition::tree_collision`] a cell's is (item CO1), with the part's
    /// frame and scale recorded beside the polygon.
    walkable: Option<RecordedWalkable>,
    /// `SPHEREPATH::hits_interior_cell` (§3.12(c)): set the moment the touched-cell
    /// array is seeded from an interior cell, and re-asserted by an interior hit.
    ///
    /// It gates §3.12(c)'s no-load prune below, and B.8 gave it its second real
    /// consumer: §3.12(e)'s [`Transition::find_building_transit_cells`] sets it
    /// when a building's `CBldPortal` captures the body, which is the OUT→IN
    /// door.
    ///
    /// **Its third consumer is §3.1's `solid_check`** (`bldg_check ?
    /// !hits_interior_cell : 1`), read by [`Transition::tree_collision`]'s first
    /// arm — the `PLACEMENT_INSERT` / `obstruction_ethereal` solid test — with
    /// `bldg_check` the tree's owner being a building ([`StaticObj::building`]).
    /// Item CR1 built that arm; B.8's note that "neither is entered" stopped
    /// being true when LD1's landing arm began re-inserting as PLACEMENT.
    hits_interior_cell: bool,
    walkable_allowance: f32,
    walk_interp: f32,
    step_down_amt: f32,
    /// **`SPHEREPATH::collide`** — `collision.md` §3.9.4's landing flag (item
    /// LD1). Writers, closed: [`Transition::set_collide`] (from the two
    /// `land_on_*` bodies), [`Transition::new`] (`SPHEREPATH::init`, every
    /// pooled hand-out zeroes it) and [`Transition::transitional_insert`]'s
    /// arm (step 1). Readers: that arm's gate and both `collide` arms of
    /// [`Transition::shape_collision`], and — item PB2, `bsp.md` §3.1/§3.1.1 —
    /// the BSP polygon writer (`tree_collision`'s airborne arm) and reader
    /// (its seat, [`Transition::bsp_seat`] on the step's motion).
    collide: bool,
    /// `set_collide`'s `backup_cell` / `backup_check_pos`: THIS step's
    /// un-lifted candidate, what the insert arm's refusal restores to.
    collide_backup: Option<Backup>,
    /// `SPHEREPATH::step_up_normal` as `set_collide` parks it — the landing
    /// radial the refusal records as the collision normal (§3.9.4 (4) step 5).
    step_up_normal: Vec3,
    /// `SPHEREPATH::neg_poly_hit` / `neg_step_up` / `neg_collision_normal` —
    /// `bsp.md` §3.1.2 (item PB2): a polygon a CONTACT body's sphere overlaps
    /// while moving away from or along its front. [`Transition::set_neg_poly_hit`]
    /// writes them (the normal NEGATED), [`Transition::transitional_insert`]'s
    /// second arm consumes them, `step_down` and `Transition::new`
    /// (`SPHEREPATH::init`) clear the flag.
    neg_poly_hit: bool,
    neg_step_up: bool,
    neg_collision_normal: Vec3,

    kill_velocity: bool,
    blocked: bool,
    blocked_by_object: Option<u32>,
    blocked_at: Option<Vec3>,
    blocked_by_static: Option<(u32, u32)>,
    refusal: Option<Refusal>,
    /// Item HB1: the barrier's refusals of this transition, in order.
    restriction_refusals: Vec<RestrictionRefusal>,
    /// Item HB1: the mover's `GetGlobalVelocity` answer for the refusal record.
    global_velocity: Vec3,
    reduced_edge_slide: bool,
    one_level_walk: bool,
    normal_at_candidate: bool,
    ethereal_slides: bool,
    cap_footprint_probe: bool,
    insert: Insert,
    /// Item CO5f: the last step's attempt count and each attempt's start.
    insert_attempts: u32,
    attempt_origins: Vec<Vec3>,
    cell_walks: u32,
    probe_walks: u32,
    /// The last `step_sphere_down` seat of the step (item CO6).
    seat: Option<SeatReport>,
    /// §3.9.3's two clauses, counted for the gate: `check_walkable` entries,
    /// climb probes (`step_down` entered with `step_up` set), and how many of
    /// those lowered the candidate (must be zero).
    check_walkable_runs: u32,
    climb_probes: u32,
    climb_lowered: u32,
    /// `OBJECTINFO`-side `obstruction_ethereal` (§3.13 row 2 / §3.15.2 row 3):
    /// set while the geometry of an `ETHEREAL_PS`-alone target is tested, so
    /// the contact family takes §3.15.4's FIRST arm — a plain overlap answered
    /// `COLLIDED_TS`, no climb, no slide, no offset — and the caller
    /// overwrites the result with `OK_TS` and records the touch.
    obstruction_ethereal: bool,
    slide: Option<SlideReport>,
    sphere_slide: Option<SphereSlide>,
    touched: Vec<u32>,
    /// `COLLISIONINFO::collide_object[]` — see [`TransitionResult::collisions`].
    collisions: Vec<CollidedObject>,
    /// Where the collision normal of the current hit was taken:
    /// `(centre, at_candidate, index)` — recorded by the family's hit test,
    /// read by `slide_sphere`'s report.
    normal_from: Option<(Vec3, bool, usize)>,
    /// §3.9.1's arm the current slide comes from (see `SphereSlide::arm`).
    family_arm: u8,

    land: &'a dyn Landscape,
    cells: Vec<u32>,

    /// The object-info bits only [`viewer_transition`] sets — see
    /// [`object_info`]. False for every other body in the client (§3.3.1).
    is_viewer: bool,
    path_clipped: bool,
    free_rotate: bool,
    perfect_clip: bool,
    /// `calc_num_steps`' answer, kept for [`ViewerSweep::num_steps`].
    num_steps_run: usize,
    /// How many point solves [`Transition::clip_or_collide`] answered
    /// `ADJUSTED_TS` — kept for [`ViewerSweep::clipped`].
    perfect_clips: u32,
    /// **Item CV1** — `sphere_path.check_cell == NULL`: `check_other_cells`' no-cell arm
    /// (`collision.md` §3.12.1 (d)) re-writes the id and leaves the cell pointer NULL;
    /// a claim sets it.
    check_cell_null: bool,
    /// `curr_cell == NULL` — `validate_transition` adopts `curr_cell := check_cell`
    /// (§3.12.1 (d)); the camera's `viewer_cell` reads it (§3.12.1 (e)).
    curr_cell_null: bool,
}

/// `AC_TRANSITION_TRACE=1` prints the insertion loop's per-attempt states —
/// a probe's eye on the machine, read nowhere.
/// `AC1Legacy::Vector3::normalize_check_small` as the family reads it: the unit
/// vector, or `None` for a vanishing one (retail's non-zero return, which every
/// caller in §3.9.1 turns into `COLLIDED_TS`).
fn normalize_check_small(v: Vec3) -> Option<Vec3> {
    let len = v.length();
    (len >= F_EPSILON).then(|| v / len)
}

fn trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("AC_TRANSITION_TRACE").is_some())
}

/// One physics tree in one frame at one scale — what
/// [`Transition::tree_collision`] dispatches over: a cell's own tree (frame the
/// cell's, scale 1.0) or a static's part tree (the part's frame in the block,
/// the object's scale). `off` is the block delta from the check position's
/// block to the tree's.
struct TreeRef<'t> {
    bsp: &'t bsp::Node,
    polys: &'t [bsp::NPoly],
    frame: &'t Frame,
    scale: f32,
    off: Vec3,
}

/// `SPHEREPATH`'s walkable slot: the polygon `step_sphere_down` landed on, the
/// LIFTED sphere in that cell's frame, and that cell's up axis (`bsp.md` §3.4).
///
/// The sphere is the lifted one on purpose — it is what `check_walkables`
/// footprints, and footprinting the *pre-lift* sphere would ask the question
/// about a position the body never reached.
#[derive(Debug, Clone, PartialEq)]
struct RecordedWalkable {
    poly: bsp::NPoly,
    check_pos: Sphere,
    up: Vec3,
    /// `SPHEREPATH::walkable_pos` / `walkable_scale` (§3.6.1): the cell the
    /// polygon belongs to and its placement frame in ITS block, so
    /// `precipice_slide` can re-express the restored destination sphere in the
    /// polygon's own frame (`cache_localspace_sphere(get_walkable_pos(),
    /// walkable_scale)`) and rotate the crossed edge's normal back out
    /// (`localtoglobalvec`). Scale is 1.0 for a cell and the object's own for
    /// a static's part (item CO1).
    cell_id: u32,
    frame: Frame,
    scale: f32,
}

/// The saved state a probe restores on failure (`SPHEREPATH::backup_*`, §3.3).
///
/// **The walkable slot is deliberately NOT in here.** §3.6: a `step_down` that
/// fails returns 0 "with the walkable slot still holding the recorded polygon",
/// because `transitional_insert`'s second half-probe and then `edge_slide` both
/// read it — `edge_slide`'s recorded-walkable arm is `precipice_slide`. The one
/// path that clears it is [`Transition::step_up`]'s failure, which says so.
struct Backup {
    check: Position,
    spheres: Vec<Sphere>,
    low: Vec3,
    contact_plane: Option<ContactPlane>,
    collision_normal: Option<Vec3>,
    collided_env: bool,
}

impl<'a> Transition<'a> {
    fn new(
        input: &TransitionInput,
        begin: &Position,
        end: &Position,
        land: &'a dyn Landscape,
    ) -> Transition<'a> {
        // §3.1: the sphere list is clamped to two. It arrives scaled by `m_scale`
        // (`init_sphere(…, m_scale)` scales ONCE, at the body's builder); a second
        // multiply here sank a scale-1.75 pack 0.103 m into the ground (item GP1).
        let mut body = input.body.clone();
        body.spheres.truncate(2);

        // §3.3's plane seeding: with CONTACT set, `check_contact` decides between the
        // contact plane and the last known one — a velocity that *leaves* the plane
        // means the body is no longer on it. **It seeds `last_known` only.**
        // §3.4.1 (A·R121): `CTransition::init` zeroes `contact_plane_valid` and
        // `sliding_normal_valid`, and the per-step clear sits AFTER the
        // `adjust_offset` call — so step 0 sees NO plane and `adjust_offset`
        // returns its argument unchanged; a walk quantum (one step, <= 0.48 m)
        // keeps its full horizontal offset and z comes from the ground seek.
        // Feeding the object's plane to step 0 halved the climb on the Holtburg
        // ramp (0.064 m per quantum against retail's 0.133; item DD's trace).
        let contact_plane = match (input.contact, input.contact_plane) {
            (true, Some(cp)) if input.velocity.dot(cp.plane.normal) <= F_EPSILON => Some(cp),
            _ => None,
        };
        // **But the SLIDING normal IS carried — item CO5f** (§3.4.1 as amended
        // by A·R213; §3.15.9(f) 12): "`CPhysicsObj` keeps a sliding normal at
        // `+0x144` and a transient `SLIDING` bit `0x4` … `get_object_info`:
        // transient `0x4` ⇒ `CTransition::init_sliding_normal(CPhysicsObj+0x144)`
        // … BEFORE `find_valid_position` runs." The contact plane is not
        // carried; `S` is. So step 0 of the quantum after any contact is NOT
        // the raw offset: `adjust_offset` drops it on `v·S ≥ 0` or projects
        // `v -= S(v·S)` before the first insertion attempt. Until CO5f this
        // was `None` and a body pressed against another body re-offered the
        // same rejected offset every quantum — the recorded pile: 2,291 of 2,348
        // verdicts zero-travel. The knob is the sabotage arm.
        let sliding_normal = if input.uncarried_normal {
            None
        } else {
            input.sliding_normal
        };
        // **And the OBJECTINFO bits follow the same decision** (§3.3: the
        // `init_contact_plane` branch "also sets OBJECTINFO bits 1|2 per
        // ON_WALKABLE"; the `init_last_known_contact_plane` branch sets
        // neither). A body whose velocity LEAVES its plane runs this
        // transition as an airborne one: no ground seek, so the candidate is
        // not re-seated on the floor it is leaving, `SetPositionInternal` sees
        // no contact and fires LeaveGround, gravity comes back on, and the
        // body falls the millimetres it rose and lands again — which is the
        // path §3.7's bounce remainder takes into `calc_friction`. Item MV1:
        // seeding CONTACT from the object regardless re-seated a landed body
        // every quantum with its bounce's +z intact, `calc_friction`'s
        // `d >= 0.25` early-out fired forever, and the landing velocity was
        // kept for good — a 190 m slide.
        let leaving = matches!((input.contact, input.contact_plane), (true, Some(cp))
            if input.velocity.dot(cp.plane.normal) > F_EPSILON)
            && !input.keep_contact_when_leaving;
        let mut t = Transition {
            mover: input.mover,
            on_walkable: input.on_walkable && !leaving,
            contact: input.contact && !leaving,
            edge_slide: input.edge_slide,
            obj_step_down: input.step_down,
            gravity: input.gravity,
            begin: *begin,
            end: *end,
            curr: *begin,
            check: *begin,
            spheres: Vec::new(),
            low: Vec3::ZERO,
            contact_plane: None,
            last_known: input.last_known.or(contact_plane),
            sliding_normal,
            collision_normal: None,
            collided_env: false,
            frames_stationary_fall: input.frames_stationary_fall,
            p_step_down: false,
            p_step_up: false,
            p_check_walkable: false,
            walkable: None,
            hits_interior_cell: false,
            // §3.3 (A·R536): "`walkable_allowance` at the start of a transition
            // — 0.0, and never read before a probe writes it": `SPHEREPATH::init`
            // zeroes it on EVERY hand-out, whatever the body's ON_WALKABLE /
            // CONTACT bits; the probes and landings write it (§3.4's ground seek,
            // `check_walkable`, `step_up`, each `set_collide`), and every reader
            // sits behind a flag its writer raised after the store. §4's two
            // allowances — `floor_z` standing, `z_for_landing` falling — are
            // chosen at the probe, never here (item SLOPE2; SLOPE1 seeded it off
            // ON_WALKABLE, which §3.3 now rules out).
            walkable_allowance: 0.0,
            walk_interp: 1.0,
            step_down_amt: 0.0,
            // `SPHEREPATH::init` (§3.9.4's flag census, "write 0"): every
            // hand-out zeroes the flag — a walk-2 `COLLIDED` leaves it stale.
            collide: false,
            collide_backup: None,
            step_up_normal: Vec3::ZERO,
            neg_poly_hit: false,
            neg_step_up: false,
            neg_collision_normal: Vec3::ZERO,
            kill_velocity: false,
            blocked: false,
            blocked_by_object: None,
            blocked_at: None,
            blocked_by_static: None,
            refusal: None,
            restriction_refusals: Vec::new(),
            global_velocity: input.global_velocity,
            reduced_edge_slide: input.reduced_edge_slide,
            one_level_walk: input.one_level_walk,
            normal_at_candidate: input.normal_at_candidate,
            ethereal_slides: input.ethereal_slides,
            cap_footprint_probe: input.cap_footprint_probe,
            insert: input.insert,
            insert_attempts: 0,
            attempt_origins: Vec::new(),
            cell_walks: 0,
            probe_walks: 0,
            seat: None,
            check_walkable_runs: 0,
            climb_probes: 0,
            climb_lowered: 0,
            obstruction_ethereal: false,
            slide: None,
            sphere_slide: None,
            touched: Vec::new(),
            collisions: Vec::new(),
            normal_from: None,
            family_arm: 0,
            land,
            body,
            cells: Vec::new(),
            is_viewer: false,
            path_clipped: input.path_clipped,
            free_rotate: false,
            perfect_clip: false,
            num_steps_run: 0,
            perfect_clips: 0,
            check_cell_null: false,
            curr_cell_null: false,
        };
        t.cache_spheres();
        t
    }

    fn finish(self) -> TransitionResult {
        TransitionResult {
            position: self.curr,
            contact_plane: self.contact_plane,
            last_known: self.last_known,
            sliding_normal: self.sliding_normal,
            collision_normal: self.collision_normal,
            collided_env: self.collided_env,
            frames_stationary_fall: self.frames_stationary_fall,
            kill_velocity: self.kill_velocity,
            blocked: self.blocked,
            hits_interior_cell: self.hits_interior_cell,
            blocked_by_object: self.blocked_by_object,
            blocked_at: self.blocked_at,
            blocked_by_static: self.blocked_by_static,
            refusal: self.refusal,
            restriction_refusals: self.restriction_refusals,
            slide: self.slide,
            sphere_slide: self.sphere_slide,
            insert_attempts: self.insert_attempts,
            attempt_origins: self.attempt_origins,
            cell_walks: self.cell_walks,
            probe_walks: self.probe_walks,
            touched: self.touched,
            collisions: self.collisions,
            seat: self.seat,
            check_walkable_runs: self.check_walkable_runs,
            climb_probes: self.climb_probes,
            climb_lowered: self.climb_lowered,
            cells: self.cells,
        }
    }

    /// `SPHEREPATH::cache_global_sphere` (§3.3): the body's spheres in the check
    /// position's block frame, plus the low point the terrain probe uses.
    fn cache_spheres(&mut self) {
        self.spheres.clear();
        let origin = self.check.frame.origin;
        for s in &self.body.spheres {
            self.spheres.push(Sphere {
                center: origin + self.check.frame.local_to_global_vec(s.center),
                radius: s.radius,
            });
        }
        self.low = match self.spheres.first() {
            Some(s) => s.center - Vec3::new(0.0, 0.0, s.radius),
            None => origin,
        };
    }

    fn save(&self) -> Backup {
        Backup {
            check: self.check,
            spheres: self.spheres.clone(),
            low: self.low,
            contact_plane: self.contact_plane,
            collision_normal: self.collision_normal,
            collided_env: self.collided_env,
        }
    }

    fn restore(&mut self, b: Backup) {
        self.check = b.check;
        self.spheres = b.spheres;
        self.low = b.low;
        self.contact_plane = b.contact_plane;
        self.collision_normal = b.collision_normal;
        self.collided_env = b.collided_env;
    }

    /// `CTransition::calc_num_steps` (§3.4): the sweep is cut into steps one sphere
    /// radius long — **not** one per quantum (§4). Returns the count and the
    /// per-step offset.
    ///
    /// **The `IS_VIEWER` arm is `render/camera.md` §3.11.1's**: `n = len / r` with
    /// no `TRANSITIONAL_PERCENT_OF_RADIUS`, a step of `offset / n` — exactly one
    /// radius long — and `floor(n) + 1` of them, so the last is short (see
    /// [`Transition::run`]). The ordinary arm is `ceil(n)` EQUAL steps. For the
    /// camera's 0.3 m sphere at the default 2.87 m that is 10 steps.
    fn num_steps(&self, offset: Vec3) -> (usize, Vec3) {
        let len = offset.length();
        if len <= F_EPSILON {
            return (0, Vec3::ZERO);
        }
        if self.is_viewer {
            let n = len / self.body.radius();
            return (n.floor() as usize + 1, offset / n);
        }
        let step_len = consts::TRANSITIONAL_PERCENT_OF_RADIUS * self.body.radius();
        let n = ((len / step_len).ceil() as usize).max(1);
        (n, offset / n as f32)
    }

    /// `find_transitional_position` (§3.4).
    fn run(&mut self) {
        let offset = self.begin.get_offset(&self.end);
        let (steps, per) = self.num_steps(offset);
        self.num_steps_run = steps;
        if steps == 0 {
            // Rotation-only: adopt the end orientation and succeed (§3.4).
            self.curr.frame.set_rotate(self.end.frame.quat());
            self.check = self.curr;
            self.cache_spheres();
            self.ground_pass();
            return;
        }
        let mut any = false;
        for i in 0..steps {
            // §3.11.1: the viewer's steps are one radius long and there are
            // `floor(n) + 1` of them, "so the LAST step is short" — it is the
            // remainder, which lands a clear sweep on the sought eye exactly.
            // DERIVED: the spec states the count and the step; that the short
            // last step is `offset − i·step` (and not a full step past the end)
            // is the only reading under which the sentence is true.
            let want = if self.is_viewer && i + 1 == steps {
                offset - per * i as f32
            } else {
                per
            };
            let g = self.adjust_offset(want);
            if g.length_squared() < F_EPSILON * F_EPSILON {
                if any {
                    break;
                }
                // No offset survives the projections: the body is pressed into what it
                // is standing on. Still run one ground pass so the contact bits are
                // maintained, then stop.
                //
                // The **orientation still moves**. What the sphere path constrains is
                // the origin: §3.4's own rotation-only branch above adopts the end
                // quaternion outright, and there is no sense in which a body that
                // cannot translate also cannot turn. Dropping it here would pin a
                // walker that runs into a static facing the static forever, unable to
                // turn away — found by driving this live against a portal's dais
                // (roadmap C4.3), where the approach froze mid-turn.
                self.curr.frame.set_rotate(self.end.frame.quat());
                self.check = self.curr;
                self.cache_spheres();
                self.blocked = true;
                self.refuse(Refusal::NoOffsetSurvives);
                break;
            }
            // The orientation interpolates over the sweep (§3.4) — unless
            // `FREE_ROTATE`, which is exactly the "not" in §3.4's
            // `if not FREE_ROTATE: interpolate_rotation`.
            if !self.free_rotate {
                let q = Frame::interpolate_rotation(
                    &self.begin.frame,
                    &self.end.frame,
                    (i + 1) as f32 / steps as f32,
                );
                self.check.frame.set_rotate(q);
            }
            self.sliding_normal = None;
            self.contact_plane = None;
            self.check.frame.origin += g;
            self.cache_spheres();
            self.attempt_origins.clear();
            self.cell_walks = 0;
            self.probe_walks = 0;
            let state = self.transitional_insert(3);
            self.validate_transition(state);
            any = true;
            if self.frames_stationary_fall > 0 {
                break;
            }
            // §3.4: `if collision_normal_valid and PATH_CLIPPED: stop`. The
            // camera is the only body that sets the bit (§3.3.1); a perfect
            // clip records no normal, so a clipped eye keeps stepping and each
            // later step clips again onto the same contact.
            if self.path_clipped && self.collision_normal.is_some() {
                break;
            }
        }
        if !any {
            self.ground_pass();
        }
    }

    /// One insert at the current position with no motion — used when the sweep did not
    /// move at all, so a standing body still maintains its contact plane.
    fn ground_pass(&mut self) {
        self.attempt_origins.clear();
        self.cell_walks = 0;
        self.probe_walks = 0;
        let state = self.transitional_insert(3);
        self.validate_transition(state);
    }

    /// `CTransition::adjust_offset` — §3.4.1's arms exactly (A·R121), with `v`
    /// the requested offset, `N`/`d` the contact plane and `S` the sliding
    /// normal:
    ///
    /// | when | `v` becomes |
    /// |---|---|
    /// | live slide and `v·S ≥ 0` | the normal is DROPPED, the rest runs without it |
    /// | no plane, no live slide | unchanged — the walk case |
    /// | no plane, live slide | `v − S(v·S)` |
    /// | plane and live slide | `c = normalize(cross(N, S))`; `|c| ≤ F_EPSILON` ⇒ `(0,0,0)`, else `c(c·v)` |
    /// | plane, no slide, `v·N > 0` | `snap_to_plane`: x and y kept, `v.z = −(v.x·N.x + v.y·N.y)/N.z`; skipped when `|N.z| ≤ F_EPSILON` |
    /// | plane, no slide, `v·N ≤ 0` | `v − N(v·N)` |
    ///
    /// then the sink lift: with a non-water plane whose cell id is set,
    /// `dist = (sphere[0].center − block_offset)·N + d`; when
    /// `dist < r − F_EPSILON` and `|(r − dist)/N.z| < r`, a pure **+z** raise of
    /// `(r − dist)/N.z`.
    ///
    /// On a walk quantum none of it runs: step 0 sees no plane
    /// ([`Transition::new`]) and a quantum is one step.
    fn adjust_offset(&mut self, offset: Vec3) -> Vec3 {
        if trace_on() {
            eprintln!(
                "      [transition] adjust_offset in {:?} sliding {:?} contact {:?}",
                offset,
                self.sliding_normal,
                self.contact_plane.map(|c| c.plane.normal)
            );
        }
        let mut v = offset;
        let slide = match self.sliding_normal {
            Some(s) if v.dot(s) >= 0.0 => {
                self.sliding_normal = None;
                None
            }
            other => other,
        };
        match (self.contact_plane, slide) {
            (None, None) => {}
            (None, Some(s)) => v -= s * v.dot(s),
            (Some(cp), Some(s)) => {
                let c = cp.plane.normal.cross(s);
                let len = c.length();
                v = if len <= F_EPSILON {
                    Vec3::ZERO
                } else {
                    let c = c / len;
                    c * c.dot(v)
                };
            }
            (Some(cp), None) => {
                let n = cp.plane.normal;
                let d = v.dot(n);
                if d > 0.0 {
                    if n.z.abs() > F_EPSILON {
                        v.z = -(v.x * n.x + v.y * n.y) / n.z;
                    }
                } else {
                    v -= n * d;
                }
            }
        }
        if let Some(cp) = self.contact_plane {
            if !cp.is_water && cp.cell_id != 0 {
                if let Some(s) = self.spheres.first() {
                    let off = get_block_offset(self.check.objcell.raw(), cp.cell_id);
                    let dist = cp.plane.dist(s.center - off);
                    if dist < s.radius - F_EPSILON {
                        let zfix = (s.radius - dist) / cp.plane.normal.z;
                        if zfix.abs() < s.radius {
                            self.check.frame.origin.z += zfix;
                            self.cache_spheres();
                        }
                    }
                }
            }
        }
        v
    }

    /// `CTransition::transitional_insert` (§3.4): test the candidate against every
    /// touched cell, then — on a clean result — seek the ground under it.
    fn transitional_insert(&mut self, attempts: u32) -> TransitionState {
        // §3.6.1 *"What the caller does with the `int`"*: `edge_slide`'s
        // nonzero ends the insert with the state it wrote; zero increments the
        // attempt counter and **retries the whole insertion from the top** at
        // the slid candidate, up to `attempts`; when the attempts run out the
        // last state written is returned. So the retry loop wraps the ground
        // seek and the slide, not only `insert_into_cell`.
        let mut state = Ok;
        for attempt in 0..attempts.max(1) {
            // Item CO5f (§3.9.1 item 9, A·R213): "nothing in the attempt loop
            // saves or restores `check_pos`" — each attempt starts where the
            // last one left the candidate, i.e. attempts 2 and 3 run from the
            // SLID candidate. Recorded for the gate.
            self.insert_attempts = attempt + 1;
            state = self.insert_pass(attempts.max(1));
            if trace_on() {
                eprintln!(
                    "      [transition] attempt {attempt}: {state:?} check {:?} sliding {:?} collision {:?} refusal {:?} static {:?}",
                    self.check.frame.origin,
                    self.sliding_normal,
                    self.collision_normal,
                    self.refusal,
                    self.blocked_by_static
                );
            }
            match state {
                Slid => {
                    // §3.9.1 item 9 (A·R213): "`transitional_insert` sees
                    // `SLID`: it clears `contact_plane_valid` and
                    // `contact_plane_is_water` and re-runs the whole insertion
                    // at the slid candidate" — so attempts 2 and 3 slide on the
                    // LAST KNOWN plane, not the current one.
                    self.contact_plane = None;
                    continue;
                }
                Adjusted => continue,
                // "`COLLIDED` at any attempt ends `transitional_insert`
                // immediately; only `SLID` and `ADJUSTED` burn an attempt."
                Collided => return Collided,
                _ => {}
            }
            // §3.4: "if collide flag set (landing bookkeeping from a
            // sphere/cylsphere/BSP-polygon land): 3.9.4" — the FIRST arm on
            // a clean OK, before the ground seek.
            if self.collide {
                return self.landing_arm(attempts);
            }
            // §3.4's second arm — `bsp.md` §3.1.2's consumer (item PB2): after
            // an OK walk with the flag down, `neg_poly_hit ≠ 0 ∧ step_down = 0 ∧
            // step_up = 0` ⇒ `neg_poly_hit := 0`; `neg_step_up == 0` ⇒
            // `slide_sphere` on the negated normal (the upper sphere's face),
            // else `step_up` on it (the lower sphere's), failing which the slide
            // (`step_up_slide`'s terminal is `slide_sphere`'s family — the
            // stand-in `BACKLOG.md` names). The arm's state goes through the
            // same switch as `insert_pass`'s: SLID / ADJUSTED burn an attempt
            // and re-run the insertion at the moved candidate (A·R213's
            // "`transitional_insert` sees SLID"), COLLIDED ends it, OK returns.
            // **Item CL2 — `bsp.md` §3.1.2 (A·R380 #534): the arm's result goes to the
            // attempt counter by ONE jump, never through the switch.** `step_up` succeeding
            // keeps the carried `OK`; `step_up_slide`'s / `slide_sphere`'s return is stored
            // as the carried state; then the next attempt's walk overwrites it — a COLLIDED
            // is retried, a SLID takes no switch side effect — and only on the LAST attempt
            // is it `transitional_insert`'s answer.
            if self.neg_poly_hit && !self.p_step_down && !self.p_step_up {
                self.neg_poly_hit = false;
                let n = self.neg_collision_normal;
                let r = if !self.neg_step_up {
                    self.slide_sphere(n)
                } else if self.step_up(n) {
                    Ok
                } else {
                    self.step_up_slide()
                };
                if trace_on() {
                    eprintln!(
                        "      [transition] neg-poly arm: step_up {} n {n:?} -> {r:?}",
                        self.neg_step_up
                    );
                }
                state = r;
                continue;
            }
            if self.p_step_down || self.p_check_walkable {
                return state;
            }
            // §3.4's ground seek: the body was standing and is now floating, so
            // look for the ground under it. This is the classic ground-follow —
            // walking downhill snaps to the slope every step.
            if !(self.contact_plane.is_none() && self.contact && self.obj_step_down) {
                return state;
            }
            let allowance = if self.on_walkable {
                consts::FLOOR_Z
            } else {
                consts::Z_FOR_LANDING
            };
            let mut height = if self.on_walkable {
                self.body.step_down_height
            } else {
                consts::FALLING_STEP_DOWN
            };
            let r = self.body.radius();
            // §3.4 as A·R125 row B23 pins it, CORRECTED by A·R536: "the
            // `num_sphere < 2` **and `2r < height`** ⇒ `height := r·0.5` clamp
            // (+0x196 … +0x19E–+0x1AC)" — skipped for a player (two spheres) and
            // for a single-sphere body whose height is already `≤ 2r`, e.g. the
            // 0.04 airborne fallback of any body with `r ≥ 0.02` (item SLOPE2;
            // SLOPE1 had dropped the second condition). The `height ≤ 2r` test
            // that follows is the one that picks one probe or two.
            if self.body.spheres.len() < 2 && 2.0 * r < height {
                height = r / 2.0;
            }
            // `save_check_pos` before the probes (§3.6's `transitional_insert`
            // @+0x191): what `restore_check_pos` returns the candidate to is the
            // horizontally moved, un-lowered destination.
            let backup = self.save();
            let (landed, probe_height) = if height <= 2.0 * r {
                (self.step_down(height, allowance), height)
            } else {
                // §4: a body taller than its step-down probes twice at half height,
                // never once at the full one — that is what stops tall bodies falling
                // through stairs. The height `edge_slide` is then handed is the
                // already-halved one (§3.6.1 arm 5: "for a player, the already-halved
                // 0.75").
                (self.step_down_twice(height, allowance), height / 2.0)
            };
            if landed {
                return Ok;
            }
            let (done, s) = self.edge_slide(&backup, probe_height, allowance);
            state = s;
            if done {
                return state;
            }
            // zero: retry the whole insertion at the slid candidate
        }
        state
    }

    /// One candidate test — §3.4's `transitional_insert` body, **in its order**:
    ///
    /// 1. **`insert_into_cell(check_cell)`** — the CURRENT cell's own
    ///    `find_collisions`, on the spheres as they stand (lowered, in a
    ///    `step_down` probe). Indoors that is the cell's BSP walk, whose step-down
    ///    arm lifts the sphere onto the floor it finds (`bsp.md` §3.4) — so by the
    ///    time step 2 asks which cell holds the centre, a body probing its own
    ///    room's floor is back inside the room. That order is what makes
    ///    §3.12.1(d)'s NULL arms reachable only when this cell has nothing under
    ///    the body (the stairwell), and not on every ground-follow in a plain
    ///    room whose boundary chain ends at its floor.
    /// 2. **`check_other_cells`** — rebuild the touched-cell array (§3.8 /
    ///    §3.12(c)), run `find_cell_list`'s pick on the sphere as it now stands,
    ///    run `find_collisions` on every OTHER array cell, then commit the pick
    ///    (`adjust_check_pos`) or take the NULL arms (§3.12.1(d)).
    ///
    /// (Until item DD the pick ran FIRST, on the lowered probe sphere, before any
    /// cell had lifted it — which is the reading under which §3.12.1(d)'s
    /// `step_down ⇒ COLLIDED` arm refuses every indoor step; measured on
    /// `0xA9B4013F` at the up flight's start, where the chain's floor is z 0 and
    /// the probe's centre −0.27.)
    fn insert_pass(&mut self, attempts: u32) -> TransitionState {
        let here = self.check.objcell.raw();
        // §3.12.1(g): `transitional_insert`'s switch on `insert_into_cell`'s
        // result — only OK falls into `check_other_cells`; COLLIDED exits;
        // ADJUSTED and SLID land past it, on the retry. A ground-seek probe
        // that landed here (ADJUSTED, `step_sphere_down`) therefore never
        // reaches the pick with its lowered, since-lifted sphere: the retry
        // rebuilds the array around the settled centre first.
        // §3.9.1 item 9 as A·R214 states it — `insert_into_cell` exactly:
        //
        //     if n <= 0: return OK
        //     for k in 0..n:
        //         st = cell.find_collisions(this)      # from the candidate the
        //                                              # PREVIOUS walk left
        //         if st == OK or st == COLLIDED: return st
        //         if st == SLID: clear the plane pair
        //         # ADJUSTED falls to the loop tail with the plane pair INTACT
        //     return st                                 # the LAST walk's state
        //
        // "a convergence loop, not a retry loop": an ADJUSTED does NOT end the
        // attempt — the lift's next walk runs from the lifted sphere with the
        // plane the lift set, and costs OK because the walk's budget
        // (`walk_interp`, set to 1.0 once by `step_down` and only shrinking)
        // will not re-accept the polygon the sphere is already tangent to
        // (§3.12.1(g) as amended). Item CO5f had the ADJUSTED arm return
        // (U60); item CO5g loops it. `n` is `transitional_insert`'s own count.
        let mut state = Ok;
        for _ in 0..attempts.max(1) {
            if self.p_step_down {
                self.probe_walks += 1;
            } else {
                self.cell_walks += 1;
            }
            // every walk's starting candidate, recorded for the gate
            self.attempt_origins.push(self.check.frame.origin);
            state = self.find_collisions(here);
            match state {
                Ok | Collided => break,
                Slid => self.contact_plane = None,
                Adjusted => {}
            }
        }
        if state != Ok {
            return state;
        }
        // Item TP6 — `collision.md` §3.10 (A·R416): `check_other_cells` stores
        // `hits_interior_cell := 0` (`+0x2A`) before its `find_cell_list`; only that walk
        // and `check_building_transit` write 1 — after the check cell has answered.
        self.hits_interior_cell = false;
        self.touched_cells();
        let pick = self.pick_cell();
        // **Walk a SNAPSHOT, because this pass is re-entrant.**
        // `CELLARRAY` is the transition's single array, and
        // [`Transition::touched_cells`] clears and rebuilds it — so a cell that
        // answers `find_collisions` by running a nested probe rebuilds the very
        // list this loop is indexing. [`Transition::step_up`] is exactly that
        // probe, and until A·R107 nothing here re-entered: the first run of the
        // climb panicked on `self.cells[1]` with the array back down to one
        // entry. (`spheres` was the first guess and it was wrong — the panic
        // column names the cell array.) The snapshot is the outer pass
        // finishing the list it built, which is what `cell_array_valid` is for
        // on retail's side.
        let cells = self.cells.clone();
        for id in cells {
            if id == here {
                continue;
            }
            // §3.12.1(g): `check_other_cells`' switch, per other cell — every
            // non-OK arm (COLLIDED, ADJUSTED, SLID) leaves BEFORE the
            // `check_cell := new_cell` store, so the pick computed above is
            // discarded. The pick is committed only on an all-OK attempt: a
            // sphere nothing moved, in the closure rebuilt around it.
            let other = self.find_collisions(id);
            if other != Ok {
                return other;
            }
        }
        self.commit_pick(pick)
    }

    /// `CObjCell::find_cell_list` / `CLandCell::add_all_outside_cells` (§3.8): the
    /// cells the body's spheres actually overlap — its own, plus the neighbours it
    /// reaches within a radius of the cell boundary — **and then the transitive
    /// closure of the portal graph from them** (A·R199).
    ///
    /// §3.8: *"the loop's bound is re-read from the array's live `num_cells` on
    /// every iteration while `find_transit_cells` is appending to that same
    /// array. A cell added DURING the walk is therefore itself walked … bounded
    /// only by geometry and by `CELLARRAY::add_cell`'s duplicate check."*
    /// Outdoors that is what gets a body past the FIRST interior cell: the
    /// building portal hands back its one named cell (the doorway), and that
    /// cell's own `find_transit_cells` then adds the room behind it. Item C1c:
    /// a walk that stopped at the doorway left the character filed in the land cell on
    /// the alcove's floor, and §6.2's crawl was the result.
    ///
    /// Written as a fixpoint over the two per-entry bodies — a LAND entry's
    /// `find_transit_cells` is the building transit, an ENV entry's is
    /// §3.12(d)'s — each of which already walks the array from index 0 with
    /// the live bound; the loop runs them until `add_cell` adds nothing, which
    /// is retail's termination.
    fn touched_cells(&mut self) {
        if self.one_level_walk {
            return self.touched_cells_one_level();
        }
        self.cells.clear();
        let base = self.check.objcell.raw();
        if !is_outdoor_cell(base) {
            // §3.12(c): the indoor arm of `CObjCell::find_cell_list`. There is
            // no 8-neighbourhood indoors — the array is seeded with THIS cell
            // alone, `hits_interior_cell` is set, and it grows through
            // `find_transit_cells`.
            self.hits_interior_cell = true;
            self.cells.push(base);
        } else {
            // `add_all_outside_cells` + `check_add_cell_boundary`: the
            // 8-neighbourhood, clipped to what each sphere actually overlaps —
            // one arithmetic for the transition and for a dynamic's
            // registration (`super::outside_cells`, §3.8.1(h)).
            super::outside_cells(base, &self.spheres, &mut self.cells);
        }
        loop {
            let before = self.cells.len();
            // every LAND entry's `find_transit_cells`: the building's portal
            // (`CSortCell::find_transit_cells` → `check_building_transit`)
            self.find_building_transit_cells();
            // every ENV entry's: §3.12(d), itself a worklist over the live array
            self.find_transit_cells();
            if self.cells.len() == before {
                break;
            }
        }
    }

    /// **The pre-C1c walk, kept for the `alcove-crossing` row's sabotage arm
    /// and reachable only through `TransitionInput::one_level_walk`, which
    /// production never sets.** Outdoors it stops at the cell the building
    /// portal names and never walks that cell's own portals — the doorway with
    /// nothing behind it.
    fn touched_cells_one_level(&mut self) {
        self.cells.clear();
        let base = self.check.objcell.raw();
        if !is_outdoor_cell(base) {
            self.hits_interior_cell = true;
            self.cells.push(base);
            self.find_transit_cells();
            return;
        }
        super::outside_cells(base, &self.spheres, &mut self.cells);
        self.find_building_transit_cells();
    }

    fn find_building_transit_cells(&mut self) {
        // One body for the transition and for a dynamic's registration
        // (`super::building_transit`, §3.8.1(h)). `check_building_transit` sets
        // the flag on the cell it adds, so the flag and the array entry are one
        // event and cannot drift apart.
        let here = self.check.objcell.raw();
        let mut cells = std::mem::take(&mut self.cells);
        let added = super::building_transit(self.land, here, &self.spheres, &mut cells);
        self.cells = cells;
        if added {
            self.hits_interior_cell = true;
        }
    }

    /// `CEnvCell::find_transit_cells` (§3.12(d)) — the hand-off into the next
    /// cell, run over every interior cell already in the array.
    ///
    /// **The single most important sentence in §3.12, and the one this is
    /// written around:** the portal polygon is the boundary test *only when the
    /// neighbour is absent*. When it is loaded, the authority is the
    /// neighbour's own cell BSP — an implementation that gates transit on the
    /// portal polygon in both cases refuses to cross into a resident cell whose
    /// portal the sphere has not yet reached.
    fn find_transit_cells(&mut self) {
        // One closure for the transition and for a dynamic's registration
        // (`super::transit_closure`, §3.12(d) / §3.8.1(h)): the array grows
        // by the sphere overload against each resident neighbour's own cell
        // BSP, the portal plane only for an absent one.
        let base = self.check.objcell.raw();
        let mut cells = std::mem::take(&mut self.cells);
        let outside = super::transit_closure(self.land, base, &self.spheres, &mut cells);
        self.cells = cells;
        if outside {
            self.add_all_outside_cells();
        }
        // §3.12(c)'s no-load prune: with the start cell interior, every entry
        // that is neither the start cell nor a member of its stab list is
        // removed. The stab list is a hard bound on what a transition may touch.
        //
        // §3.12(c) conditions this on `cell_array.do_not_load_cells`, which this
        // machine does not carry a field for because it is ALWAYS in that mode:
        // it reads no files, and the caller decides residency between frames
        // (`Landscapes::ensure_cell`). So the condition is structurally true
        // here rather than absent — which is a real consequence and not a
        // simplification: a portal neighbour that is NOT in the start cell's
        // stab list is pruned out of the array, cannot be picked by §3.8's
        // new-cell pick, and contributes no collision. That is what the bound
        // MEANS, and it is why the loader seeds residency from the stab list.
        let base = self.check.objcell.raw();
        if let Some(start) = self.land.env_cell(base).filter(|_| self.hits_interior_cell) {
            let stab = start.stab_list.clone();
            self.cells
                .retain(|id| *id == base || is_outdoor_cell(*id) || stab.contains(id));
        }
    }

    /// §3.8's **new cell pick** (corrected by A·R118) — `CObjCell::find_cell_list`'s
    /// second half, then `CTransition::check_other_cells`' commit and its
    /// **stay arm** (§3.12.1(d)).
    ///
    /// **The pick.** "Scan the array in order, asking each cell's virtual
    /// `point_in_cell(global sphere[0].center − block_offset)` — for a
    /// `CLandCell` that is `find_terrain_poly` hit. Every hit is stored into the
    /// out-parameter unconditionally, and only an *interior* hit (id ≥ 0x100)
    /// leaves the loop … a landcell hit is only provisional: the scan continues
    /// and the **last** outdoor hit is the one that survives." The point is the
    /// FIRST sphere's centre — 0.475 m above a player's origin (§3.1), never the
    /// origin and never the sphere's bottom (§3.12.1(b)) — and an interior cell's
    /// boundary is its CELL BSP (`bsp.md` §3.3), never `point_intersects_solid`
    /// and never the portal polygon. An interior hit re-asserts
    /// `hits_interior_cell`. A cell tracked by id with no object (§3.8 / §3.12(d))
    /// answers nothing.
    ///
    /// **The commit.** `SPHEREPATH::adjust_check_pos(new_id)` re-bases the check
    /// origin and the cached spheres by `block_offset(new, old)` (§3.8), so origins
    /// stay block-relative across a seam or a doorway.
    ///
    /// **When no cell claims the point** — `check_cell` NULL — §3.12.1(d)'s three
    /// arms, in order:
    ///
    /// 1. `sphere_path.step_down != 0` ⇒ `COLLIDED_TS`: you never step down out of
    ///    the world, indoors or out (§3.8's last bullet) — the flag covers the
    ///    probe insert only (§3.12.1(g), see [`Transition::commit_pick`]);
    /// 2. otherwise `LandDefs::adjust_to_outside` runs **only if
    ///    `(check_pos.objcell_id & 0xFFFF) < 0x100`** — the renormalisation is
    ///    guarded by an already-outdoor id; a zero id from it ⇒ `COLLIDED_TS`
    ///    (item CA4), else `adjust_check_pos(new id)`;
    /// 3. so an indoor id is re-written unchanged with a NULL cell, and
    ///    `validate_transition` adopts both: "**There is no arm anywhere on the
    ///    body's path that turns an indoor position into a landcell id.** A body
    ///    that was indoors one tick earlier is still indoors, or COLLIDED." The
    ///    next insert re-resolves the start cell from the id.
    ///
    /// (Until item DD the no-hit arm called `adjust_to_outside` for an indoor id
    /// — the arm §3.12.1(d) says does not exist, and the one that put a body
    /// mid-flight on the basement stair into the landcell `0xA9B40029`.)
    ///
    /// [`Transition::pick_cell`] is the scan; [`Transition::commit_pick`] the
    /// commit and the arms — split because §3.4 runs the other cells' collisions
    /// between them.
    fn pick_cell(&mut self) -> Option<u32> {
        let first = self.spheres.first().copied()?;
        let here = self.check.objcell.raw();
        let mut pick: Option<u32> = None;
        for id in &self.cells {
            let id = *id;
            let off = get_block_offset(here, id);
            let point = first.center - off;
            if is_outdoor_cell(id) {
                // `CLandCell::point_in_cell` — `find_terrain_poly` hit. Provisional:
                // the scan continues and the last outdoor hit survives.
                if self
                    .land
                    .cell(id)
                    .is_some_and(|c| c.terrain_poly(point).is_some())
                {
                    pick = Some(id);
                }
                continue;
            }
            let Some(ec) = self.land.env_cell(id) else {
                continue;
            };
            let local = ec.frame.global_to_local_vec(point - ec.frame.origin);
            if bsp::point_inside_cell(&ec.cell_bsp, local) {
                pick = Some(id);
                self.hits_interior_cell = true;
                break;
            }
        }
        pick
    }

    /// The commit half of [`Transition::pick_cell`]'s doc: `adjust_check_pos` on a
    /// hit, §3.12.1(d)'s three arms on none.
    fn commit_pick(&mut self, pick: Option<u32>) -> TransitionState {
        let here = self.check.objcell.raw();
        let Some(new) = pick else {
            // §3.12.1(d) arm 1, scoped by §3.12.1(g): `SPHEREPATH.step_down`
            // is up for exactly the PROBE insert of `CTransition::step_down`
            // and cleared unconditionally when `transitional_insert(5)` returns
            // — the confirming PLACEMENT insert runs with it clear and a NULL
            // pick there takes arms 2/3. And because a lift is ADJUSTED, which
            // never reaches this commit (see `insert_pass`), arm 1 means only:
            // the settled probe sphere's centre is claimed by no cell of the
            // array built around it — the body probed below the world, or off
            // the edge of loaded space. You never step down out of the world.
            if self.p_step_down {
                return Collided;
            }
            // Arm 2 (`render/camera.md` §3.13.3.1 item 3, A·R388; item CA4): an outdoor id is
            // renormalised by `LandDefs::adjust_to_outside` on a COPY; a zero id ends the
            // step COLLIDED (`Position::adjust_to_outside` answers false and leaves the
            // check position untouched, as the copy leaves retail's); otherwise
            // `adjust_check_pos(new id)` — the check position takes the renormalised id
            // and frame — and the spheres are re-cached.
            if is_outdoor_cell(here) {
                if !self.check.adjust_to_outside() {
                    return Collided;
                }
                self.cache_spheres();
            }
            // Item CV1 — §3.12.1 (d) arm 3: `check_cell := NULL`.
            self.check_cell_null = true;
            return Ok;
        };
        self.check_cell_null = false;
        if new == here {
            return Ok;
        }
        self.check.frame.origin += get_block_offset(new, here);
        self.check.objcell = LandcellId(new);
        self.cache_spheres();
        Ok
    }

    /// `CLandCell::add_all_outside_cells` (§3.8), reached from indoors through
    /// a `0xFFFFFFFF` portal (§3.12(d)/(e)): the outdoor grid resumes.
    fn add_all_outside_cells(&mut self) {
        // Item PE1 — §3.12 (d): "the body re-enters §3.8's outdoor 8-neighbourhood" —
        // `CLandCell::add_all_outside_cells`, the one body a dynamic's registration shares.
        super::outside_cells(self.check.objcell.raw(), &self.spheres, &mut self.cells);
    }

    /// `CLandCell::find_collisions` (§3.5/§3.9): terrain, then the cell's statics —
    /// or, for an interior id, `CEnvCell`'s (§3.12(a)).
    fn find_collisions(&mut self, cell_id: u32) -> TransitionState {
        let land = self.land;
        if !is_outdoor_cell(cell_id) {
            let state = match land.env_cell(cell_id) {
                Some(_) => self.find_env_collisions(cell_id),
                // Not resident: tracked by id, contributes nothing (§3.12(d)).
                None => Ok,
            };
            // Item PE1 — §3.12 (a): `CEnvCell::find_collisions` runs `find_env_collisions` and,
            // ONLY if that returns `OK_TS`, `CObjCell::find_obj_collisions` — the shadow-object
            // loop (the cell's statics and the dynamics registered in it, one loop).
            if state != Ok {
                return state;
            }
            return self.find_obj_collisions(cell_id);
        }
        let Some(cell) = land.cell(cell_id) else {
            // Not loaded: the id is tracked, the cell contributes nothing (§3.8).
            return Ok;
        };
        // §3.16.4 (item HB1): `CLandCell::find_env_collisions` calls
        // `check_entry_restrictions` FIRST, before the terrain polygons, and
        // returns its answer if it is not OK.
        let restriction_obj = cell.restriction_obj;
        if restriction_obj != 0 {
            let state = self.check_entry_restrictions(restriction_obj, Some(cell_id));
            if state != Ok {
                return state;
            }
        }
        let off = get_block_offset(self.check.objcell.raw(), cell_id);
        let low = self.low - off;

        // §3.5 step 4: "If the **block** is `ENTIRELY_WATER` and the object is neither
        // viewer nor missile: COLLIDED" — the BLOCK's classification (`world/cells.md`
        // §3.9(b): all 64 cells), never the cell's: an all-water cell inside a partly-water
        // block only sinks the body (item WA1). Missile is OBJECTINFO's `step_down`
        // (`!(state & MISSILE_PS)`, §3.3); viewer its `IS_VIEWER`.
        if cell.block_water_type() == super::Water::Entirely
            && !self.is_viewer
            && self.obj_step_down
            && cell.terrain_poly(low).is_some()
        {
            self.set_collision_normal(Vec3::Z);
            self.collided_env = true;
            self.refuse(Refusal::Environment);
            return Collided;
        }

        let mut state = Ok;
        if let Some(poly) = cell.terrain_poly(low) {
            let depth = cell.water_depth(low);
            let plane = poly.plane;
            let is_water = cell.water != super::Water::NotWater;
            let sphere = Sphere {
                center: self.spheres[0].center - off,
                radius: self.spheres[0].radius,
            };
            state = self.validate_walkable(sphere, plane, is_water, depth, cell_id);
            if state == Collided {
                return Collided;
            }
        }
        // §3.5: `CSortCell::find_collisions` — the cell's BUILDING (§3.9) …
        for k in 0..cell.statics.len() {
            if !cell.statics[k].building {
                continue;
            }
            // Item ST8: the object's own frames, its block's offset taken here.
            let off = off + cell.statics[k].shift(cell_id);
            match self.static_collision(&cell.statics[k], off, cell_id) {
                Ok => {}
                Collided => return Collided,
                other => state = other,
            }
        }
        // … then `CObjCell::find_obj_collisions`, the shadow-object loop (item PE1).
        // [DERIVED — `collision.md` §3.5 (item PE1): the land cell's chain terrain → building →
        // shadow objects states no OK gate between its steps; ours continues past every non-COLLIDED
        // result and keeps the last one.]
        match self.find_obj_collisions(cell_id) {
            Ok => {}
            Collided => return Collided,
            other => state = other,
        }
        state
    }

    /// **`CObjCell::find_obj_collisions` → `CPhysicsObj::FindObjCollisions` for
    /// the DYNAMIC objects in a cell** — `collision.md` §3.13's table, which
    /// §3.15 (A·R204) shows to be one row of the whole one: *there is no
    /// creature path*. In the code's order:
    ///
    /// | | test | result |
    /// |---|---|---|
    /// | skip | the mover itself, a parented child (§3.15.1; `INITIAL_PLACEMENT` never reaches this machine) | not tested |
    /// | 1 | target `ETHEREAL_PS` ∧ `IGNORE_COLLISIONS_PS` | `OK_TS` before any geometry — **silent** |
    /// | 2 | mover `IS_VIEWER_OI` ∧ target weenie `IsCreature()` | silent — the camera probe |
    /// | 3 | target `ETHEREAL_PS`, or an ethereal mover against a non-static | `step_down` → `OK_TS` outright; else `obstruction_ethereal = 1`, geometry tested, result downgraded to `OK_TS` and reported |
    /// | 4 | the player/PK exemption (§3.15.3): target `IsPlayer` ∧ mover `IS_PLAYER` ∧ neither impenetrable ∧ not both PK ∧ not both PK-lite | geometry skipped — **players walk through players** |
    /// | 5 | `is_creature := target MISSILE_PS ∨ IsCreature()` | handed to the sphere arm |
    /// | 6 | `HAS_PHYSICS_BSP_PS` → the parts' physics polygons; else the Setup's cylspheres, else spheres | [`Transition::dyn_shape_collision`] / [`Transition::shape_collision`] |
    /// | 7 | the recording tail, never under `step_down`: `STATIC_PS` → `collided_with_environment` unless CONTACT; else `add_object` (downgraded by `obstruction_ethereal`) | the step is rejected — **the body stops**, or slides (`step_sphere_up`) |
    ///
    /// **Row 1 needs BOTH bits** — `IGNORE_COLLISIONS_PS` alone does nothing,
    /// and the server sets it on the lifestone, the bind stone, the forge and
    /// nearly every NPC (§3.15.2's trap). `IGNORE_CREATURES_OI` is dead code
    /// in the client and not built.
    fn find_obj_collisions(&mut self, cell_id: u32) -> TransitionState {
        // **Item PE1 — ONE loop** (`collision.md` §3.12 (a), §3.9): the cell's shadow objects —
        // the statics §3.8.1 registered here (a land cell's building is `CSortCell`'s, tested
        // before this), then the dynamics.
        let land = self.land;
        let off = get_block_offset(self.check.objcell.raw(), cell_id);
        let statics: &[ShadowObj] = if is_outdoor_cell(cell_id) {
            land.cell(cell_id).map_or(&[], |c| c.statics.as_slice())
        } else {
            land.env_cell(cell_id).map_or(&[], |c| c.statics.as_slice())
        };
        let mut state = Ok;
        for entry in statics {
            if entry.building && is_outdoor_cell(cell_id) {
                continue;
            }
            // Item ST8: the object's own frames, its block's offset taken here.
            let (obj, off): (&StaticObj, Vec3) = (&entry.obj, off + entry.shift(cell_id));
            // §3.6: in the confirmation-probe mode every static's BSP takes `hits_walkable`;
            // only a COLLIDED answer matters there.
            if self.p_check_walkable {
                if self.static_collision(obj, off, cell_id) == Collided {
                    return Collided;
                }
                continue;
            }
            match self.static_collision(obj, off, cell_id) {
                Ok => {}
                Collided => return Collided,
                other => state = other,
            }
        }
        match self.find_dyn_collisions(cell_id) {
            Ok => state,
            other => other,
        }
    }

    /// The dynamics half of [`Transition::find_obj_collisions`]'s one loop.
    fn find_dyn_collisions(&mut self, cell_id: u32) -> TransitionState {
        // The list is borrowed from the landscape and the collision helpers take
        // `&mut self`, so the work is indexed rather than iterated.
        let n = self.land.dynamics(cell_id).len();
        if n == 0 {
            return Ok;
        }
        // §3.15.1's first skip: `insert_type == INITIAL_PLACEMENT_INSERT` — an
        // object entering the world collides with nothing (item CO5: the
        // placement's first probe, environment only).
        if self.insert == Insert::InitialPlacement {
            return Ok;
        }
        let off = get_block_offset(self.check.objcell.raw(), cell_id);
        let mut state = Ok;
        for i in 0..n {
            let obj = self.land.dynamics(cell_id)[i].clone();
            // §3.15.1's skips: the mover itself, a parented child.
            if obj.id != 0 && obj.id == self.mover.id {
                continue;
            }
            if obj.parent {
                continue;
            }
            // Row 1: both bits — return before touching any geometry.
            if obj.passes_silently() {
                continue;
            }
            // Row 2: the camera probe passes silently through any creature.
            if self.is_viewer && obj.weenie.creature {
                continue;
            }
            // Row 3: target `ETHEREAL_PS`, or (item RC2) mover
            // `object_info.ethereal` against a target without `STATIC_PS` — a
            // `0x414` corpse passes every body and is only reported.
            let ethereal = obj.is_ethereal() || (self.mover.ethereal && !obj.is_static());
            // Row 3's early-out, before the geometry: a step-down probe ignores
            // an ethereal obstruction entirely.
            if ethereal && self.p_step_down {
                continue;
            }
            // DERIVED: row 3 overwrites an ethereal target's result with OK and
            // the code below undoes the normal so the pass "leaves the sweep
            // exactly as it found it" — but a PERFECT_CLIP solve would already
            // have MOVED `check_pos` onto the leaf. Skipping the geometry keeps
            // that sentence true for the camera sweep, the only body with the bit.
            if ethereal && self.perfect_clip {
                continue;
            }
            // Row 4: the exemption — the ONLY pass-through between two live
            // bodies (§3.15.3's five clauses).
            let mw = self.mover.weenie;
            let tw = obj.weenie;
            let exempt = tw.player
                && mw.player
                && !mw.impenetrable
                && !tw.impenetrable
                && !(mw.pk && tw.pk)
                && !(mw.pklite && tw.pklite);
            if exempt {
                continue;
            }
            // Row 5.
            let is_creature = obj.is_creature();
            // `OBJECTINFO::missile_ignore(other)` (`collision.md` §3.14.3, item MS2) —
            // asked before each body arm's geometry: two missiles never collide; a
            // missile passes an ethereal object that has a weenie (every entry on this
            // list is a server object or the player, so every one has). `targetID` is
            // written only with 0 in the retail client (A·R279), so the creature filter
            // never fires: a missile stops on the FIRST non-ethereal creature in its
            // path, a bystander included.
            if obj.state & super::dyn_state::MISSILE != 0 {
                continue;
            }
            if self.mover.missile && obj.id != MISSILE_TARGET_ID && obj.is_ethereal() {
                continue;
            }
            // Row 3, the flag: `obstruction_ethereal = 1` while the geometry
            // runs — §3.15.4's dispatch takes its FIRST arm on it (a plain
            // overlap → `COLLIDED_TS`), so an ethereal target never climbs or
            // slides the candidate (item CO4). The sabotage keeps the pre-CO4
            // arm: the full family, which moved the candidate round a portal.
            self.obstruction_ethereal = ethereal && !self.ethereal_slides;
            // Row 6: the geometry.
            let mut hit = Ok;
            for s in &obj.shapes {
                let r = match s {
                    // §3.9's BSP arm as the door path carries it: the parts'
                    // physics polygons at their current pose, the overlap test.
                    Shape::Poly(_) => self.dyn_shape_collision(s, off),
                    // §3.15.4: the sphere/cylsphere family, shared verbatim
                    // with a BSP-less static — with the target's `is_creature`.
                    _ => self.shape_collision(s, off, cell_id, is_creature),
                };
                match r {
                    Ok => {}
                    other => {
                        hit = other;
                        break;
                    }
                }
            }
            self.obstruction_ethereal = false;
            if hit == Ok {
                continue;
            }
            if ethereal {
                // Row 3's downgrade: the result is overwritten with OK and only
                // reported — `COLLISIONINFO::add_object(target, OK_TS)`, the
                // touch on the record (item CO4: `touched`); the
                // `collision_normal_valid` is cleared first, so the
                // pass-through never touches velocity.
                self.collision_normal = None;
                if !self.touched.contains(&obj.id) {
                    self.touched.push(obj.id);
                }
                // `add_object(target, OK_TS)` — the entry `track_object_collision`
                // reads at step 23 (§3.7.1; item TOUCH1).
                self.collisions.push(CollidedObject {
                    id: obj.id,
                    state: obj.state,
                });
                continue;
            }
            // Row 7: the recording tail — never under `step_down` (the arms
            // above return OK there for a sphere target; a door's polygon arm
            // reaches here only on the ordinary insert).
            if obj.is_static() {
                if !self.contact {
                    self.collided_env = true;
                }
                self.refuse(Refusal::Environment);
            } else {
                self.blocked_by_object = Some(obj.id);
                // `add_object(target, result)` — the rejecting object is in
                // `collide_object[]` too (§3.3; item TOUCH1).
                self.collisions.push(CollidedObject {
                    id: obj.id,
                    state: obj.state,
                });
                // Item QM2: the centre the walk actually tested, expressed in
                // the check position's block frame (the shapes are stored in
                // the cell's, hence the `off` the geometry used).
                self.blocked_at = obj.shapes.first().map(|s| match s {
                    Shape::Sphere(sp) => sp.center + off,
                    Shape::Cyl { low_pt, .. } => *low_pt + off,
                    Shape::Poly(_) => off,
                });
                self.refuse(Refusal::Object);
            }
            if hit == Collided {
                return Collided;
            }
            state = hit;
        }
        state
    }

    /// One dynamic shape against the body — the geometry half of §3.13's rows 2
    /// and 3.
    ///
    /// Deliberately NOT [`Transition::shape_collision`]: that one is §3.9's
    /// *statics* dispatch, and its whole first arm hands a walkable face to the
    /// contact law so a body can stand on a boulder or step onto a dais. A door
    /// leaf is not ground. Retail reaches a door through
    /// `CPartArray::FindObjCollisions` → `CPhysicsPart::find_obj_collisions`,
    /// the per-part BSP walk, which answers *does the sweep touch this* and
    /// nothing about standing — so this is the overlap test alone.
    ///
    /// If a later item wants an object a body can climb onto, it is §5's open
    /// box and it wants its own reading, not this function widened.
    fn dyn_shape_collision(&mut self, shape: &Shape, off: Vec3) -> TransitionState {
        // The camera sweep reaches a door's part BSP through the same
        // `collide_with_pt` a static's does (`collision.md` §3.3.1).
        if self.path_clipped && !self.contact {
            return self.clip_shape(shape, off, false);
        }
        match shape {
            Shape::Poly(p) => self.blocked_by_solid(
                |s| {
                    let cp = p.closest_point(s.center);
                    let d = s.center - cp;
                    let len = d.length();
                    if len < s.radius - F_EPSILON {
                        Some(if len > 1e-6 { d / len } else { p.plane.normal })
                    } else {
                        None
                    }
                },
                off,
            ),
            Shape::Sphere(t) => {
                let t = *t;
                self.blocked_by_solid(
                    move |s| {
                        let d = s.center - t.center;
                        let len = d.length();
                        if len < s.radius + t.radius - F_EPSILON && len > 1e-6 {
                            Some(d / len)
                        } else {
                            None
                        }
                    },
                    off,
                )
            }
            Shape::Cyl {
                low_pt,
                radius,
                height,
                ..
            } => {
                let (lz, tz) = (low_pt.z, low_pt.z + height);
                let (lx, ly, r) = (low_pt.x, low_pt.y, *radius);
                self.blocked_by_solid(
                    move |s| {
                        if s.center.z + s.radius <= lz || s.center.z - s.radius >= tz {
                            return None;
                        }
                        let d = Vec3::new(s.center.x - lx, s.center.y - ly, 0.0);
                        let len = d.length();
                        if len < s.radius + r - F_EPSILON && len > 1e-6 {
                            Some(d / len)
                        } else {
                            None
                        }
                    },
                    off,
                )
            }
        }
    }

    /// `CEnvCell::find_env_collisions` (§3.12(a)) — the indoor cell's own answer,
    /// said as a diff against the landcell one above.
    ///
    /// The steps are §3.12(a)'s, in its order: entry restrictions
    /// ([`Transition::check_entry_restrictions`] — the housing barrier, §3.16,
    /// item HB1), `obstruction_ethereal = 0`, the no-geometry short-circuit, the
    /// **re-base of the path spheres into the cell's own frame at scale 1.0**,
    /// then the tree walk — [`Transition::tree_collision`], `bsp.md` §3.1's mode
    /// dispatcher, which is the SAME body a static's part tree takes (§3.9;
    /// item CO1) — then `collided_with_environment`.
    ///
    /// Then `CObjCell::find_obj_collisions` — §3.9's shadow-object loop,
    /// **unchanged** — over the cell's statics ([`Transition::static_collision`]),
    /// and *only* when the cell's own answer was `OK_TS`. **The `state == Ok`
    /// guard is the ordinary arm's, NOT the ground seek's.** §3.4's sweep carries
    /// ONE `walk_interp` budget across every tree the path touches, precisely so
    /// a higher polygon later in the walk can win (`bsp.md` §4) — and on retail a
    /// cell's statics are objects on the same loop, not a second pass gated on
    /// the first. Suppressing them once the cell's own BSP answered ADJUSTED
    /// means a body standing on a STATIC above a cell floor is dropped onto the
    /// cell floor by its own every-tick ground seek. That is the Holtburg
    /// basement staircase exactly: the treads are statics (`1190742`) and the
    /// basement floor is cell geometry three metres under them.
    ///
    /// The DYNAMIC objects standing in the cell — the door — arrive from the
    /// wire and are [`Transition::find_obj_collisions`]' loop, run by the
    /// caller after this one. The order is the same either way: cell BSP, then
    /// statics, then dynamics.
    fn find_env_collisions(&mut self, cell_id: u32) -> TransitionState {
        let land = self.land;
        let Some(ec) = land.env_cell(cell_id) else {
            return Ok;
        };
        // §3.16.4 (item HB1): `CEnvCell::find_env_collisions` calls
        // `check_entry_restrictions` FIRST, before the cell BSP, and returns its
        // answer if it is not OK. An EnvCell sets no normal (§3.12(b)'s
        // `mov eax,1; ret 4`); §3.7 synthesises `+Z` and the mover just stops.
        let restriction_obj = ec.restriction_obj;
        if restriction_obj != 0 {
            let state = self.check_entry_restrictions(restriction_obj, None);
            if state != Ok {
                return state;
            }
        }
        let off = get_block_offset(self.check.objcell.raw(), cell_id);
        let mut state = Ok;
        // §3.12(a) step 3.
        if ec.has_geometry && !self.spheres.is_empty() {
            let tree = TreeRef {
                bsp: &ec.physics_bsp,
                polys: &ec.polys,
                frame: &ec.frame,
                scale: 1.0,
                off,
            };
            state = self.tree_collision(&tree, cell_id, None, false);
            if state == Collided {
                return Collided;
            }
        }
        // The cell's statics are shadow objects: [`Transition::find_obj_collisions`] (item PE1).
        state
    }

    /// **`BSPTREE::find_collisions` — `bsp.md` §3.1's mode dispatcher, over ONE
    /// tree in ONE frame at ONE scale.** A cell calls it on its own physics
    /// tree at scale 1.0 (§3.12(a)); a static's part calls it on the part's
    /// tree in the part's frame at the object's scale (§3.9's
    /// `CGfxObj::find_obj_collisions`; item CO1). There is one body, which is
    /// what "the static collides through `find_collisions` over its own
    /// physics BSP" means.
    ///
    /// The path spheres are re-based into the tree's frame — `cache_localspace_sphere`,
    /// origin subtracted, rotated, **divided by the scale** — and everything
    /// that comes back out is rotated and **multiplied** by it (`bsp.md` §3.4:
    /// the sweep is divided by the caller's scale on the way in; the lift is
    /// scaled on the way out; the contact plane's `d` is multiplied by it).
    ///
    /// # Where this is reduced, and to what
    ///
    /// §3.1 has seven arms; the ones reached here:
    ///
    /// * **`check_walkable`** — `hits_walkable`, answering `COLLIDED_TS` when
    ///   there IS ground (the arm rejects the position that has it; §3.6's
    ///   confirmation probe consumes exactly that).
    /// * **`state & 8` (PATH_CLIPPED, the camera)** — `sphere_intersects_solid_poly`
    ///   then `collide_with_pt` (`collision.md` §3.3.1).
    /// * **`step_down`** — `bsp.md` §3.4 / §3.4.1's `step_sphere_down`: the
    ///   polygon seat ([`Transition::bsp_seat`]) on the vertical sweep — the
    ///   copy lifted straight up to tangency, `is_water 0`. It adopts the lift
    ///   directly and never goes through [`Transition::validate_walkable`]
    ///   (the TERRAIN law, §3.5): on a level floor the two agree exactly; on a
    ///   slope the BSP law rests the sphere TANGENT instead.
    /// * **`collide != 0`** — `bsp.md` §3.1.1, walk 2 of `collision.md` §3.9.4's
    ///   landing (item PB2): the same seat on the STEP'S MOTION — the copy of
    ///   the check sphere backed up along the step to tangency, `is_water 0`.
    ///   One law for a sphere, a cylsphere and a polygon: the cylsphere seat
    ///   with a plane in place of a cap.
    /// * **`collide == 0`** — `sphere_intersects_poly` with the step's motion,
    ///   per sphere. AIRBORNE: sphere 0's hit — the return OR the slot
    ///   (§3.1.2's neg poly) — is walk 1 (`set_collide` with the face's normal,
    ///   `z_for_landing`, ADJUSTED, nothing moved); sphere 1's is a COLLIDED.
    ///   CONTACT: sphere 0's front hit climbs (`step_up`) before the face is
    ///   called a wall; a one-sphere body then returns OK; sphere 1's front hit
    ///   is `slide_sphere`; a slot-only hit is `set_neg_poly_hit` (sphere 1 →
    ///   slide, sphere 0 → climb), consumed by `transitional_insert`.
    ///
    /// `who` is the static this tree belongs to, `None` for a cell. The
    /// recording tail is §3.15.2 row 7: a `STATIC_PS` target sets
    /// `collided_with_environment` **unless the mover has `CONTACT_OI`**; a
    /// cell's own tree sets it always (§3.12(a)).
    fn tree_collision(
        &mut self,
        t: &TreeRef<'_>,
        cell_id: u32,
        who: Option<(u32, u32)>,
        bldg_check: bool,
    ) -> TransitionState {
        if self.spheres.is_empty() {
            return Ok;
        }
        let base = t.off + t.frame.origin;
        let scale = t.scale;
        let to_local = |s: &Sphere| Sphere {
            center: t.frame.global_to_local_vec(s.center - base) / scale,
            radius: s.radius / scale,
        };
        let up = t.frame.global_to_local_vec(Vec3::Z);

        // Item RC1 — `physics/remote-objects.md` §3.4 / `bsp.md` §3.5: with
        // `insert_type == INITIAL_PLACEMENT` a cell's (and a building's) tree runs
        // `BSPTREE::placement_insert` instead of `find_collisions` — a sphere inside a
        // wall is PUSHED OUT, not refused.
        if self.insert == Insert::InitialPlacement {
            return self.placement_insert(t, bldg_check);
        }

        // `bsp.md` §3.1's FIRST arm, ahead of every other (item CR1):
        // `insert_type == PLACEMENT_INSERT` or `obstruction_ethereal` ⇒
        // `solid_check = bldg_check ? (hits_interior_cell == 0) : 1`; each of the
        // (at most 2) localspace spheres against `root->sphere_intersects_solid`;
        // a hit ⇒ `COLLIDED_TS`, else `OK_TS`. No landing walk, no seat, no
        // climb: a PLACEMENT insert never sets `collide`. Without it the
        // landing arm's PLACEMENT re-insert (§3.9.4 (4) step 3) re-ran walk 1 on
        // an airborne body, re-armed `collide`, and re-entered the landing arm
        // without end — the Drudge Hideout stack overflow.
        if self.insert == Insert::Placement || self.obstruction_ethereal {
            let solid_check = if bldg_check {
                !self.hits_interior_cell
            } else {
                true
            };
            for i in 0..self.spheres.len() {
                let s = to_local(&self.spheres[i]);
                if bsp::sphere_intersects_solid(t.bsp, t.polys, &s, solid_check) {
                    self.static_tail(who);
                    return Collided;
                }
            }
            return Ok;
        }

        // §3.1's `check_walkable != 0` arm, EXCLUSIVE: `BSPTREE::check_walkable`
        // copies the sphere, asks `root->hits_walkable`, and answers COLLIDED
        // when it HITS. Reading it as "OK means walkable" inverts the probe.
        if self.p_check_walkable {
            let s0 = to_local(&self.spheres[0]);
            return if bsp::hits_walkable(t.bsp, t.polys, &s0, up, self.walkable_allowance) {
                Collided
            } else {
                Ok
            };
        }

        // `bsp.md` §3.1's non-CONTACT arm with `state & 8` (PATH_CLIPPED) — the
        // camera sweep's whole answer from a tree. It REPLACES the landing and
        // wall walks below: `sphere_intersects_solid_poly` finds the first
        // polygon the sphere hits (both faces, the `r − F_EPSILON` band) and
        // `collide_with_pt` answers it — reject the step, or with
        // `PERFECT_CLIP_OI` bisect onto the contact (`adjust_to_plane`, §3.6).
        if self.path_clipped && !self.contact && !self.p_step_down {
            let from = self.curr_centres();
            for (i, fc) in from.iter().enumerate() {
                let s = to_local(&self.spheres[i]);
                let (_, hit) =
                    bsp::sphere_intersects_solid_poly(t.bsp, t.polys, &s, s.radius, false);
                let Some(idx) = hit else { continue };
                let poly = &t.polys[idx as usize];
                let f = t.frame.global_to_local_vec(*fc - base) / scale;
                let normal = t.frame.local_to_global_vec(poly.plane.normal);
                // Item CV1 — `collision.md` §3.3.2: `BSPTREE::adjust_to_plane` over the
                // whole tree, seeded analytically on the polygon hit, re-seeding on each.
                let r = self.clip_or_collide(normal, true, || {
                    let c = bsp::adjust_to_plane(t.bsp, t.polys, &s, f, idx)?;
                    Some(t.frame.local_to_global_vec(c - s.center) * scale)
                });
                if r == Collided {
                    if let Some(w) = who {
                        self.blocked_by_static.get_or_insert(w);
                    }
                }
                return r;
            }
            return Ok;
        }

        // `motion` — the step's motion in cell space,
        // `localspace_sphere[0].centre − localspace_curr_center[0]`, computed
        // ONCE at the top and used by every arm below (§3.1, A·R232): the vector
        // `pos_hits_sphere` tests and the vector the landing's seat backs the
        // copy up along.
        let motion = t
            .frame
            .global_to_local_vec(self.spheres[0].center - self.curr_center(0))
            / scale;
        let s0 = to_local(&self.spheres[0]);
        if self.p_step_down {
            // `bsp.md` §3.4 / §3.4.1: the ground-seek's seat — the sweep
            // `−step_down_amt · walk_interp` along the tree's up, DIVIDED by the
            // caller's scale; the copy is lifted straight up to tangency.
            let sweep = self.sweep(up) / scale;
            return self.bsp_seat(t, cell_id, &s0, sweep, up);
        }
        if self.collide {
            // `bsp.md` §3.1.1 — THE SEAT, walk 2 of `collision.md` §3.9.4's
            // landing (item PB2): a copy of the CHECK sphere and the step's own
            // motion; every walkable polygon the copy penetrates backs it up
            // ALONG THE MOTION to tangency. Not found ⇒ `OK_TS`, nothing
            // written — the insert arm then refuses with walk 1's normal.
            return self.bsp_seat(t, cell_id, &s0, motion, up);
        }

        // §3.1's `collide == 0` arms, on `sphere_intersects_poly` with the step's
        // motion. `pos_hits_sphere` writes the polygon SLOT on any band hit and
        // returns the hit only when `motion·N < 0` (§3.1.2) — so the slot alone
        // names a polygon the sphere overlaps while moving away from or along
        // its front: the "neg poly". `front` implies the slot.
        fn poly_hit(t: &TreeRef<'_>, probe: &Sphere, motion: Vec3) -> (bool, Option<u16>) {
            let mut slot = None;
            let front = bsp::sphere_intersects_poly(t.bsp, t.polys, probe, motion, &mut slot);
            (front, slot)
        }
        let normal_of = |idx: u16| {
            t.frame
                .local_to_global_vec(t.polys[idx as usize].plane.normal)
        };
        let (front0, slot0) = poly_hit(t, &s0, motion);
        if !self.contact {
            // AIRBORNE — walk 1 of §3.9.4's landing: the return OR the slot is
            // one hit; `set_collide` with the polygon's global normal,
            // `walkable_allowance := z_for_landing`, ADJUSTED, nothing moved.
            // A neg poly LANDS too (a body rising into a floor's underside):
            // walk 2 refuses it under the band and the arm bounces it off N.
            if let Some(idx) = slot0 {
                let n = normal_of(idx);
                self.set_collide(n);
                self.walkable_allowance = consts::Z_FOR_LANDING;
                if trace_on() {
                    eprintln!(
                        "      [transition] bsp walk 1: set_collide n {n:?} (front {front0}) — nothing moved"
                    );
                }
                return Adjusted;
            }
            // "2nd sphere hit, either way → set_collision_normal(global N);
            // return COLLIDED_TS".
            if self.spheres.len() > 1 {
                let s1 = to_local(&self.spheres[1]);
                if let Some(idx) = poly_hit(t, &s1, motion).1 {
                    self.set_collision_normal(normal_of(idx));
                    self.static_tail(who);
                    return Collided;
                }
            }
            return Ok;
        }
        // CONTACT: sphere 0's front-face hit tries to climb before anything
        // else — `BSPTREE::step_sphere_up`: `CTransition::step_up`, else
        // `SPHEREPATH::step_up_slide` (item CL2, `collision.md` §3.9.1).
        if let (true, Some(idx)) = (front0, slot0) {
            let n = normal_of(idx);
            // Item FX3 — `collision.md` §3.9.1: `CTransition::step_up(n)` ⇒ `OK_TS`.
            if self.step_up(n) {
                return Ok;
            }
            let r = self.step_up_slide();
            if r == Collided {
                self.static_tail(who);
            }
            return r;
        }
        // "num_sphere < 2 → OK_TS": a one-sphere body records no neg-poly hit.
        if self.spheres.len() < 2 {
            return Ok;
        }
        let s1 = to_local(&self.spheres[1]);
        let (front1, slot1) = poly_hit(t, &s1, motion);
        if let (true, Some(idx)) = (front1, slot1) {
            // "2nd sphere hit → BSPTREE::slide_sphere" — §3.6.1's terminal on
            // the face's normal.
            let r = self.slide_sphere(normal_of(idx));
            if r == Collided {
                self.static_tail(who);
            }
            return r;
        }
        // §3.1.2's two slot arms, sphere 1 first: `set_neg_poly_hit(0, N₁)` (the
        // upper sphere — slide), else `set_neg_poly_hit(1, N₀)` (the lower — a
        // climb); `OK_TS` either way. `transitional_insert` consumes them.
        if let Some(idx) = slot1 {
            self.set_neg_poly_hit(false, normal_of(idx));
            return Ok;
        }
        if let Some(idx) = slot0 {
            self.set_neg_poly_hit(true, normal_of(idx));
            return Ok;
        }
        Ok
    }

    /// **The polygon seat, both callers** — `bsp.md` §3.1.1 (the landing:
    /// `offset` = the step's motion) and §3.4.1 (the ground-seek: `offset` =
    /// the vertical sweep), item PB2. `find_walkable` moves a COPY of `sphere`
    /// in place along `offset` to tangency with the last polygon it accepts
    /// (`adjust_sphere_to_plane`'s budget, §3.7 — the landing's back-up is
    /// along the step, never along the normal). On `found`:
    /// `add_offset_to_check_pos(scale · R · (copy − sphere))` — the touched-cell
    /// array invalidated, the global spheres shifted; the polygon's plane
    /// `Plane::localtoglobal`'d with `d × scale`; **`set_contact_plane(·,
    /// is_water = 0)`** — the literal both BSP seats write, where the sphere /
    /// cylsphere seats write 1; the cell id; `set_walkable` with the LIFTED
    /// copy; `ADJUSTED_TS`. Not found ⇒ `OK_TS`, nothing written.
    fn bsp_seat(
        &mut self,
        t: &TreeRef<'_>,
        cell_id: u32,
        sphere: &Sphere,
        offset: Vec3,
        up: Vec3,
    ) -> TransitionState {
        let Some(w) = bsp::find_walkable(
            t.bsp,
            t.polys,
            sphere,
            offset,
            up,
            self.walkable_allowance,
            self.walk_interp,
        ) else {
            return Ok;
        };
        let poly = &t.polys[w.poly as usize];
        let n = t.frame.local_to_global_vec(poly.plane.normal);
        // `Plane::localtoglobal`, its `d` multiplied by the scale:
        // n_g = R n_l, d_g = d_l·s − n_g · (block_off + origin).
        let base = t.off + t.frame.origin;
        let global = Plane::new(n, poly.plane.d * t.scale - n.dot(base));
        let delta = t.frame.local_to_global_vec(w.center - sphere.center) * t.scale;
        if trace_on() {
            eprintln!(
                "      [transition] bsp seat ({}): offset {offset:?} copy {:?} -> {:?} delta {delta:?} wi {:.6}",
                if self.collide { "landing" } else { "step_down" },
                sphere.center,
                w.center,
                w.walk_interp
            );
        }
        self.walk_interp = w.walk_interp;
        self.add_offset_to_check_pos(delta);
        self.set_contact_plane(global, cell_id, false);
        self.set_walkable(
            poly.clone(),
            Sphere {
                center: w.center,
                radius: sphere.radius,
            },
            up,
            cell_id,
            *t.frame,
            t.scale,
        );
        Adjusted
    }

    /// §3.15.2 row 7's recording tail for a tree's refusal: a `STATIC_PS`
    /// target sets `collided_with_environment` **unless the mover has
    /// `CONTACT_OI`**; a cell's own tree sets it always (§3.12(a)); the static
    /// is named for the harness.
    /// **`BSPTREE::placement_insert`** (`physics/bsp.md` §3.5, `physics/remote-objects.md`
    /// §3.4): at most 20 passes. Each tests sphere 0, then sphere 1, with
    /// `sphere_intersects_solid_poly` under `solid_check` (`bldg_check ?
    /// !hits_interior_cell : 1`). A recorded polygon → `adjust_to_placement_poly`:
    /// `dist = N·centre + d`, `target = +r`, negated when the leaf reported the centre
    /// in solid and again when `dist ≤ 0` (both only under `solid_check`), BOTH spheres
    /// moved by `(target − dist)·N`, the radius reset; a solid hit with no polygon →
    /// the working radius doubled. A clean pass: `OK` if nothing moved, else the
    /// accumulated centre delta (local → global) onto `check_pos` and `ADJUSTED`; the
    /// twentieth pass without clearing → `COLLIDED`.
    fn placement_insert(&mut self, t: &TreeRef<'_>, bldg_check: bool) -> TransitionState {
        let solid_check = if bldg_check {
            !self.hits_interior_cell
        } else {
            true
        };
        let base = t.off + t.frame.origin;
        let scale = t.scale;
        let n = self.spheres.len().min(2);
        let mut local: Vec<Sphere> = (0..n)
            .map(|i| {
                let s = &self.spheres[i];
                Sphere {
                    center: t.frame.global_to_local_vec(s.center - base) / scale,
                    radius: s.radius / scale,
                }
            })
            .collect();
        let mut delta = Vec3::ZERO;
        let mut adjusted = false;
        let mut mult = 1.0f32;
        for _ in 0..20 {
            let mut hit = None;
            for (i, s) in local.iter().enumerate() {
                // Item TP6 — `bsp.md` §3.2 (A·R416): the working radius widens only the
                // node straddle; the leaf's polygon test uses the sphere's own radius.
                let (solid, poly) = bsp::sphere_intersects_solid_poly(
                    t.bsp,
                    t.polys,
                    s,
                    s.radius * mult,
                    solid_check,
                );
                if solid || poly.is_some() {
                    hit = Some((i, solid, poly));
                    break;
                }
            }
            match hit {
                None => {
                    if !adjusted {
                        return Ok;
                    }
                    let g = t.frame.local_to_global_vec(delta * scale);
                    self.add_offset_to_check_pos(g);
                    return Adjusted;
                }
                Some((i, solid, Some(p))) => {
                    let Some(poly) = t.polys.get(p as usize) else {
                        break;
                    };
                    let c = local[i].center;
                    let dist = poly.plane.dist(c);
                    let mut target = local[i].radius;
                    if solid_check {
                        if solid {
                            target = -target;
                        }
                        if dist <= 0.0 {
                            target = -target;
                        }
                    }
                    let mv = poly.plane.normal * (target - dist);
                    for s in local.iter_mut() {
                        s.center += mv;
                    }
                    delta += mv;
                    adjusted = true;
                    mult = 1.0;
                }
                Some((_, _, None)) => mult *= 2.0,
            }
        }
        self.static_tail(None);
        Collided
    }

    fn static_tail(&mut self, who: Option<(u32, u32)>) {
        if who.is_none() || !self.contact {
            self.collided_env = true;
        }
        self.refuse(Refusal::Environment);
        if let Some(w) = who {
            self.blocked_by_static.get_or_insert(w);
        }
    }

    /// **`CPhysicsObj::FindObjCollisions` for a STATIC target** — `collision.md`
    /// §3.9's dispatch, item CO1:
    ///
    /// ```text
    /// target has HAS_PHYSICS_BSP_PS (0x10000):
    ///     CPartArray::FindObjCollisions -> per part:
    ///         cache_localspace_sphere (path spheres into the part frame, /scale)
    ///         if some path sphere overlaps the part's PHYSICS SPHERE:
    ///             BSPTREE::find_collisions(physics BSP)     [bsp.md 3.1]
    /// elif target setup has cylspheres: per cylsphere: CCylSphere::intersects_sphere
    /// elif target setup has spheres:    per sphere:    CSphere::intersects_sphere
    /// else: no geometry - no collision
    /// ```
    ///
    /// The part arm is [`Transition::tree_collision`] — the same body the cell's
    /// own tree takes — and the sphere/cylsphere arm is
    /// [`Transition::shape_collision`]. The recording tail on a non-OK result
    /// is §3.15.2 row 7's `STATIC_PS` case (`collided_with_environment`; the
    /// object named beside it for the harness).
    fn static_collision(&mut self, obj: &StaticObj, off: Vec3, cell_id: u32) -> TransitionState {
        // Item RC1 — `collision.md` §3.15.1 / `remote-objects.md` §3.3 step 1: the
        // INITIAL_PLACEMENT probe skips every OBJECT (a static is a `CPhysicsObj`);
        // only the cells and the buildings (`CSortCell`'s `placement_insert`) are
        // tested.
        if self.insert == Insert::InitialPlacement && !obj.building {
            return Ok;
        }
        let who = Some((obj.did, obj.index));
        let mut state = Ok;
        if obj.has_physics_bsp() {
            for part in &obj.parts {
                // §3.9: the part's PHYSICS SPHERE prunes the walk — "if some
                // path sphere overlaps" it, in the part's own space.
                if let Some(ps) = part.geom.sphere {
                    let touches = self.spheres.iter().any(|s| {
                        let l = part.to_local(s, off);
                        let d = l.radius + ps.radius;
                        (l.center - ps.center).length_squared() <= d * d
                    });
                    if !touches {
                        continue;
                    }
                }
                let tree = TreeRef {
                    bsp: &part.geom.bsp,
                    polys: &part.geom.polys,
                    frame: &part.frame,
                    scale: part.scale,
                    off,
                };
                match self.tree_collision(&tree, cell_id, who, obj.building) {
                    Ok => {}
                    Collided => return Collided,
                    other => state = other,
                }
            }
            return state;
        }
        for sh in &obj.shapes {
            match self.shape_collision(sh, off, cell_id, false) {
                Ok => {}
                Collided => {
                    // §3.15.2 row 7, the STATIC_PS tail: the environment flag
                    // unless the mover has CONTACT_OI; the static named.
                    if !self.contact {
                        self.collided_env = true;
                    }
                    self.refuse(Refusal::Environment);
                    self.blocked_by_static.get_or_insert((obj.did, obj.index));
                    return Collided;
                }
                other => state = other,
            }
        }
        state
    }

    /// **The contact law** — `OBJECTINFO::validate_walkable` (§3.5).
    ///
    /// `sphere` and `plane` are in the *cell's* block frame; `depth` is the cell's
    /// water depth, which is added into the height so a swimming body stands that far
    /// **below** the terrain surface.
    ///
    /// The adjustment pushes the body out along **z only**, which is what puts the
    /// first sphere's bottom exactly on the plane — and therefore the origin exactly
    /// `standing_offset` above it.
    pub fn validate_walkable(
        &mut self,
        sphere: Sphere,
        plane: Plane,
        is_water: bool,
        depth: f32,
        cell_id: u32,
    ) -> TransitionState {
        let bottom = sphere.center - Vec3::new(0.0, 0.0, sphere.radius);
        let dist = plane.dist(bottom) + depth;
        let allows_contact = self.p_step_down || !self.on_walkable || plane.is_walkable();
        // §3.5 PRECISION (A·R533, item SLOPE1): the return slot is seeded OK at
        // entry; the contact arm of the penetrating case is the ONLY store of
        // ADJUSTED; COLLIDED is returned only by the `check_walkable` probe test
        // and the step-down budget refusal. Every other path — the touching arm,
        // the contact arm, and a STANDING body (ON_WALKABLE, not step_down)
        // penetrating a polygon with `N.z < floor_z` — falls through ONE shared
        // tail (the collision normal + environment flag, gated on `!CONTACT &&
        // !step_down`) and returns the slot. So the standing / too-steep arm
        // answers OK with no plane, no push and, while CONTACT is held, no
        // normal: `transitional_insert`'s ground seek + `edge_slide` (§3.4 /
        // §3.6.1) decide the step — a slide along the bank, not a stop. There
        // is no `|N.z| < ε` wall arm in the body.
        let mut slot = Ok;

        if dist >= -F_EPSILON {
            if dist > F_EPSILON {
                return Ok; // airborne over this polygon
            }
            // Touching (|dist| ≤ ε).
            if allows_contact {
                self.set_contact_plane(plane, cell_id, is_water);
            }
        } else {
            // Penetrating.
            if self.p_check_walkable {
                // "Is there ground close under this spot, without moving" — the
                // probe form reports the hit instead of adjusting (§3.6).
                return Collided;
            }
            if allows_contact {
                self.set_contact_plane(plane, cell_id, is_water);
                let zfix = dist / plane.normal.z;
                if self.p_step_down {
                    // The step-down budget: a probe that would have to lift the
                    // body back above where it started is COLLIDED — you cannot
                    // step *down* onto ground above you (§3.5/§3.6).
                    // §4: a lift that consumes the whole sweep leaves `walk_interp`
                    // at exactly 0 and FREEZES the choice — nothing later may be
                    // taken. Said here because this budget divides by it, and a
                    // NaN fails both halves of the reject below and so reads as
                    // ACCEPT.
                    if self.step_down_amt * self.walk_interp == 0.0 {
                        return Collided;
                    }
                    let wi = (1.0 - (-1.0 / (self.step_down_amt * self.walk_interp)) * zfix)
                        * self.walk_interp;
                    if wi >= self.walk_interp || wi < -0.1 {
                        return Collided;
                    }
                    self.walk_interp = wi;
                }
                // Push OUT along z, exactly onto the plane — and on to the
                // shared tail: an AIRBORNE body (CONTACT clear) landing by
                // penetration gets the collision normal + environment flag on
                // this validation, not only on the re-insert.
                self.check.frame.origin.z -= zfix;
                self.cache_spheres();
                slot = Adjusted;
            }
        }

        // The shared tail.
        if !self.contact && !self.p_step_down {
            self.set_collision_normal(plane.normal);
            self.collided_env = true;
            self.refuse(Refusal::Environment);
        }
        slot
    }

    /// **§3.9's sphere/cylsphere contact family** — the arm a static WITHOUT a
    /// physics BSP takes (`CSphere::` / `CCylSphere::intersects_sphere`; shared
    /// verbatim with dynamic objects, §3.15.4). A static's POLYGONS are never
    /// here: they are its parts' trees, walked by [`Transition::tree_collision`]
    /// (item CO1 retired the flattened-polygon arm that used to sit beside it).
    ///
    /// §3.15.4's dispatch on the path state, in its order: PLACEMENT / ethereal —
    /// a plain overlap; `step_down` — `step_sphere_down`, the probe's sweep against
    /// the target's top ([`Transition::probe_cap`]); `check_walkable` — a plain
    /// overlap → `COLLIDED_TS` (item CL2); the camera (`PATH_CLIPPED`) —
    /// `collide_with_point`; a walking body (CONTACT / ON_WALKABLE) —
    /// `step_sphere_up`: the dz refusal slides around it; a climb is `step_up`,
    /// else `SPHEREPATH::step_up_slide` (item CL2); an airborne body — `land_on_sphere` /
    /// `land_on_cylinder` (`collision.md` §3.9.4, item LD1: walk 1 RECORDS —
    /// [`Transition::land_on_sphere`] / [`Transition::land_on_cylinder`]);
    /// and, between `step_down` and the walking body, **the `collide` arm**
    /// (walk 2 SEATS, walk 3 CLEARS — [`Transition::collide_arm_sphere`] /
    /// [`Transition::collide_arm_cyl`]; `OK_TS` at once for a creature in the
    /// sphere overload alone).
    fn shape_collision(
        &mut self,
        shape: &Shape,
        off: Vec3,
        cell_id: u32,
        is_creature: bool,
    ) -> TransitionState {
        // §3.15.4: "You cannot stand on a creature" — the `is_creature` flag's
        // only consumers are the step-down and landing arms' short-circuits,
        // in the SPHERE overload alone: during a downward probe a creature or a
        // missile is simply not there.
        if self.p_step_down && is_creature && matches!(shape, Shape::Sphere(_)) {
            return Ok;
        }
        // The camera sweep: PATH_CLIPPED without CONTACT takes the point solver
        // (`collision.md` §3.3.1).
        if self.path_clipped && !self.contact && !self.p_step_down {
            return self.clip_shape(shape, off, true);
        }
        // §3.15.4's dispatch, first row: `insert_type == PLACEMENT_INSERT` or
        // `obstruction_ethereal` ⇒ a PLAIN OVERLAP → `COLLIDED_TS`. No climb,
        // no slide, nothing moves the candidate; §3.13 row 2's caller then
        // overwrites the result with `OK_TS` and records the touch (item CO4).
        if self.obstruction_ethereal || self.insert == Insert::Placement {
            return self.plain_overlap(shape, off);
        }
        // **Item CL2** — §3.15.4's THIRD row, after PLACEMENT and `step_down` (whose arm is
        // the shape match below; the two flags are never up together — `check_walkable`'s
        // probe runs after `step_down` has lowered its own): `sphere_path.check_walkable` ⇒
        // the same plain overlap → `COLLIDED_TS`, so a footprint probe over a boulder or a
        // well rim answers "ground under here".
        if self.p_check_walkable && !self.p_step_down {
            return self.plain_overlap(shape, off);
        }
        let Some(s0) = self.spheres.first().copied() else {
            return Ok;
        };
        let s0 = Sphere {
            center: s0.center - off,
            radius: s0.radius,
        };
        // §3.15.4's fourth row — `sphere_path.collide`: the landing's walk 2
        // (the seat) and walk 3 (the clear), after the `step_down` and
        // `check_walkable` arms and before the walking body's `step_sphere_up`
        // (`collision.md` §3.9.4 (3), item LD1). The flag is never up inside
        // a probe (the insert arm clears it before any probe runs).
        if self.collide && !self.p_step_down {
            return match shape {
                Shape::Poly(_) => Ok,
                Shape::Sphere(t) => self.collide_arm_sphere(*t, off, cell_id, is_creature),
                Shape::Cyl {
                    low_pt,
                    radius,
                    height,
                    ..
                } => self.collide_arm_cyl(*low_pt, *radius, *height, off, cell_id),
            };
        }
        match shape {
            // A polygon is a part tree's, never a shape's (§3.9). Nothing
            // constructs one here; the door path (`dyn_shape_collision`) has
            // its own arm.
            Shape::Poly(_) => Ok,
            Shape::Sphere(t) => {
                let t = *t;
                // The point of the target's surface under the probe's centre,
                // and the target's normal there — `CSphere::step_sphere_down`'s
                // hit surface, whose direction must pass `is_walkable_allowable`.
                let dxy = Vec3::new(s0.center.x - t.center.x, s0.center.y - t.center.y, 0.0);
                let under = (dxy.length_squared() < t.radius * t.radius).then(|| {
                    let p = t.center
                        + dxy
                        + Vec3::Z * (t.radius * t.radius - dxy.length_squared()).sqrt();
                    let n = (p - t.center) / t.radius;
                    (p, n)
                });
                if self.p_step_down {
                    if self.cap_footprint_probe {
                        // CO1's reading (the sabotage): a centre over the cap.
                        let Some((p, n)) = under else { return Ok };
                        if n.z <= self.walkable_allowance {
                            return Ok;
                        }
                        return self.probe_cap(s0, p, n, cell_id);
                    }
                    return self.sphere_step_down(t, off, cell_id);
                }
                // §3.9.1 step 4: `CSphere::collides_with_sphere(disp, radsum)` —
                // `|disp|² ≤ radsum²`, on the CHECK candidate's sphere 0, then
                // (on a miss, with two spheres) sphere 1.
                let Some(index) = self.family_hit(off, |s| {
                    let radsum = (t.radius + s.radius) - F_EPSILON;
                    (s.center - t.center).length_squared() <= radsum * radsum
                }) else {
                    return Ok;
                };
                // §3.15.4's last row — an AIRBORNE body: `land_on_sphere`
                // (§3.9.4 (1)), walk 1 of the landing; no `is_creature` test.
                if !self.contact {
                    return self.land_on_sphere(t.center, off);
                }
                let s = self.path_sphere(index, off);
                let disp = s.center - t.center;
                let radsum = (t.radius + s.radius) - F_EPSILON;
                // §3.9.1: "the family inlines `global_curr_center[index] −
                // this.center`" — the radial at the centre the body HAD when
                // the quantum began, never at the candidate; unnormalised here
                // (`step_sphere_up` hands it to `step_up` as it is; the
                // `slide_sphere` wrappers normalise it).
                let curr = self.normal_centre(index, off);
                let radial = curr - t.center;
                self.normal_from = Some((curr + off, self.normal_at_candidate, index));
                self.contact_family(
                    radial,
                    index,
                    // `CSphere::step_sphere_up`'s climb: `(F_EPSILON + radsum) − disp.z`.
                    (F_EPSILON + radsum) - disp.z,
                    None,
                )
            }
            Shape::Cyl {
                low_pt,
                radius,
                height,
                rot,
            } => {
                let top = low_pt.z + height;
                let radial =
                    ((s0.center.x - low_pt.x).powi(2) + (s0.center.y - low_pt.y).powi(2)).sqrt();
                // The top cap under the probe's centre: the hit surface is the
                // cap, direction +Z.
                let under = (radial <= *radius)
                    .then(|| (Vec3::new(s0.center.x, s0.center.y, top), Vec3::Z));
                if self.p_step_down {
                    if self.cap_footprint_probe {
                        // CO1's reading (the sabotage): a centre over the cap.
                        let Some((p, n)) = under else { return Ok };
                        return self.probe_cap(s0, p, n, cell_id);
                    }
                    return self.cyl_step_down(*low_pt, *radius, *height, off, cell_id);
                }
                let (lp, r, height) = (*low_pt, *radius, *height);
                let h = height * 0.5;
                // §3.9.1 step 4: `CCylSphere::collides_with_sphere` — the XY
                // gate `disp.x² + disp.y² ≤ radsum²` and the cap band
                // `|h − disp.z| ≤ (sphere.radius − F_EPSILON) + h`, with
                // `radsum = (cyl.radius − F_EPSILON) + sphere.radius`; sphere 0,
                // then sphere 1 on a miss.
                let Some(index) = self.family_hit(off, |s| {
                    let disp = s.center - lp;
                    let radsum = (r - F_EPSILON) + s.radius;
                    disp.x * disp.x + disp.y * disp.y <= radsum * radsum
                        && (h - disp.z).abs() <= (s.radius - F_EPSILON) + h
                }) else {
                    return Ok;
                };
                let s = self.path_sphere(index, off);
                let disp = s.center - lp;
                let radsum = (r - F_EPSILON) + s.radius;
                // §3.15.4's last row — an AIRBORNE body: `land_on_cylinder`
                // (§3.9.4 (2)), walk 1 of the landing, `normal_of_collision`
                // at index 0 with sphere 0's `radsum`.
                if !self.contact {
                    let radsum0 = (r - F_EPSILON) + s0.radius;
                    return self.land_on_cylinder(lp, radsum0, off);
                }
                // `CCylSphere::normal_of_collision`: `v = global_curr_center[index]
                // − low_pt`; radially outside ⇒ the SIDE normal `(v.x, v.y, 0)`
                // (z forced to zero, not normalised); inside ⇒ a CAP hit,
                // `(0,0,−1)` when the vertical MOTION `disp.z − v.z` is
                // upward, else `(0,0,+1)`. Its `int` return has no consumer.
                let curr = self.normal_centre(index, off);
                let v = curr - lp;
                // (The sabotage reads the XY radial at the candidate outright:
                // a penetrating candidate is radially INSIDE, which §3.9.1's
                // body would call a cap hit — the pre-CO3 reading took the
                // wall's radial there, and that is the catch it reproduces.)
                let n = if self.normal_at_candidate || radsum * radsum < v.x * v.x + v.y * v.y {
                    Vec3::new(v.x, v.y, 0.0)
                } else if disp.z - v.z > 0.0 {
                    -Vec3::Z
                } else {
                    Vec3::Z
                };
                self.normal_from = Some((curr + off, self.normal_at_candidate, index));
                self.contact_family(
                    n,
                    index,
                    // `CCylSphere::step_sphere_up`'s climb: `(sphere.radius +
                    // cyl.height) − disp.z` — NO epsilon (§3.15.4, corrected).
                    (s.radius + height) - disp.z,
                    // §3.9.1: the cylsphere climb normal is normalised, then
                    // rotated through the TARGET's own `Position` (item LG2, U54).
                    Some(*rot),
                )
            }
        }
    }

    /// `CSphere::step_sphere_down` / `CCylSphere::step_sphere_down` (§3.9): the
    /// downward probe against the target's surface at the point `p` under the
    /// probe with the target's direction `n` there — "set a contact plane
    /// TANGENT to the target at the hit point … and consume `walk_interp`
    /// budget". The sweep and the budget are `bsp.md` §3.4's, the same
    /// `adjust_sphere_to_plane` a polygon takes, over the tangent plane; the
    /// standing on a well rim, a barrel lid or a boulder is this and nothing
    /// else — a body BELOW the cap is not lifted onto it by the ordinary
    /// insert, only by a sweep that reaches it (a climb is `step_up`'s sweep).
    /// **`CCylSphere::step_sphere_down`** — `collision.md` §3.9.2 (A·R209),
    /// term for term. Everything it reads is the CHECK candidate: the gate is
    /// `collides_with_sphere` (§3.9.1's XY disc with
    /// `radsum = (cyl.radius − F_EPSILON) + sphere.radius` **and** the cap
    /// band) on sphere 0, then — on a miss with two spheres — sphere 1 with
    /// `radsum` REUSED; the lift is `cyl.height + sphere.radius − disp.z`
    /// (the same expression as `step_sphere_up`'s dz, no horizontal term); the
    /// budget scale `step_down_amt · walk_interp` is a DENOMINATOR; the plane
    /// normal is the literal `(0,0,1)`; there is NO walkable test;
    /// `is_water = 1`; the plane's cell is the check candidate's frame.
    /// "A cylsphere's top is FLAT": a body overlapping the rim from outside is
    /// lifted the full cap height and may overhang by up to `r − ε`.
    fn cyl_step_down(
        &mut self,
        low_pt: Vec3,
        radius: f32,
        height: f32,
        off: Vec3,
        cell_id: u32,
    ) -> TransitionState {
        let s0 = self.path_sphere(0, off);
        let disp = s0.center - low_pt;
        let radsum = (radius - F_EPSILON) + s0.radius;
        let h = height * 0.5;
        let hits = |s: &Sphere| {
            let d = s.center - low_pt;
            d.x * d.x + d.y * d.y <= radsum * radsum
                && (h - d.z).abs() <= (s.radius - F_EPSILON) + h
        };
        let radial = (disp.x * disp.x + disp.y * disp.y).sqrt();
        let mut report = SeatReport {
            body: 1,
            radial,
            radsum,
            scale: self.step_down_amt * self.walk_interp,
            lift: 0.0,
            walk_interp: self.walk_interp,
            normal: Vec3::Z,
            is_water: true,
            outcome: 4,
        };
        // The second path sphere is a GATE only: the arithmetic below stays
        // sphere 0's (§3.9.2, DERIVED for unequal spheres).
        if !hits(&s0) && !(self.spheres.len() > 1 && hits(&self.path_sphere(1, off))) {
            self.report_seat(report);
            return Ok;
        }
        let scale = self.step_down_amt * self.walk_interp;
        if scale.abs() < F_EPSILON {
            report.outcome = 3;
            self.report_seat(report);
            return Collided;
        }
        let climb = (height + s0.radius) - disp.z;
        let interp = (1.0 - climb / scale) * self.walk_interp;
        report.lift = climb;
        report.walk_interp = interp;
        // `interp ≥ walk_interp` (the budget must strictly shrink — `climb ≤ 0`
        // is COLLIDED, not OK) and the DOUBLE floor `−0.1`, a budget floor.
        if f64::from(interp) >= f64::from(self.walk_interp) || f64::from(interp) < -0.1 {
            report.outcome = 3;
            self.report_seat(report);
            return Collided;
        }
        let n = Vec3::Z;
        let point = Vec3::new(s0.center.x, s0.center.y, s0.center.z + (climb - s0.radius));
        // `set_contact_plane(plane, 1)` — the `1` IS `is_water` (§3.9.2:
        // `WATER_CONTACT`, and no sink lift; intentional or not is the spec's
        // own UNKNOWN — built as stated). The plane is expressed in the
        // target's cell frame (its shapes are), which is what its cell id
        // resolves; retail's `check_pos.objcell_id` is the same bookkeeping
        // from the other side of `get_block_offset`.
        self.set_contact_plane(Plane::new(n, -n.dot(point)), cell_id, true);
        self.walk_interp = interp;
        // `add_offset_to_check_pos((0, 0, climb), r)` — the `r` is ignored.
        self.add_offset_to_check_pos(Vec3::Z * climb);
        report.outcome = 1;
        self.report_seat(report);
        Adjusted
    }

    /// The step's seat record (reporting only): the first SEATED body of the
    /// step stands; the confirming inserts that follow a seat re-run the same
    /// bodies at the lifted candidate and miss by exactly `F_EPSILON` (§6.5
    /// step 15), and those misses must not overwrite the seat that lifted.
    fn report_seat(&mut self, report: SeatReport) {
        // A seat outranks a refusal, a refusal outranks a miss.
        let rank = |o: u8| match o {
            1 => 3,
            2 | 3 => 2,
            _ => 1,
        };
        let keep = match self.seat {
            None => true,
            Some(s) => rank(report.outcome) >= rank(s.outcome),
        };
        if keep {
            self.seat = Some(report);
        }
    }

    /// **`CSphere::step_sphere_down`** — `collision.md` §3.9.2 (A·R209). The
    /// gate is `|disp|² ≤ radsum²` on sphere 0, then sphere 1 with `radsum`
    /// reused; `R = radsum + F_EPSILON`; the lift is the DOME's half-chord
    /// `√(R² − disp.x² − disp.y²) − disp.z`; `disp` is rewritten in place
    /// into the unit normal; this body DOES test `n.z > walkable_allowance`
    /// (strictly) and returns `OK_TS` — no plane — when it fails; `is_water
    /// = 1`. A negative radicand is the spec's own UNKNOWN (a Setup whose
    /// path spheres are laterally offset); it is answered as "no seat" and
    /// nothing more.
    fn sphere_step_down(&mut self, t: Sphere, off: Vec3, cell_id: u32) -> TransitionState {
        let s0 = self.path_sphere(0, off);
        let mut disp = s0.center - t.center;
        let mut radsum = (t.radius + s0.radius) - F_EPSILON;
        let radial = (disp.x * disp.x + disp.y * disp.y).sqrt();
        let mut report = SeatReport {
            body: 2,
            radial,
            radsum,
            scale: self.step_down_amt * self.walk_interp,
            lift: 0.0,
            walk_interp: self.walk_interp,
            normal: Vec3::Z,
            is_water: true,
            outcome: 4,
        };
        let hit0 = disp.length_squared() <= radsum * radsum;
        let hit1 = self.spheres.len() > 1
            && (self.path_sphere(1, off).center - t.center).length_squared() <= radsum * radsum;
        if !hit0 && !hit1 {
            self.report_seat(report);
            return Ok;
        }
        let scale = self.step_down_amt * self.walk_interp;
        if scale.abs() < F_EPSILON {
            report.outcome = 3;
            self.report_seat(report);
            return Collided;
        }
        radsum += F_EPSILON;
        let radicand = radsum * radsum - (disp.x * disp.x + disp.y * disp.y);
        if radicand < 0.0 {
            self.report_seat(report);
            return Ok;
        }
        let chord = radicand.sqrt();
        let frac = (chord - disp.z) / scale;
        let interp = (1.0 - frac) * self.walk_interp;
        let lift = scale * frac;
        report.lift = lift;
        report.walk_interp = interp;
        if f64::from(interp) >= f64::from(self.walk_interp) || f64::from(interp) < -0.1 {
            report.outcome = 3;
            self.report_seat(report);
            return Collided;
        }
        disp.z += lift;
        disp /= radsum;
        report.normal = disp;
        // `n.z > walkable_allowance`, STRICTLY (§3.9.2: equal fails) — written
        // through `partial_cmp` so an incomparable value fails it too.
        if disp.z.partial_cmp(&self.walkable_allowance) != Some(std::cmp::Ordering::Greater) {
            report.outcome = 2;
            self.report_seat(report);
            return Ok;
        }
        let point = t.center + t.radius * disp;
        self.set_contact_plane(Plane::new(disp, -disp.dot(point)), cell_id, true);
        self.walk_interp = interp;
        self.add_offset_to_check_pos(Vec3::Z * lift);
        report.outcome = 1;
        self.report_seat(report);
        Adjusted
    }

    /// **CO1's step-down seat, RETIRED from production by item CO6** and kept
    /// only as the `cap_footprint_probe` sabotage: a probe whose CENTRE lies
    /// over the cap, swept onto a tangent polygon. §3.9.2 (A·R209) states the
    /// real bodies above — the gate is `collides_with_sphere`'s `radsum` disc,
    /// not a cap footprint, so a body overlapping the rim from outside is
    /// lifted; this one parks it at the rim for ever (`parity step-down-seat`
    /// [g], §6.5(c)).
    fn probe_cap(&mut self, s0: Sphere, p: Vec3, n: Vec3, cell_id: u32) -> TransitionState {
        self.seat = Some(SeatReport {
            body: 3,
            radial: 0.0,
            radsum: 0.0,
            scale: self.step_down_amt * self.walk_interp,
            lift: 0.0,
            walk_interp: self.walk_interp,
            normal: n,
            is_water: false,
            outcome: 4,
        });
        // `s0`, `p` and the plane are all in the cell's block frame (the
        // shapes are); the lift is a delta and frame-free.
        let plane = Plane::new(n, -n.dot(p));
        // A square of the tangent plane about the hit point, wide enough for
        // `hits_sphere`'s band — the probe centre projects inside it by
        // construction.
        let (u, v) = {
            let a = if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
            let u = n.cross(a).normalize_or(Vec3::X);
            (u, n.cross(u))
        };
        let w = s0.radius * 2.0;
        let poly = bsp::NPoly {
            verts: vec![
                p + u * w + v * w,
                p - u * w + v * w,
                p - u * w - v * w,
                p + u * w - v * w,
            ],
            plane,
        };
        let mut probe = s0;
        if !poly.walkable_hits_sphere(&probe, Vec3::Z, self.walkable_allowance) {
            return Ok;
        }
        let sweep = self.sweep(Vec3::Z);
        match poly.adjust_sphere_to_plane(&mut probe, sweep, self.walk_interp) {
            Some(wi) => {
                self.walk_interp = wi;
                self.check.frame.origin += probe.center - s0.center;
                self.cache_spheres();
                self.set_contact_plane(plane, cell_id, false);
                Adjusted
            }
            None => Ok,
        }
    }

    /// The ordinary insert's answer to a first-sphere overlap with a sphere or
    /// cylsphere target for a **walking** body (CONTACT / ON_WALKABLE — §3.9,
    /// §3.15.4's `step_sphere_up` row): `step_up`, else `slide_sphere` around
    /// it ("that is the jostle"). An **airborne** body never reaches this
    /// body: §3.15.4's last row is `land_on_sphere` / `land_on_cylinder`
    /// ([`Transition::land_on_sphere`], [`Transition::land_on_cylinder`] —
    /// `collision.md` §3.9.4, item LD1), taken by
    /// [`Transition::shape_collision`] before the call.
    /// **`collision.md` §3.9.1's arm order after the hit (item CO3)**, for a
    /// WALKING mover (CONTACT / ON_WALKABLE): step 4's second-sphere hit goes
    /// straight to `slide_sphere(index 1)`; step 5/6 `step_sphere_up`'s dz
    /// test — `object_info.step_up_height < climb` ⇒ step 7 SLIDE (the radial
    /// normalised, then §3.6.1's terminal with `m = check − curr`); else step
    /// 8 CLIMB — `CTransition::step_up(n)` (the sphere's radial UNNORMALISED,
    /// the cylsphere's normalised) ⇒ OK, else `SPHEREPATH::step_up_slide`: the
    /// same terminal with `step_up_normal` and `global_curr_center[0]`. Step
    /// 9 (the three `transitional_insert` retries at the slid candidate, the
    /// normal frozen at the same centre) is the caller's loop.
    ///
    /// `radial` is the family's normal at `global_curr_center[index]`; `climb`
    /// the family's own dz expression; `climb_rot` is `Some(the TARGET's own
    /// frame rotation)` for a cylsphere — §3.9.1's climb arm:
    /// `normal_of_collision(…, 0, n)` → `normalize_check_small(n)` →
    /// `path.localspace_pos.localtoglobalvec(n)` → `step_up(n)`, the normal
    /// built in the check position's block frame and rotated through the
    /// target's `Position` (its intent is the spec's own UNKNOWN; the
    /// mechanism is in both images — item LG2, U54) — and `None` for a sphere,
    /// whose climb normal is the raw radial, *"not normalised, not rotated"*.
    fn contact_family(
        &mut self,
        radial: Vec3,
        index: usize,
        climb: f32,
        climb_rot: Option<Quat>,
    ) -> TransitionState {
        if index != 0 {
            self.family_arm = 3;
            return self.slide_radial(radial);
        }
        if self.body.step_up_height < climb {
            self.family_arm = 1;
            return self.slide_radial(radial);
        }
        self.family_arm = 2;
        let n = if let Some(rot) = climb_rot {
            match normalize_check_small(radial) {
                Some(n) => rot * n,
                None => {
                    self.refuse(Refusal::Unnamed);
                    return Collided;
                }
            }
        } else {
            radial
        };
        // Items CL2 / FX3: `CTransition::step_up(n)` ⇒ `OK_TS` (§3.9.1), else
        // `SPHEREPATH::step_up_slide`.
        if self.step_up(n) {
            return Ok;
        }
        self.step_up_slide()
    }

    /// §3.15.4's PLAIN OVERLAP — the PLACEMENT / ethereal row and (item CL2) the
    /// `check_walkable` row: `collides_with_sphere` on the path spheres (sphere 0, then 1),
    /// `COLLIDED_TS` on a hit, else `OK_TS`; nothing moves the candidate.
    fn plain_overlap(&self, shape: &Shape, off: Vec3) -> TransitionState {
        if super::placement_overlaps_shape(shape, &self.spheres, off) {
            Collided
        } else {
            Ok
        }
    }

    /// **Item CL2 — `SPHEREPATH::step_up_slide`, the whole body** (`collision.md` §3.9.1,
    /// A·R378): clear `contact_plane_valid` / `contact_plane_is_water`, clear `step_up`,
    /// and return the slide terminal on `global_sphere[0]` with `n = step_up_normal` (the
    /// failed `step_up`'s, §3.9.3 row 2) and `global_curr_center[0]`. `last_known` is
    /// untouched and nothing is restored — the failed `step_up` already restored the
    /// candidate. The fallback of `step_sphere_up` (sphere, cylsphere, BSP) and of the
    /// neg-poly climb arm.
    fn step_up_slide(&mut self) -> TransitionState {
        self.contact_plane = None;
        self.p_step_up = false;
        self.slide_sphere(self.step_up_normal)
    }

    /// The `slide_sphere` wrappers' shared head: `normalize_check_small` on the
    /// radial — a vanishing one is `COLLIDED_TS` — then the terminal.
    fn slide_radial(&mut self, radial: Vec3) -> TransitionState {
        match normalize_check_small(radial) {
            Some(n) => self.slide_sphere(n),
            None => {
                self.refuse(Refusal::Unnamed);
                Collided
            }
        }
    }

    /// §3.9.1 step 4: `collides_with_sphere` on path sphere 0, then — on a
    /// miss with `num_sphere ≥ 2` — sphere 1. The index of the sphere that
    /// hit; the spheres are the CHECK candidate's (`global_sphere`), in the
    /// target's cell frame.
    fn family_hit(&self, off: Vec3, hit: impl Fn(&Sphere) -> bool) -> Option<usize> {
        (0..self.spheres.len().min(2)).find(|&i| hit(&self.path_sphere(i, off)))
    }

    /// `global_sphere[index]` in the target's cell frame.
    fn path_sphere(&self, index: usize, off: Vec3) -> Sphere {
        let s = self.spheres[index];
        Sphere {
            center: s.center - off,
            radius: s.radius,
        }
    }

    /// The centre the family's normal is the radial of, in the target's cell
    /// frame: `global_curr_center[index]` (§3.9.1) — or, under the
    /// `normal_at_candidate` sabotage, the check candidate's sphere.
    fn normal_centre(&self, index: usize, off: Vec3) -> Vec3 {
        if self.normal_at_candidate {
            self.path_sphere(index, off).center
        } else {
            self.curr_center(index) - off
        }
    }

    /// **`SPHEREPATH::set_collide(n)`** — `collision.md` §3.9.4 (item LD1):
    /// `collide := 1`; `backup_cell` / `backup_check_pos := check_cell` /
    /// `check_pos` — THIS step's un-lifted candidate; `step_up_normal := n`;
    /// **`walk_interp := 1.0`** — the third writer of the walk budget beside
    /// `step_down`, re-armed here for the seat that walk 2 will spend.
    fn set_collide(&mut self, n: Vec3) {
        self.collide = true;
        self.collide_backup = Some(self.save());
        self.step_up_normal = n;
        self.walk_interp = 1.0;
    }

    /// **`SPHEREPATH::set_neg_poly_hit(step_up, n)`** — `bsp.md` §3.1.2 (item
    /// PB2): `neg_step_up := step_up` (**1 for sphere 0** — the lower sphere,
    /// a climb; **0 for sphere 1** — the upper, a slide); `neg_poly_hit := 1`;
    /// **`neg_collision_normal := −n`** — the polygon's normal NEGATED, toward
    /// the side the body is on.
    fn set_neg_poly_hit(&mut self, step_up: bool, n: Vec3) {
        self.neg_step_up = step_up;
        self.neg_poly_hit = true;
        self.neg_collision_normal = -n;
        if trace_on() {
            eprintln!("      [transition] set_neg_poly_hit(step_up {step_up}, n {n:?})");
        }
    }

    /// **`CSphere::land_on_sphere`** — `collision.md` §3.9.4 (1): `n :=
    /// global_curr_center[0] − this.center` (the literal index **0**, whichever
    /// path sphere overlapped — the quantum-start centre of §3.9.1);
    /// `normalize_check_small(n)` non-zero ⇒ `COLLIDED_TS`, nothing recorded;
    /// `set_collide(n)`; `walkable_allowance := z_for_landing`; return
    /// **`ADJUSTED_TS`** — the check position is NOT moved. `disp`, `radsum`,
    /// the path sphere and the two info structs are received and never read.
    /// No `is_creature` test: a body falling onto a creature RECORDS the
    /// landing here, is ignored by the creature on walk 2 and is refused by
    /// the insert arm with the radial as its collision normal — it bounces.
    fn land_on_sphere(&mut self, centre: Vec3, off: Vec3) -> TransitionState {
        let n = self.curr_center(0) - off - centre;
        self.land_on(normalize_check_small(n))
    }

    /// **`CCylSphere::land_on_cylinder`** — `collision.md` §3.9.4 (2): step 1
    /// is `normal_of_collision(path, sphere, disp, radsum, 0, n)` — §3.9.1's
    /// body at index **0**: the SIDE radial with `z` forced to zero when the
    /// current centre is radially outside `radsum`, else the cap normal
    /// `(0,0,−1)` if `check.z − curr.z > 0` (rising into it) and `(0,0,+1)`
    /// otherwise; steps 2–5 are identical to the sphere's.
    fn land_on_cylinder(&mut self, low_pt: Vec3, radsum: f32, off: Vec3) -> TransitionState {
        let curr = self.curr_center(0) - off;
        let v = curr - low_pt;
        let check_z = self.path_sphere(0, off).center.z;
        let n = if radsum * radsum < v.x * v.x + v.y * v.y {
            Vec3::new(v.x, v.y, 0.0)
        } else if check_z - curr.z > 0.0 {
            -Vec3::Z
        } else {
            Vec3::Z
        };
        self.land_on(normalize_check_small(n))
    }

    /// §3.9.4 (1) steps 2–5, shared by both `land_on_*` bodies.
    fn land_on(&mut self, n: Option<Vec3>) -> TransitionState {
        let Some(n) = n else {
            // step 2: a vanishing radial ⇒ `COLLIDED_TS`, nothing recorded
            return Collided;
        };
        self.set_collide(n);
        self.walkable_allowance = consts::Z_FOR_LANDING;
        if trace_on() {
            eprintln!(
                "      [transition] land_on: n {:?} backup {:?} (walk 1 — nothing moved)",
                n, self.check.frame.origin
            );
        }
        Adjusted
    }

    /// **The `collide` arm of `CSphere::intersects_sphere`** — `collision.md`
    /// §3.9.4 (3), the SEAT: the sphere is backed up **along its own motion**
    /// until it sits on the target's surface. `OK_TS` first when
    /// `is_creature` (the sphere overload alone). Then, in this order:
    /// 1. the overlap gate — `collides_with_sphere` on sphere 0, then sphere 1;
    ///    a miss ⇒ `OK_TS`; a sphere-1 hit continues with **sphere 0's**
    ///    `disp` and centre (both images' quirk);
    /// 2. the reversed motion `m' := global_curr_center[0] −
    ///    global_sphere[0].center − block_offset` (the block offset is folded
    ///    into `curr_center` here) — minus the step's motion;
    /// 3. `a := |m'|²`, `|a| < F_EPSILON` ⇒ `COLLIDED_TS`; `R := radsum +
    ///    F_EPSILON`; `b := −(m'·disp)`; `t := b + √(b² − (|disp|² − R²)·a)`;
    ///    `t > 1.0` ⇒ `t := 2b − t` (the fold, on the un-divided value);
    ///    `t := t / a`; `offset := m'·t`;
    /// 4. the budget `wi := (1 − t)·walk_interp`: `wi ≥ walk_interp` ⇒
    ///    `COLLIDED_TS` (the body was not descending into the top); `wi <
    ///    −0.1` (a double) ⇒ `COLLIDED_TS`;
    /// 5. `n := (offset + disp) / R`; `is_walkable_allowable(n.z)` false
    ///    (`n.z ≤ walkable_allowance`) ⇒ `OK_TS` — a side or underside contact
    ///    is not a landing, tested AFTER the budget;
    /// 6. the commit: the plane `n` through `centre + offset − r·n`,
    ///    `set_contact_plane(plane, is_water = 1)`, the cell id,
    ///    `walk_interp := wi`, `add_offset_to_check_pos(offset, r)`,
    ///    **`ADJUSTED_TS`**.
    ///
    /// Walk 3 is `OK_TS` by construction: the seated sphere sits at `|disp| =
    /// radsum + F_EPSILON`, outside the gate's band by exactly `F_EPSILON`.
    fn collide_arm_sphere(
        &mut self,
        t: Sphere,
        off: Vec3,
        cell_id: u32,
        is_creature: bool,
    ) -> TransitionState {
        if is_creature {
            return Ok;
        }
        let hit = self.family_hit(off, |s| {
            let radsum = (t.radius + s.radius) - F_EPSILON;
            (s.center - t.center).length_squared() <= radsum * radsum
        });
        if hit.is_none() {
            return Ok;
        }
        let s0 = self.path_sphere(0, off);
        let radsum = (t.radius + s0.radius) - F_EPSILON;
        let disp = s0.center - t.center;
        let m = self.curr_center(0) - off - s0.center;
        let a = m.length_squared();
        if a.abs() < F_EPSILON {
            return Collided;
        }
        let big_r = radsum + F_EPSILON;
        let b = -m.dot(disp);
        let mut tt = b + (b * b - (disp.length_squared() - big_r * big_r) * a).sqrt();
        if tt > 1.0 {
            tt = 2.0 * b - tt;
        }
        tt /= a;
        let offset = m * tt;
        let wi = (1.0 - tt) * self.walk_interp;
        if f64::from(wi) >= f64::from(self.walk_interp) || f64::from(wi) < -0.1 {
            return Collided;
        }
        let n = (offset + disp) / big_r;
        if n.z.partial_cmp(&self.walkable_allowance) != Some(std::cmp::Ordering::Greater) {
            return Ok;
        }
        let point = s0.center + offset - n * s0.radius;
        if trace_on() {
            eprintln!(
                "      [transition] collide arm (sphere): t {tt:.6} wi {wi:.6} offset {offset:?} n {n:?}"
            );
        }
        self.set_contact_plane(Plane::new(n, -n.dot(point)), cell_id, true);
        self.walk_interp = wi;
        self.add_offset_to_check_pos(offset);
        Adjusted
    }

    /// **The `collide` arm of `CCylSphere::intersects_sphere`** — `collision.md`
    /// §3.9.4 (3), the cylsphere column: the same gate and reversed motion
    /// `m'`; `|m'.z| < F_EPSILON` ⇒ `COLLIDED_TS`; `t := ((height + r) −
    /// disp.z) / m'.z` — the fraction of the step that puts the centre at
    /// `low_pt.z + height + r`, the cap; `offset := m'·t`; the disc test
    /// `(offset + disp).x² + .y² > radsum²` ⇒ `OK_TS` — the backed-up point is off the cap, *no
    /// landing here, nothing recorded*; then the budget as the sphere's; the
    /// commit: the cap plane `N = (0,0,1)` through `(centre + offset).z − r`
    /// (`d = −(low_pt.z + height)`), `is_water = 1`, the cell id, `walk_interp
    /// := wi`, `add_offset_to_check_pos`, **`ADJUSTED_TS`**. Walk 3 misses the
    /// band by exactly `F_EPSILON` (§6.5 step 15) ⇒ `OK_TS`.
    fn collide_arm_cyl(
        &mut self,
        low_pt: Vec3,
        radius: f32,
        height: f32,
        off: Vec3,
        cell_id: u32,
    ) -> TransitionState {
        let h = height * 0.5;
        let hit = self.family_hit(off, |s| {
            let d = s.center - low_pt;
            let radsum = (radius - F_EPSILON) + s.radius;
            d.x * d.x + d.y * d.y <= radsum * radsum
                && (h - d.z).abs() <= (s.radius - F_EPSILON) + h
        });
        if hit.is_none() {
            return Ok;
        }
        let s0 = self.path_sphere(0, off);
        let radsum = (radius - F_EPSILON) + s0.radius;
        let disp = s0.center - low_pt;
        let m = self.curr_center(0) - off - s0.center;
        if m.z.abs() < F_EPSILON {
            return Collided;
        }
        let tt = ((height + s0.radius) - disp.z) / m.z;
        let offset = m * tt;
        let p = offset + disp;
        if p.x * p.x + p.y * p.y > radsum * radsum {
            return Ok;
        }
        let wi = (1.0 - tt) * self.walk_interp;
        if f64::from(wi) >= f64::from(self.walk_interp) || f64::from(wi) < -0.1 {
            return Collided;
        }
        let n = Vec3::Z;
        let z = (s0.center + offset).z - s0.radius;
        if trace_on() {
            eprintln!(
                "      [transition] collide arm (cyl): t {tt:.6} wi {wi:.6} offset {offset:?} cap z {z:.4}"
            );
        }
        self.set_contact_plane(Plane::new(n, -z), cell_id, true);
        self.walk_interp = wi;
        self.add_offset_to_check_pos(offset);
        Adjusted
    }

    /// **`transitional_insert`'s `collide` arm** — `collision.md` §3.9.4 (4),
    /// taken when `insert_into_cell` **and** `check_other_cells` returned
    /// `OK_TS` with the flag up (the three walks are over):
    ///
    /// | | |
    /// |---|---|
    /// | 1 | `cpv := contact_plane_valid`; **`collide := 0`** |
    /// | 2 | `cpv` and `check_walkable(z_for_landing) ≠ 0` (a pass-through for any body without `ON_WALKABLE` — §3.6's arm 1) ⇒ 3, else 5 |
    /// | 3 | `insert_type := PLACEMENT_INSERT`; `r := transitional_insert(`**the same `attempts`**`)`; `insert_type` restored |
    /// | 4 | `r == OK_TS` ⇒ `walkable := NULL`; **`OK_TS`** — landed |
    /// | 5 | the refusal: `walkable := NULL`; `restore_check_pos()` to `set_collide`'s backup (this step's un-lifted candidate); the plane pair cleared; then **no last-known plane ⇒ `set_collision_normal(step_up_normal)`** — the radial `land_on_*` parked, so §3.7 bounces the velocity off it — and `COLLIDED_TS`; **else `kill_velocity()`, `last_known := 0`**, `COLLIDED_TS` |
    ///
    /// The failure rule: *no contact plane after the three walks* (the seat
    /// said `OK_TS` — off the disc, below `z_for_landing`, a creature) *or a
    /// failed PLACEMENT re-insert* ⇒ the step is refused. A `COLLIDED_TS`
    /// from walk 2 never reaches this arm (`transitional_insert` returns at
    /// its `COLLIDED` case; the flag is left stale — `SPHEREPATH::init` zeroes
    /// it next quantum).
    fn landing_arm(&mut self, attempts: u32) -> TransitionState {
        let cpv = self.contact_plane.is_some();
        self.collide = false;
        if cpv && self.check_walkable(consts::Z_FOR_LANDING) {
            let saved = self.insert;
            self.insert = Insert::Placement;
            let r = self.transitional_insert(attempts);
            self.insert = saved;
            if trace_on() {
                eprintln!("      [transition] landing arm: PLACEMENT re-insert {r:?}");
            }
            if r == Ok {
                self.walkable = None;
                return Ok;
            }
        }
        self.walkable = None;
        if let Some(b) = self.collide_backup.take() {
            self.restore_check_pos(&b);
        }
        self.contact_plane = None;
        if self.last_known.is_none() {
            self.set_collision_normal(self.step_up_normal);
        } else {
            self.kill_velocity = true;
            self.last_known = None;
        }
        if trace_on() {
            eprintln!(
                "      [transition] landing arm: REFUSED (cpv {cpv}) normal {:?} kill {}",
                self.collision_normal, self.kill_velocity
            );
        }
        Collided
    }

    /// Test every body sphere against a solid; the first hit blocks the step and
    /// records its normal.
    fn blocked_by_solid<F>(&mut self, hit: F, off: Vec3) -> TransitionState
    where
        F: Fn(&Sphere) -> Option<Vec3>,
    {
        for i in 0..self.spheres.len() {
            let s = Sphere {
                center: self.spheres[i].center - off,
                radius: self.spheres[i].radius,
            };
            if let Some(n) = hit(&s) {
                self.set_collision_normal(n);
                self.normal_from = Some((s.center, true, i));
                return Collided;
            }
        }
        Ok
    }

    /// The current position's sphere centres, in the CHECK position's block
    /// frame — `from` for the point solvers, which clip along the step
    /// `curr → check`. The two can lie in different blocks once a step has
    /// crossed a seam, hence the offset.
    fn curr_centres(&self) -> Vec<Vec3> {
        let base = self.curr.frame.origin
            + get_block_offset(self.check.objcell.raw(), self.curr.objcell.raw());
        self.body
            .spheres
            .iter()
            .map(|s| base + self.curr.frame.local_to_global_vec(s.center))
            .collect()
    }

    /// **The three point solvers' shared tail** — `collision.md` §3.3.1.
    ///
    /// With `PERFECT_CLIP_OI` clear: record the collision normal and return
    /// `COLLIDED_TS`, `check_pos` untouched. With it set: `solve` finds the exact
    /// contact (as a check-frame offset from the current check position),
    /// `SPHEREPATH::add_offset_to_check_pos` moves the check position onto it,
    /// and the answer is `ADJUSTED_TS` — so `transitional_insert` re-inserts from
    /// the touching position. A failed solve falls back to `COLLIDED_TS`.
    ///
    /// `env` is `collided_with_environment` — a cell or a static, not a door.
    fn clip_or_collide(
        &mut self,
        normal: Vec3,
        env: bool,
        solve: impl FnOnce() -> Option<Vec3>,
    ) -> TransitionState {
        if self.perfect_clip {
            if let Some(d) = solve() {
                self.check.frame.origin += d;
                self.cache_spheres();
                self.perfect_clips += 1;
                return Adjusted;
            }
        }
        self.set_collision_normal(normal);
        if env {
            self.collided_env = true;
            self.refuse(Refusal::Environment);
        }
        Collided
    }

    /// A static or a door against the camera sweep: the first body sphere that
    /// overlaps `shape` goes to [`Transition::clip_or_collide`].
    ///
    /// The solve per shape: a **sphere** is `CSphere::find_time_of_collision`,
    /// the quadratic §3.3.1 names; a **cylsphere** is `CCylSphere::collide_with_point`,
    /// analytic (§3.3.2, item CV1 — [`Transition::cyl_collide_with_point`]); a polygon
    /// never reaches here (a BSP object's goes through `adjust_to_plane`).
    fn clip_shape(&mut self, shape: &Shape, off: Vec3, env: bool) -> TransitionState {
        let from = self.curr_centres();
        for (i, fc) in from.iter().enumerate() {
            let s = Sphere {
                center: self.spheres[i].center - off,
                radius: self.spheres[i].radius,
            };
            if !shape.overlaps(&s) {
                continue;
            }
            let f = *fc - off;
            if let Shape::Cyl {
                low_pt,
                radius,
                height,
                ..
            } = shape
            {
                return self.cyl_collide_with_point(i, s, *low_pt, *radius, *height, off, env);
            }
            let normal = match shape {
                Shape::Poly(p) => p.plane.normal,
                Shape::Sphere(t) => (s.center - t.center).normalize_or(Vec3::Z),
                Shape::Cyl { low_pt, .. } => {
                    Vec3::new(s.center.x - low_pt.x, s.center.y - low_pt.y, 0.0)
                        .normalize_or(Vec3::Z)
                }
            };
            return self.clip_or_collide(normal, env, || {
                let c = match shape {
                    Shape::Sphere(t) => {
                        let u = bsp::time_of_collision(f, s.center, t.center, s.radius + t.radius)?;
                        f.lerp(s.center, u)
                    }
                    // A polygon is a part tree's, never a shape's (`Shape::Poly` is not
                    // built here); the cylsphere took `cyl_collide_with_point` above.
                    _ => return None,
                };
                Some(c - s.center)
            });
        }
        Ok
    }

    /// **`CCylSphere::collide_with_point(oi, path, ci, sphere, disp, radsum, index)`** —
    /// `collision.md` §3.3.2 (A·R378), item CV1: analytic, no bisection. `c` is
    /// `global_curr_center[0]` (element 0 whatever `index`); `normal_of_collision`'s return
    /// IS read (the CORNER arm); `n` is normalised (a vanishing one ⇒ COLLIDED); without
    /// `PERFECT_CLIP` the normal is recorded and the answer is COLLIDED (§3.3.1); with it,
    /// the CORNER / SIDE / CAP time, `t ∈ [0, 1]` else COLLIDED, then
    /// `set_collision_normal(n)` and the check moved by `c + d − sphere.center` — ADJUSTED.
    /// All in the target's frame (`off` removed).
    #[allow(clippy::too_many_arguments)]
    fn cyl_collide_with_point(
        &mut self,
        index: usize,
        sphere: Sphere,
        low: Vec3,
        radius: f32,
        height: f32,
        off: Vec3,
        env: bool,
    ) -> TransitionState {
        let r = sphere.radius;
        let disp = sphere.center - low;
        let radsum = (radius - F_EPSILON) + r;
        // `CCylSphere::normal_of_collision` (§3.9.1) at `global_curr_center[index]`.
        let v_idx = (self.curr_center(index) - off) - low;
        let (ret, raw) = if radsum * radsum < v_idx.x * v_idx.x + v_idx.y * v_idx.y {
            let h = height * 0.5;
            let out = Vec3::new(v_idx.x, v_idx.y, 0.0);
            let corner =
                (r - F_EPSILON) + h < (h - v_idx.z).abs() && F_EPSILON < (v_idx.z - disp.z).abs();
            (!corner, out)
        } else if disp.z - v_idx.z > 0.0 {
            (true, -Vec3::Z)
        } else {
            (true, Vec3::Z)
        };
        let Some(mut n) = normalize_check_small(raw) else {
            self.refuse(Refusal::Unnamed);
            return Collided;
        };
        let refuse = |t: &mut Transition<'_>| {
            if env {
                t.collided_env = true;
                t.refuse(Refusal::Environment);
            }
            Collided
        };
        if !self.perfect_clip {
            self.set_collision_normal(n);
            return refuse(self);
        }
        let c = self.curr_center(0) - off;
        let m = sphere.center - c;
        let v = c - low;
        let big_r = F_EPSILON + radsum;
        let cap = || {
            if m.z > 0.0 {
                (-(v.z + r) / m.z, -1.0f32)
            } else {
                ((r + height - v.z) / m.z, 1.0f32)
            }
        };
        let a = m.x * m.x + m.y * m.y;
        let b = -(m.x * v.x + m.y * v.y);
        let disc = b * b - (v.x * v.x + v.y * v.y - big_r * big_r) * a;
        let root = || {
            let s = disc.sqrt();
            let mut num = b - s;
            if num < 0.0 {
                num = b + s;
            }
            num / a
        };
        let radial = |d: Vec3| {
            let p = c + d - low;
            Vec3::new(p.x, p.y, 0.0) / big_r
        };
        let t;
        let d;
        if !ret {
            // the CORNER: radially outside and beyond the band, moving vertically.
            if m.z.abs() < F_EPSILON {
                return refuse(self);
            }
            let (tc, nz) = cap();
            let mut tt = tc;
            n = Vec3::new(0.0, 0.0, nz);
            let mut dd = m * tt;
            let xy = Vec3::new(v.x + dd.x, v.y + dd.y, 0.0);
            if xy.length_squared() >= big_r * big_r {
                if a.abs() < F_EPSILON {
                    return refuse(self);
                }
                if disc >= 0.0 && a > F_EPSILON {
                    tt = root();
                    dd = m * tt;
                }
                n = radial(dd);
            }
            t = tt;
            d = dd;
        } else if n.z == 0.0 {
            // the SIDE.
            if disc < 0.0 || a <= F_EPSILON {
                return refuse(self);
            }
            t = root();
            d = m * t;
            n = radial(d);
        } else {
            // the CAP: the normal kept.
            if m.z.abs() < F_EPSILON {
                return refuse(self);
            }
            t = cap().0;
            d = m * t;
        }
        if !(0.0..=1.0).contains(&t) {
            return refuse(self);
        }
        self.set_collision_normal(n);
        self.check.frame.origin += c + d - sphere.center;
        self.cache_spheres();
        self.perfect_clips += 1;
        Adjusted
    }

    /// §3.4's clamp on the ground-follow probe depth, in one place because
    /// §3.6's confirmation probe drops by *the same* clamped value: for the
    /// player (`step_down_height` 1.5 m, `r` 0.48) it is **0.75**. The clamp is
    /// `CTransition::check_walkable`'s own two-condition one (A·R536: +0x050
    /// `num_sphere < 2`, +0x069–+0x077 `height > 2r`), which is what §3.6's
    /// "clamped as in §3.4" means.
    fn clamped_step_down_height(&self) -> f32 {
        let mut height = if self.on_walkable {
            self.body.step_down_height
        } else {
            consts::FALLING_STEP_DOWN
        };
        let r = self.body.radius();
        if self.body.spheres.len() < 2 && 2.0 * r < height {
            height = r / 2.0;
        }
        if height > 2.0 * r {
            // A body taller than its step-down probes at HALF height, twice.
            height /= 2.0;
        }
        height
    }

    /// `bsp.md` §3.4's sweep for the walk running now: `-step_down_amt *
    /// walk_interp` along the frame's `up`. Zero outside a step-down probe,
    /// where there is no sweep and nothing may be lifted.
    fn sweep(&self, up: Vec3) -> Vec3 {
        if !self.p_step_down {
            return Vec3::ZERO;
        }
        -up * (self.step_down_amt * self.walk_interp)
    }

    /// `SPHEREPATH::set_walkable` (`bsp.md` §3.4) — record the polygon
    /// `step_sphere_down` landed on, **with the lifted sphere**.
    fn set_walkable(
        &mut self,
        poly: bsp::NPoly,
        check_pos: Sphere,
        up: Vec3,
        cell_id: u32,
        frame: Frame,
        scale: f32,
    ) {
        self.walkable = Some(RecordedWalkable {
            poly,
            check_pos,
            up,
            cell_id,
            frame,
            scale,
        });
    }

    /// **`CTransition::check_walkable(z)`** — §3.6's confirmation run, as
    /// THREE ARMS in order, and the order is the whole answer (A·R107).
    ///
    /// 1. **Not `ON_WALKABLE` -> confirmed.** A falling or landing body is never
    ///    footprint-tested.
    /// 2. **`SPHEREPATH::check_walkables`.** With **no recorded polygon it
    ///    returns 1** — confirmed *untested*, and nothing probes. With one, it
    ///    halves `walkable_check_pos.radius` **in place** and asks
    ///    `CPolygon::check_walkable` (whose slack is the full radius of the
    ///    sphere it is handed, so the two routes apply the same `r/2` —
    ///    `bsp.md` §3.7.1). A pass -> confirmed, and again nothing probes.
    /// 3. **Only a recorded polygon that FAILS its footprint reaches the
    ///    probe**: set the allowance, raise the flag, drop by the clamped
    ///    `step_down_height`, run ONE full `transitional_insert(1)` over every
    ///    touched cell **and static**, lower the flag, restore, and answer
    ///    `state != OK` — `COLLIDED` means *there is ground under here*.
    ///
    /// **So a failed recorded polygon is a fast-path miss, not a refusal.**
    /// `1190742` implemented the previous spec sentence literally — "Otherwise
    /// probe" read as "with no polygon recorded, probe" — and refused ordinary
    /// indoor steps 0.25 m short of a rim, because `find_walkable` records the
    /// first triangle the lowered sphere overlaps in walk order and on a
    /// triangulated flat floor that is a sliver neighbour the centre sits more
    /// than `r/2` outside of. It was measured and backed out; this is the
    /// corrected reading, and the probe is what rescues that case.
    ///
    /// A genuine refusal is the rim: nothing under the footprint within reach.
    /// §3.6 then makes `step_down` return 0 **with the slot still set**, so
    /// `transitional_insert` tries its second half probe and then `edge_slide`
    /// takes `precipice_slide` — a refused landing is a slide along the rim,
    /// never a stop.
    fn check_walkable(&mut self, z: f32) -> bool {
        self.check_walkable_runs += 1;
        // [1]
        if !self.on_walkable {
            return true;
        }
        // [2] — the halving is IN THE SLOT, exactly as `check_walkables` does
        // it, which is why it cannot be folded into the caller as "pass r/2".
        match self.walkable.as_mut() {
            None => return true,
            Some(w) => {
                w.check_pos.radius *= 0.5;
                if w.poly.check_walkable(&w.check_pos, w.up) {
                    return true;
                }
            }
        }
        // [3]
        let backup = self.save();
        // §3.3 (A·R536): the allowance is stored (+0x057) and NOT restored —
        // "nothing restores it after a probe: it keeps the last probe's value
        // until the next writer" (item SLOPE2 removed ours).
        self.walkable_allowance = z;
        self.p_check_walkable = true;
        let depth = self.clamped_step_down_height();
        self.check.frame.origin.z -= depth;
        self.cache_spheres();
        let state = self.transitional_insert(1);
        self.p_check_walkable = false;
        self.restore(backup);
        state != Ok
    }

    /// `CTransition::step_down` (§3.6): the ground-seek probe.
    fn step_down(&mut self, height: f32, allowance: f32) -> bool {
        // §3.3 (A·R536): `step_down` itself stores no allowance — its callers do
        // (`transitional_insert` +0x18B, `step_up`, `find_placement_position`),
        // each before the call — and nothing restores it afterwards. Ours takes
        // the caller's value as an argument and stores it here, once, which
        // lands the same word before the same readers (item SLOPE2 removed the
        // save/restore around it).
        self.walkable_allowance = allowance;
        self.step_down_amt = height;
        self.walk_interp = 1.0;
        // §3.4's table row 1 / `bsp.md` §3.1.2: `neg_poly_hit := 0` before the probe.
        self.neg_poly_hit = false;
        // The slot is THIS probe's output: arm 2 must not confirm a landing
        // against a polygon some earlier step recorded.
        self.walkable = None;
        // §3.9.3 step 2: **only when `step_up == 0`** is the candidate lowered
        // — a climb probe runs exactly where `step_sphere_up` left it.
        if self.p_step_up {
            self.climb_probes += 1;
        } else {
            self.check.frame.origin.z -= height;
            self.cache_spheres();
        }
        self.p_step_down = true;
        let state = self.transitional_insert(5);
        self.p_step_down = false;

        // §3.6's success test, in its own order: the insert is OK, a contact
        // plane at or above the allowance resulted, and — for an `EDGE_SLIDE`
        // object that is NOT stepping up — `check_walkable` agrees. With
        // `step_up` set the footprint confirmation is skipped outright.
        // Item FX3 — §3.9.3 row 4: `s ≠ OK_TS` ⇒ 0 (a SLID / ADJUSTED that ran out of
        // attempts is not a landing).
        let landed = state == Ok
            && self
                .contact_plane
                .is_some_and(|cp| cp.plane.normal.z >= allowance)
            && (!self.edge_slide || self.p_step_up || self.check_walkable(allowance));
        // **Item CL2 — §3.9.3 step 8**: save the insert type, `insert_type :=
        // PLACEMENT_INSERT`, `r := transitional_insert(1)`, restore, and confirm iff
        // `r == OK_TS`.
        let confirmed = landed && {
            let saved = self.insert;
            self.insert = Insert::Placement;
            let r = self.transitional_insert(1);
            self.insert = saved;
            r == Ok
        };
        // §3.6 (A·R199): **`step_down` restores NOTHING on a failed probe.** All
        // three refusals branch to one five-instruction epilogue with no store
        // and the body never calls `restore_check_pos`: the lowered check
        // position stands, whatever contact plane the probe wrote stands, and
        // the walkable slot stands. That is what lets the two-probe arm's
        // second probe continue from where the first stopped, and what makes
        // `edge_slide`'s arms 2 and 4 reachable — both read the plane the
        // probes left. Restoring the POSITION is `edge_slide`'s own
        // `restore_check_pos` (§3.6.1), from the backup `transitional_insert`
        // took before the probes. (Until item C1c this restored the whole
        // backup here, which made arms 2 and 4 unreachable.)
        confirmed
    }

    /// **`CTransition::step_up(collision_normal)`** (§3.6) — hitting a low
    /// obstacle, and **there is NO raise**.
    ///
    /// `BSPTREE::find_collisions`' CONTACT arm hands the hit polygon's normal
    /// straight to `step_sphere_up` -> `step_up`; nothing lifts the body first.
    /// It clears the contact plane, sets `step_up = 1`, remembers the normal,
    /// takes `floor_z` + `step_up_height` when `ON_WALKABLE` (else
    /// `z_for_landing` and 0.04), and runs `step_down`. With `step_up` set the
    /// initial lowering AND the footprint confirmation are skipped, so the
    /// sweep runs on the **un-lowered** sphere at the colliding position: the
    /// floor the body rests on is exactly `r` from its centre and MISSES
    /// `hits_sphere`'s band, while a tread the sphere already overlaps is
    /// lifted onto.
    ///
    /// The climb windows, with `h` the tread's height above the body's bottom
    /// and `su = step_up_height` — both of them fall out of the arithmetic in
    /// [`bsp::NPoly::adjust_sphere_to_plane`] and [`bsp::NPoly::hits_sphere`]
    /// rather than being written down anywhere:
    ///
    /// * **band** (un-lowered sphere): `eps < h < 2r - eps` — players 0.96 m;
    /// * **budget** (`t = h/su`, `wi >= -0.5`): `h <= 1.5*su` — players **0.9 m**,
    ///   and this is the one that binds;
    /// * and the tread must overlap the sphere's cross-section at its height,
    ///   which on real stairs limits the climb to the riser the body has
    ///   already sunk into.
    ///
    /// The lifted spot must then pass the PLACEMENT insert. On any failure the
    /// check position is restored, the walkable slot cleared, and the caller
    /// slides: retail runs `step_up_slide` (`slide_sphere` along the remembered
    /// normal), and **this machine's reduced slide family is the collision
    /// normal it records here** — `validate_transition` promotes it to the
    /// sliding normal, and `adjust_offset` projects the next step's offset off
    /// it, which is a slide one step later rather than within the step.
    ///
    /// Its absence is why ours could walk DOWN the Holtburg basement stairs and
    /// not back up: `client/BACKLOG.md`'s "step_up has no probe".
    fn step_up(&mut self, normal: Vec3) -> bool {
        // §3.9.3 row 2 (item CL2): `path.step_up_normal := n` — `step_up_slide`'s normal.
        self.step_up_normal = normal;
        // A probe does not climb inside another probe.
        if self.p_step_down || self.p_step_up || self.p_check_walkable {
            return false;
        }
        let backup = self.save();
        self.contact_plane = None;
        let (height, allowance) = if self.on_walkable {
            (self.body.step_up_height, consts::FLOOR_Z)
        } else {
            (consts::FALLING_STEP_DOWN, consts::Z_FOR_LANDING)
        };
        let was = self.check.frame.origin.z;
        self.p_step_up = true;
        // **A climb that does not rise is not a climb, and the terrain path is
        // how one gets through.** The budget in
        // [`bsp::NPoly::adjust_sphere_to_plane`] already says so — `wi <
        // walk_interp` is exactly `t > 0`, a strictly positive lift — but that
        // budget lives on the BSP side, and §3.5's terrain contact law has none
        // and no `r − F_EPSILON` band either. So outdoors the ground the body
        // is ALREADY standing on sits at `dist ≈ 0`, hands `step_down` a
        // perfectly good contact plane at zero lift, and every static the body
        // bumps into "climbs" to where it already was and stops blocking.
        // Measured, not reasoned: with this guard absent `phys-ground`'s
        // scripted walk drifted **0.4112 m** off the standing law (bar 0.05).
        // The guard is the budget's own `t > 0`, enforced at the one seam the
        // budget cannot see.
        let climbed =
            self.step_down(height, allowance) && self.check.frame.origin.z > was + F_EPSILON;
        self.p_step_up = false;
        if !climbed {
            self.restore(backup);
            self.walkable = None;
            self.set_collision_normal(normal);
        }
        climbed
    }

    /// §3.4/§4: a body taller than its step-down probes at half height, twice, the
    /// second continuing from where the first stopped.
    fn step_down_twice(&mut self, height: f32, allowance: f32) -> bool {
        // §3.4: "two half-height step_downs" — and §3.6 (A·R199): the second
        // probe CONTINUES from where the first stopped, because the first
        // restored nothing. No lowering and no restore happen here; each
        // `step_down` lowers by its own height, and the caller's `edge_slide`
        // owns the restore.
        let half = height / 2.0;
        self.step_down(half, allowance) || self.step_down(half, allowance)
    }

    /// `CTransition::edge_slide` (§3.6), in the reduced form the module docs describe:
    /// a body that is not standing simply falls; a standing one is stopped at the rim.
    /// `SPHEREPATH::restore_check_pos()` (§3.6.1): `check_pos := backup`,
    /// `check_cell := backup_cell`, `cell_array_valid := 0`, re-cache the global
    /// spheres. **The position and the spheres only** — not the contact plane,
    /// which is what tells it apart from [`Transition::restore`].
    fn restore_check_pos(&mut self, b: &Backup) {
        self.check = b.check;
        self.spheres = b.spheres.clone();
        self.low = b.low;
        self.cells.clear();
    }

    /// `SPHEREPATH::add_offset_to_check_pos(v)` (§3.6.1): move the CANDIDATE and
    /// invalidate the touched-cell array. (The radius-taking overload's extra
    /// argument is not read by anything §3.6.1 states, and is not modelled.)
    fn add_offset_to_check_pos(&mut self, v: Vec3) {
        self.check.frame.origin += v;
        self.cache_spheres();
        self.cells.clear();
    }

    /// `global_curr_center[0]` expressed in the CHECK position's block frame —
    /// the body's current sphere[0] centre, carried by one `get_block_offset`.
    fn curr_center0(&self) -> Vec3 {
        self.curr_center(0)
    }

    /// `global_curr_center[index]` (§3.9.1): the body's sphere `index` centre
    /// at the CURRENT position — the one the quantum began at, written only on
    /// an adopt, so frozen across every insertion attempt — in the check
    /// position's block frame (one `get_block_offset`; §3.9.1's stated latent
    /// mismatch is a normal built across a landblock boundary, exact within one
    /// block, which is every ordinary quantum).
    fn curr_center(&self, index: usize) -> Vec3 {
        let local = self
            .body
            .spheres
            .get(index)
            .map_or(Vec3::ZERO, |s| s.center);
        let c = self.curr.frame.origin + self.curr.frame.local_to_global_vec(local);
        c + get_block_offset(self.check.objcell.raw(), self.curr.objcell.raw())
    }

    /// §3.6.1's **`m`**: the step the body is attempting,
    /// `check_sphere.center − curr_center` (both in one block frame).
    fn motion(&self) -> Vec3 {
        self.spheres.first().map_or(Vec3::ZERO, |s| s.center) - self.curr_center0()
    }

    /// **`CTransition::edge_slide(state, step_down_height, zval)`** —
    /// `collision.md` §3.6.1 (A·R198), all FIVE arms in their order. Returns
    /// `(done, state)`: `done` is retail's `int` — `true` ends the insert with
    /// `state`, `false` makes `transitional_insert` retry the whole insertion
    /// at the slid candidate.
    ///
    /// `backup` is the check position `transitional_insert` saved BEFORE the
    /// ground-seek probes: the horizontally moved, un-lowered destination.
    fn edge_slide(&mut self, backup: &Backup, height: f32, zval: f32) -> (bool, TransitionState) {
        // The pre-C1b body, kept for the `alcove-crossing` row's sabotage arm
        // and reachable only through `TransitionInput::reduced_edge_slide`,
        // which production never sets.
        if self.reduced_edge_slide {
            return (true, self.edge_slide_reduced());
        }
        // arm 1: not standing on a walkable, or not an EDGE_SLIDE object —
        // walk off: fall. `cell_array_valid := 1` is "keep the array as it is".
        if !self.on_walkable || !self.edge_slide {
            self.walkable = None;
            self.restore_check_pos(backup);
            self.contact_plane = None;
            self.report_slide(1, None, Vec3::ZERO, Ok);
            return (true, Ok);
        }
        // arm 2: a valid contact plane that is too steep — the cliff face.
        if let Some(cp) = self.contact_plane {
            if cp.plane.normal.z < zval {
                self.walkable = None;
                self.restore_check_pos(backup);
                let before = self.check.frame.origin;
                let st = self.cliff_slide(cp);
                self.contact_plane = None;
                self.report_slide(2, None, self.check.frame.origin - before, st);
                return (false, st);
            }
        }
        // arm 3: a recorded walkable — skirt its rim.
        if self.walkable.is_some() {
            self.restore_check_pos(backup);
            self.contact_plane = None;
            let before = self.check.frame.origin;
            let (st, edge) = self.precipice_slide();
            self.report_slide(3, edge, self.check.frame.origin - before, st);
            return (st == Collided, st);
        }
        // arm 4: a valid, not-too-steep plane and no recorded polygon — accept
        // the horizontal move with the contact cleared, and fall. The commonest
        // arm, and neither a slide nor a refusal.
        if self.contact_plane.is_some() {
            self.walkable = None;
            self.restore_check_pos(backup);
            self.contact_plane = None;
            self.report_slide(4, None, Vec3::ZERO, Ok);
            return (true, Ok);
        }
        // arm 5: no valid plane and no recorded walkable — the re-probe.
        // 1. the candidate sphere onto the body's CURRENT centre (current minus
        //    check), invalidating the array so it rebuilds around that centre.
        let back = self.curr_center0() - self.spheres.first().map_or(Vec3::ZERO, |s| s.center);
        self.add_offset_to_check_pos(back);
        // 2. the ordinary ground seek with the caller's height and allowance;
        //    its return is not tested — only whether it recorded a polygon.
        let _ = self.step_down(height, zval);
        // 3./4. clear the plane pair; the candidate back to the destination.
        self.contact_plane = None;
        self.restore_check_pos(backup);
        // 5. the body's ONLY refusal.
        if self.walkable.is_none() {
            self.refuse(Refusal::EdgeSlide);
            self.report_slide(5, None, Vec3::ZERO, Collided);
            return (true, Collided);
        }
        // 6. clear again, re-express the RESTORED spheres in the polygon's frame
        //    (`cache_localspace_sphere` + `set_walkable_check_pos`), slide.
        self.contact_plane = None;
        let before = self.check.frame.origin;
        let (st, edge) = self.precipice_slide();
        self.report_slide(5, edge, self.check.frame.origin - before, st);
        (st == Collided, st)
    }

    fn report_slide(
        &mut self,
        arm: u8,
        crossed_edge: Option<(usize, Vec3)>,
        offset: Vec3,
        state: TransitionState,
    ) {
        self.slide = Some(SlideReport {
            arm,
            crossed_edge,
            offset,
            state,
        });
    }

    /// The pre-C1b `edge_slide`: arm 1, then COLLIDED for everything else —
    /// *"in the reduced form"*. Never called by production; see
    /// [`TransitionInput::reduced_edge_slide`].
    fn edge_slide_reduced(&mut self) -> TransitionState {
        if !self.edge_slide || !self.on_walkable {
            return Ok;
        }
        self.refuse(Refusal::EdgeSlide);
        Collided
    }

    /// **`CTransition::cliff_slide(plane)`** (§3.6.1, corrected): the slide
    /// line is the horizontal `(−c.y, c.x, 0)` of `c = contact.N × last_known.N`
    /// with `c.z` forced to 0; a degenerate line ⇒ OK with nothing moved; else
    /// the offset is ALWAYS `−|angle|·cn`, and only the recorded normal is
    /// chosen against the motion. ADJUSTED.
    fn cliff_slide(&mut self, contact: ContactPlane) -> TransitionState {
        let lk = self.last_known.map_or(Vec3::ZERO, |p| p.plane.normal);
        let mut c = contact.plane.normal.cross(lk);
        c.z = 0.0;
        let cn = Vec3::new(-c.y, c.x, 0.0);
        let len = cn.length();
        if len <= F_EPSILON {
            return Ok;
        }
        let cn = cn / len;
        let angle = cn.dot(self.motion());
        self.add_offset_to_check_pos(cn * -angle.abs());
        self.set_collision_normal(if angle <= 0.0 { cn } else { -cn });
        Adjusted
    }

    /// **`SPHEREPATH::precipice_slide`** (§3.6.1): the recorded polygon's
    /// crossed edge, its normal rotated to world and made to OPPOSE the motion
    /// (`dot(n, m) > 0 ⇒ −n`, strict), then `slide_sphere`. Not found ⇒
    /// COLLIDED. Clears the walkable slot either way.
    fn precipice_slide(&mut self) -> (TransitionState, Option<(usize, Vec3)>) {
        let Some(w) = self.walkable.take() else {
            self.refuse(Refusal::EdgeSlide);
            return (Collided, None);
        };
        // `cache_localspace_sphere(get_walkable_pos(), walkable_scale)`: the
        // RESTORED destination sphere[0] in the polygon's own frame.
        let off = get_block_offset(self.check.objcell.raw(), w.cell_id);
        let base = off + w.frame.origin;
        let Some(s0) = self.spheres.first().copied() else {
            self.refuse(Refusal::EdgeSlide);
            return (Collided, None);
        };
        let local = w.frame.global_to_local_vec(s0.center - base) / w.scale;
        let Some((edge, n_local)) = w.poly.find_crossed_edge(local, w.up) else {
            self.refuse(Refusal::EdgeSlide);
            return (Collided, None);
        };
        self.p_step_up = false;
        let mut n_world = w.frame.local_to_global_vec(n_local);
        let m = self.motion();
        if n_world.dot(m) > 0.0 {
            n_world = -n_world;
        }
        (self.slide_sphere(n_world), Some((edge, n_world)))
    }

    /// **`CSphere::slide_sphere(path, collisions, n, curr_center)`** (§3.6.1) —
    /// the family's one terminal. Records `n` as the collision normal, takes
    /// `P` = the contact plane or else the last-known one, and REPLACES the
    /// motion by its projection onto the line `n × P.N` (SLID), or refuses
    /// when nothing survives (`|proj|² < F_EPSILON`). Parallel normals: moving
    /// into the corner re-records `normalize(−m)` and COLLIDES; otherwise the
    /// motion is projected off `n` (SLID).
    fn slide_sphere(&mut self, n: Vec3) -> TransitionState {
        let m = self.motion();
        if n == Vec3::ZERO {
            let check0 = self.spheres.first().map_or(Vec3::ZERO, |s| s.center);
            let half = 0.5 * (self.curr_center0() - check0);
            self.add_offset_to_check_pos(half);
            return Adjusted;
        }
        self.set_collision_normal(n);
        // §3.6.1 reads P from `contact_plane_valid ? contact_plane :
        // last_known_contact_plane` and guards neither; with no last-known plane
        // at all retail reads whatever the slot holds. Unreachable from the
        // ground-seek arm (a standing body has one) — answered as a refusal and
        // named, rather than with an invented plane. [DERIVED]
        let Some(p) = self.contact_plane.or(self.last_known) else {
            self.refuse(Refusal::Unnamed);
            return Collided;
        };
        let pn = p.plane.normal;
        let l = n.cross(pn);
        let l2 = l.length_squared();
        if l2 >= F_EPSILON {
            let proj = l * (l.dot(m) / l2);
            self.report_sphere_slide(n, proj);
            if proj.length_squared() < F_EPSILON {
                self.refuse(Refusal::EdgeSlide);
                return Collided;
            }
            self.add_offset_to_check_pos(proj - m);
            return Slid;
        }
        if pn.dot(n) < 0.0 {
            let mut back = -m;
            let len = back.length();
            if len > F_EPSILON {
                back /= len;
                self.set_collision_normal(back);
            }
            self.refuse(Refusal::EdgeSlide);
            return Collided;
        }
        let proj = m - n * m.dot(n);
        self.report_sphere_slide(n, proj);
        self.add_offset_to_check_pos(n * -(m.dot(n)));
        Slid
    }

    /// Item CO3's record of one `slide_sphere`: the centre its normal was the
    /// radial of (`normal_from`, written by the hit test), the normal and the
    /// kept projection. Reporting only.
    fn report_sphere_slide(&mut self, normal: Vec3, proj: Vec3) {
        let (centre, at_candidate, index) =
            self.normal_from.unwrap_or((self.curr_center0(), false, 0));
        self.sphere_slide = Some(SphereSlide {
            curr: self.curr_center(index),
            centre,
            at_candidate,
            index,
            normal,
            proj,
            arm: self.family_arm,
        });
    }

    fn set_contact_plane(&mut self, plane: Plane, cell_id: u32, is_water: bool) {
        if trace_on() {
            eprintln!(
                "      [transition] set_contact_plane n {:?} d {:.4} cell {:#010x} is_water {is_water} (step_down {} step_up {} check_walkable {})",
                plane.normal, plane.d, cell_id, self.p_step_down, self.p_step_up, self.p_check_walkable
            );
        }
        self.contact_plane = Some(ContactPlane {
            plane,
            cell_id,
            is_water,
        });
    }

    fn set_collision_normal(&mut self, n: Vec3) {
        self.collision_normal = Some(n);
    }

    /// **`CObjCell::check_entry_restrictions(transition)`** — the housing barrier's
    /// admission, `collision.md` §3.16.3 exactly (item HB1; `[B1]`–`[B4]`), for a
    /// touched cell whose `restriction_obj` is non-zero. `OK_TS` or `COLLIDED_TS`.
    ///
    /// 1. No object in `object_info` → COLLIDED. Every transition this machine
    ///    runs is built from a [`TransitionInput`] and so has one; the arm is
    ///    unreachable here and not written.
    /// 2. The object has no weenie → OK. Every mover carries a [`super::Weenie`]
    ///    (a body with none is the default, whose `player` is false and takes
    ///    step 4's OK); not written.
    /// 3. `bypass = CanBypassMoveRestrictions()` — called always.
    /// 4. `IS_PLAYER` clear, or `restriction_obj == 0` (the caller's gate), or
    ///    `bypass` → OK. Only players are ever tested.
    /// 5. `GetObject(restriction_obj)` — no such object (or no weenie) →
    ///    **COLLIDED with no normal**: a barrier whose house the client has not
    ///    been sent refuses every player, the owner included.
    /// 6. `house.CanMoveInto(mover)` → OK.
    /// 7. Else the cell's `handle_move_restriction` (a land cell's axis normal,
    ///    §3.16.4; nothing for an EnvCell) and COLLIDED. `CanMoveInto`'s own tail
    ///    — the `PlayScript` of §3.16.7 — is the refusal RECORD this pushes; the
    ///    caller, which owns the option and the DAT, plays it.
    ///
    /// `land_cell` is `Some(cell id)` for a land cell (the normal is set from
    /// the cell's centre), `None` for an EnvCell.
    fn check_entry_restrictions(
        &mut self,
        restriction_obj: u32,
        land_cell: Option<u32>,
    ) -> TransitionState {
        // Step 3, then step 4's three OKs.
        let bypass = self.mover.bypass_move_restrictions;
        if !self.mover.weenie.player || bypass {
            return Ok;
        }
        let speed = self.global_velocity.length();
        // Step 5.
        let Some(house) = self.land.house(restriction_obj) else {
            self.restriction_refusals.push(RestrictionRefusal {
                house: restriction_obj,
                pscript: 0,
                speed,
                unknown_house: true,
            });
            self.refuse(Refusal::Restriction);
            return Collided;
        };
        // Step 6.
        if house.can_move_into(self.mover.id, self.mover.monarch) {
            return Ok;
        }
        // Step 7 — `CanMoveInto`'s refuse tail first (it runs inside the callee,
        // before the cell's `handle_move_restriction`), then the normal.
        let pscript = house.pscript;
        self.restriction_refusals.push(RestrictionRefusal {
            house: restriction_obj,
            pscript,
            speed,
            unknown_house: false,
        });
        if let Some(cell_id) = land_cell {
            self.handle_move_restriction_land(cell_id);
        }
        self.refuse(Refusal::Restriction);
        Collided
    }

    /// **`CLandCell::handle_move_restriction`** (`collision.md` §3.16.4, `[B5]`,
    /// `[B10]`): `d = curr_pos − cell.pos` (`Position::get_offset`, block-offset
    /// aware; `curr_pos` is the last ADOPTED position, never the refused
    /// candidate) against the square's CENTRE `((2i + 1)·12, (2j + 1)·12)` in its
    /// block, `half_square_length = 12`; then, in order: `d.y < −12 → (0,−1,0)`;
    /// `d.y > 12 → (0,+1,0)`; else `d.x < −12 → (−1,0,0)`; else `(+1,0,0)`. `z` is
    /// always 0. The normal points from the square toward the mover's side, y
    /// winning at a corner; a mover already inside (`|d| ≤ 12`) gets `(+1,0,0)`.
    fn handle_move_restriction_land(&mut self, cell_id: u32) {
        let low = cell_id & 0xFFFF;
        let (cx, cy) = ((low - 1) / 8, (low - 1) % 8);
        let centre = Vec3::new(cx as f32 * 24.0 + 12.0, cy as f32 * 24.0 + 12.0, 0.0);
        // The cell's centre expressed in `curr`'s block frame, as `get_offset` does.
        let off = get_block_offset(self.curr.objcell.raw(), cell_id);
        let d = self.curr.frame.origin - (centre + off);
        const HALF_SQUARE_LENGTH: f32 = 24.0 * 0.5;
        let n = if d.y < -HALF_SQUARE_LENGTH {
            Vec3::new(0.0, -1.0, 0.0)
        } else if d.y > HALF_SQUARE_LENGTH {
            Vec3::new(0.0, 1.0, 0.0)
        } else if d.x < -HALF_SQUARE_LENGTH {
            Vec3::new(-1.0, 0.0, 0.0)
        } else {
            Vec3::new(1.0, 0.0, 0.0)
        };
        self.set_collision_normal(n);
    }

    /// Record WHICH body refused, first writer wins (the innermost reason is
    /// the informative one). Reporting only — no rule reads it.
    fn refuse(&mut self, r: Refusal) {
        self.refusal.get_or_insert(r);
    }

    /// One rung of §3.7's **stationary-fall ladder**, and the whole of its arithmetic
    /// (CORRECTED by A·R81).
    ///
    /// The count goes `0 → 1` and `1 → 2` with **no** floor, then **3 with the
    /// synthetic floor**, and saturates at 3. The floor lands on the **THIRD** counted
    /// validation, not the second — which matters because `handle_all_collisions`
    /// reads the same counter at `≥ 2` to kill the velocity, so the velocity dies one
    /// validation *before* the floor appears. A floor at 2 collapses those two rungs
    /// into one and grounds a wedged body a whole validation early.
    ///
    /// The ladder is the object's, not the step's: it is armed only under `GRAVITY_PS`
    /// (a viewer object is excluded upstream), so a body with gravity off never counts
    /// and its resets are no-ops.
    fn count_stationary_fall(&mut self) {
        if !self.gravity {
            return;
        }
        self.frames_stationary_fall = (self.frames_stationary_fall + 1).min(3);
        if self.frames_stationary_fall >= 3 {
            // Manufacture a floor where the body is wedged: N = +Z through the
            // CURRENT sphere's bottom (`d = r − center.z` — after the blocked
            // arm's `check ← curr` these are the current position's spheres,
            // the body's own bottom, not the candidate's), in the check
            // position's cell, never water (§3.7, §3.7.2 (2) step 6 / (4)).
            // "With `CONTACT_OI` clear also `set_collision_normal(+Z)` and
            // `collided_with_environment := 1`" (A·R230; item WS1 — until then
            // the normal was set only when none was live, and the flag never).
            if let Some(s) = self.spheres.first() {
                let plane = Plane::new(Vec3::Z, s.radius - s.center.z);
                self.set_contact_plane(plane, self.check.objcell.raw(), false);
                if !self.contact {
                    self.set_collision_normal(Vec3::Z);
                    self.collided_env = true;
                }
            }
        }
    }

    /// `CTransition::validate_transition` (§3.7): adopt the step, or reject it and
    /// stay put — **a blocked step is not a failed transition** (§4).
    fn validate_transition(&mut self, state: TransitionState) {
        let mut redo = false;
        match state {
            Ok => {
                // Item CV1 — §3.12.1 (d): `curr_cell := check_cell` on the adoption.
                self.curr_cell_null = self.check_cell_null;
                // §3.7, CORRECTED by A·R81: the ladder counts a validation that **did
                // not land**, and an OK step whose check position EQUALS the current
                // one is one of those — it is the wedged body's ordinary outcome, and
                // resetting on it is what let a body jitter forever without ever
                // reaching the synthetic floor. Only an OK step that actually MOVED
                // resets the count.
                if self.check.objcell != self.curr.objcell
                    || !self.check.frame.is_equal(&self.curr.frame)
                {
                    self.curr = self.check;
                    self.frames_stationary_fall = 0;
                } else {
                    self.count_stationary_fall();
                }
            }
            _ => {
                self.blocked = true;
                self.refuse(Refusal::Unnamed);
                if let Some(lk) = self.last_known {
                    self.kill_velocity = true;
                    // §3.7: *"if the CURRENT center is still within radius + ε
                    // of that plane — re-promote it ('still standing where we
                    // stood')"* — `global_curr_center[0]`, the sphere at the
                    // position the quantum began at, not the refused
                    // candidate's (item QM1: a node step carrying a millimetre
                    // of z lifted the candidate off the plane and the test at
                    // the candidate dropped CONTACT for two quanta).
                    if let Some(s) = self.spheres.first() {
                        let off = get_block_offset(self.check.objcell.raw(), lk.cell_id);
                        let centre = self.curr_center0();
                        if lk.plane.dist(centre - off) < s.radius + F_EPSILON {
                            self.contact_plane = Some(lk);
                            if self.on_walkable {
                                redo = true;
                            }
                        }
                    }
                }
                if self.collision_normal.is_none() {
                    self.collision_normal = Some(Vec3::Z);
                }
                // The step's **translation** is what is rejected. Its rotation is not
                // swept and is kept, for the same reason §3.4's rotation-only branch
                // succeeds outright: a body that cannot move can still turn. Resetting
                // `check` to `curr` wholesale would discard the interpolated
                // orientation and leave a walker facing whatever stopped it forever.
                self.curr.frame.set_rotate(self.check.frame.quat());
                self.check = self.curr;
                self.cache_spheres();

                // §3.7: a blocked step counts unless it RE-LANDED on the last-known
                // plane (`redo`), which is a validation that did land and therefore
                // resets the count — the other half of the same rule the OK arm above
                // carries.
                if redo {
                    self.frames_stationary_fall = 0;
                } else {
                    self.count_stationary_fall();
                }
            }
        }
        // §3.4.1 (A·R213), the "produce" row: "at the end of every step,
        // `collision_normal_valid` ⇒ `COLLISIONINFO::set_sliding_normal(collision_normal)`
        // — which forces `z := 0` and `normalize_check_small`s, so a sliding
        // normal is always HORIZONTAL." A too-short normal is kept as it is
        // with the valid bit set (`normalize_check_small` leaves it); the next
        // quantum's `adjust_offset` drops it on `v·S ≥ 0`. `SetPositionInternal`
        // stores it on the object with the `SLIDING` transient (item CO5f).
        if let Some(n) = self.collision_normal {
            let mut s = Vec3::new(n.x, n.y, 0.0);
            let len = s.length();
            if len > F_EPSILON {
                s /= len;
            }
            self.sliding_normal = Some(s);
        }
        // §3.9.4 (A·R227), `last_known_contact_plane_valid`: "**`validate_transition`
        // writes `:= contact_plane_valid` at the end of every validate**
        // (`+0x297`)" — the whole word, not only its set half: a validate that
        // ended with NO plane forgets the last-known one, so a body airborne
        // for a step refuses its next landing by the BOUNCE path (the radial
        // as the collision normal), not the kill. "Last known" means *there
        // was a contact plane at the end of the previous step, or on the
        // object when the quantum began.* (Item LD1; until then only the set
        // half was written.)
        self.last_known = self.contact_plane;
        // The OBJECTINFO bits the next step reads (§3.7).
        self.contact = self.contact_plane.is_some();
        self.on_walkable = self.contact_plane.is_some_and(|cp| cp.plane.is_walkable());
        // §3.3 (A·R536) CLIENT: "no re-seed at the end of `validate_transition`"
        // — the allowance keeps the last writer's value; the next transition's
        // `SPHEREPATH::init` zeroes it (item SLOPE2 removed SLOPE1's re-seed).
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collide::{Body, FlatLandscape, Poly, Water};
    use ac_types::frame::{quat_for_heading, Frame};
    use ac_types::LandcellId;

    const BLOCK: u32 = 0x0102;

    fn at(x: f32, y: f32, z: f32) -> Position {
        let cell = Position::new(
            LandcellId((BLOCK << 16) | 1),
            Frame::new(Vec3::new(x, y, z), quat_for_heading(0.0)).unwrap(),
        );
        let mut p = cell;
        p.adjust_to_outside();
        p
    }

    fn standing_input() -> TransitionInput {
        TransitionInput {
            mover: Mover::default(),
            body: Body::player(),
            contact: true,
            on_walkable: true,
            edge_slide: true,
            step_down: true,
            path_clipped: false,
            gravity: true,
            contact_plane: None,
            last_known: None,
            sliding_normal: None,
            frames_stationary_fall: 0,
            velocity: Vec3::ZERO,
            global_velocity: Vec3::ZERO,
            reduced_edge_slide: false,
            one_level_walk: false,
            keep_contact_when_leaving: false,
            normal_at_candidate: false,
            ethereal_slides: false,
            uncarried_normal: false,
            cap_footprint_probe: false,
            insert: Insert::Transitional,
        }
    }

    /// Walking across flat ground keeps the body exactly `standing_offset` above the
    /// The ZERO normal of a refused step (A·R214, §3.4.1).
    ///
    /// The spec: *"a REFUSED step always leaves a valid sliding normal, sometimes
    /// a ZERO one"* — the discard arm manufactures `(0, 0, 1)` when no collision
    /// normal is live, `set_sliding_normal` flattens it to zero and leaves the
    /// flag standing; a live normal is flattened and normalised.
    #[test]
    fn a_refused_step_leaves_a_valid_possibly_zero_normal() {
        let land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        let here = at(100.0, 100.0, 10.005);
        let input = standing_input();
        let mut t = Transition::new(&input, &here, &here, &land);
        t.validate_transition(Collided);
        assert_eq!(
            t.sliding_normal,
            Some(Vec3::ZERO),
            "no collision normal: the manufactured (0,0,1) flattens to the ZERO normal, valid"
        );
        let mut t = Transition::new(&input, &here, &here, &land);
        t.set_collision_normal(Vec3::new(0.6, 0.0, 0.8));
        t.validate_transition(Collided);
        let s = t.sliding_normal.expect("a live collision normal is stored");
        assert!(
            (s - Vec3::X).length() < 1e-6,
            "flattened and normalised: {s:?}"
        );
    }

    /// **§3.7's stationary-fall ladder, CORRECTED by A·R81.** Two changes, and the
    /// test drives the counter through `transition()` rather than poking the field:
    ///
    /// 1. an **OK step whose check position equals the current one COUNTS**. It used
    ///    to reset, on the reading that only a *blocked* step could bump the ladder —
    ///    which meant a body whose steps all succeeded-in-place never reached the
    ///    floor at all.
    /// 2. the synthetic floor lands on the **THIRD** count, not the second, so
    ///    `handle_all_collisions`' `≥ 2` velocity kill stays one validation ahead of
    ///    it. Grounding at 2 collapses the two rungs into one.
    #[test]
    fn the_stationary_fall_ladder_counts_a_step_that_did_not_move() {
        let land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        // Inside a cell, not on its corner: at (96, 96) — a landcell seam — §3.8's
        // corrected pick (the LAST outdoor `find_terrain_poly` hit survives) hands
        // the id to a seam neighbour whose triangle also holds the point, so the
        // check position's CELL differs from the current one and the OK arm reads
        // the step as moved. That is the seam's question (`BACKLOG.md`), not the
        // ladder's.
        let here = at(100.0, 100.0, 10.005);
        // A zero-length step: the body is where it already was, so the validation is
        // OK and the check position equals the current one.
        let mut input = standing_input();
        let mut seen = Vec::new();
        let mut planes = Vec::new();
        for _ in 0..4 {
            let r = transition(&input, &here, &here, &land).unwrap();
            seen.push(r.frames_stationary_fall);
            planes.push(r.contact_plane.map(|c| (c.plane.normal, c.plane.d)));
            input.frames_stationary_fall = r.frames_stationary_fall;
        }
        assert_eq!(
            seen,
            vec![1, 2, 3, 3],
            "0→1→2→3 and saturate; the old rule stayed at 0 forever"
        );
        // **And the FLOOR lands on the third, not the second.** The synthetic plane
        // is `N = +Z, d = r − center.z` — the sphere BOTTOM — which on this ground
        // sits a hair under the land plane it replaces, so the swap is observable
        // without reaching inside the machine. Grounding at 2 moves it one call
        // earlier and collapses the rung `handle_all_collisions`' `≥ 2` velocity
        // kill occupies.
        assert_eq!(planes[0], planes[1], "counts 1 and 2 keep the LAND's plane");
        assert_ne!(
            planes[1], planes[2],
            "count 3 replaces it with the synthetic floor"
        );
        assert_eq!(
            planes[2], planes[3],
            "and it stays once the ladder saturates"
        );

        // A step that MOVES resets it, which is why a walking object is never
        // grounded by the ladder however long it walks.
        input.frames_stationary_fall = 2;
        let moved = transition(&input, &here, &at(97.0, 96.0, 10.005), &land).unwrap();
        assert_eq!(
            moved.frames_stationary_fall, 0,
            "an OK step that moved resets"
        );
    }

    /// plane — the standing law, on synthetic ground.
    #[test]
    fn a_step_across_flat_ground_lands_on_the_standing_law() {
        let land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        let begin = at(96.0, 96.0, 10.005);
        let end = at(97.0, 96.0, 10.005);
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        assert!(
            (r.position.origin().x - 97.0).abs() < 1e-3,
            "{:?}",
            r.position
        );
        assert!(
            (r.position.origin().z - 10.005).abs() < 1e-3,
            "{:?}",
            r.position
        );
        assert!(r.contact_plane.is_some_and(|c| c.plane.is_walkable()));
    }

    /// Walking downhill snaps to the slope: the candidate frame holds z, the machine
    /// pulls the body down onto the ground (§3.4's ground seek). This is
    /// **ground-follow**, the behaviour `phys-track` had to exclude from its metric.
    #[test]
    fn walking_downhill_follows_the_ground() {
        // A 20° slope descending towards +x: z = c − tan(20°)·x, so n ∝ (tan θ, 0, 1).
        let n = Vec3::new(20f32.to_radians().tan(), 0.0, 1.0).normalize();
        let land = FlatLandscape::block(BLOCK, 10.0, n);
        let plane = land.cell(0x0102_0025).unwrap().polys[0].plane;
        let (x0, y0) = (108.0f32, 108.0);
        let z0 = plane.z_at(x0, y0).unwrap();
        let begin = at(x0, y0, z0 + 0.005);
        // The integrator moves horizontally only — the terrain is what changes z.
        let end = at(x0 + 2.0, y0, z0 + 0.005);
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        let want = plane.z_at(r.position.origin().x, y0).unwrap() + 0.005;
        assert!(
            (r.position.origin().z - want).abs() < 0.01,
            "z {} want {want}",
            r.position.origin().z
        );
        // Downhill the offset leaves the plane, so the full horizontal distance is
        // covered and the body simply drops onto the slope.
        assert!(
            r.position.origin().x > x0 + 1.9,
            "x {}",
            r.position.origin().x
        );
        assert!(r.position.origin().z < z0, "downhill must lose height");
        assert!(r.contact_plane.is_some_and(|c| c.plane.is_walkable()));
    }

    /// Uphill, the same law pushes the body *out* of the slope — and the offset that
    /// goes **into** the contact plane is projected onto it, so a climber covers less
    /// ground per step than a walker on the flat (§3.4's `adjust_offset`).
    #[test]
    fn walking_uphill_is_pushed_out_of_the_slope() {
        let theta = 20f32.to_radians();
        let n = Vec3::new(theta.tan(), 0.0, 1.0).normalize();
        let land = FlatLandscape::block(BLOCK, 10.0, n);
        let plane = land.cell(0x0102_0025).unwrap().polys[0].plane;
        let (x0, y0) = (108.0f32, 108.0);
        let z0 = plane.z_at(x0, y0).unwrap();
        let begin = at(x0, y0, z0 + 0.005);
        let end = at(x0 - 2.0, y0, z0 + 0.005); // −x is uphill on this plane
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        let want = plane.z_at(r.position.origin().x, y0).unwrap() + 0.005;
        assert!((r.position.origin().z - want).abs() < 0.01);
        assert!(r.position.origin().z > z0, "uphill must gain height");
        let travelled = x0 - r.position.origin().x;
        let expected = 2.0 * theta.cos() * theta.cos();
        assert!(
            (travelled - expected).abs() < 0.05,
            "climbing 2 m of animation offset covers {travelled} m of ground, the              projection onto a {}° plane says {expected}",
            theta.to_degrees()
        );
    }

    /// A slope steeper than the shipped 48.38° gate cannot be stood on: no contact
    /// plane, so gravity stays on.
    #[test]
    fn a_too_steep_slope_is_not_walkable() {
        let steep = Vec3::new(-60f32.to_radians().tan(), 0.0, 1.0).normalize();
        assert!(steep.z < consts::FLOOR_Z);
        let land = FlatLandscape::block(BLOCK, 10.0, steep);
        let plane = land.cell(0x0102_0025).unwrap().polys[0].plane;
        let (x0, y0) = (108.0f32, 108.0);
        let z0 = plane.z_at(x0, y0).unwrap();
        let mut input = standing_input();
        input.on_walkable = false; // falling onto it
        input.contact = false;
        let begin = at(x0, y0, z0 + 3.0);
        let end = at(x0, y0, z0 + 0.005);
        let r = transition(&input, &begin, &end, &land).unwrap();
        // It may become a *contact* plane (the landing allowance is 5°) but never a
        // walkable one — that difference is what §4 warns about.
        assert!(
            r.contact_plane.is_none() || !r.contact_plane.unwrap().plane.is_walkable(),
            "a 60° slope must not be walkable: {:?}",
            r.contact_plane
        );
    }

    /// A 45° slope *is* walkable — because the shipped gate is 48.4°, not 60°.
    #[test]
    fn a_forty_five_degree_slope_is_walkable_because_of_the_bug() {
        let n = Vec3::new(-1.0, 0.0, 1.0).normalize();
        let land = FlatLandscape::block(BLOCK, 10.0, n);
        let plane = land.cell(0x0102_0025).unwrap().polys[0].plane;
        let z0 = plane.z_at(108.0, 108.0).unwrap();
        let begin = at(108.0, 108.0, z0 + 0.005);
        let end = at(108.5, 108.0, z0 + 0.005);
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        assert!(r.contact_plane.is_some_and(|c| c.plane.is_walkable()));
    }

    /// Partially-water cells are passable, and the body stands `depth` under.
    #[test]
    fn a_partially_water_cell_sinks_the_body() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        for c in 1..=64u32 {
            let cell = land.cell_mut((BLOCK << 16) | c).unwrap();
            cell.water = Water::Partially;
            cell.corner_water = [true, true, true, true];
        }
        let begin = at(108.0, 108.0, 10.005 - 0.45);
        let end = at(108.5, 108.0, 10.005 - 0.45);
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        assert!(
            (r.position.origin().z - (10.005 - 0.45)).abs() < 0.02,
            "z {}",
            r.position.origin().z
        );
    }

    /// A body with no ground under it (unloaded landscape) falls: the transition
    /// leaves it where the integrator put it, with no contact plane.
    #[test]
    fn without_ground_the_body_keeps_falling() {
        let land = crate::collide::EmptyLandscape;
        let mut input = standing_input();
        input.on_walkable = false;
        input.contact = false;
        let begin = at(108.0, 108.0, 40.0);
        let end = at(108.0, 108.0, 39.0);
        let r = transition(&input, &begin, &end, &land).unwrap();
        assert!(r.contact_plane.is_none());
        assert!((r.position.origin().z - 39.0).abs() < 1e-3);
    }

    /// A wall (a vertical static polygon) blocks the step instead of being walked
    /// through.
    #[test]
    fn a_wall_blocks_the_step() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        // A vertical quad across x = 109, two triangles, wound so its plane
        // FACES the approaching body (normal −X): `bsp.md` §3.7's
        // `pos_hits_sphere` counts only faces the motion runs INTO, so a
        // static's wall is one-sided, as the record's winding says (item CO1
        // — the flattened arm before it tested both faces).
        let a = Vec3::new(109.0, 100.0, 10.0);
        let b = Vec3::new(109.0, 116.0, 10.0);
        let c = Vec3::new(109.0, 116.0, 14.0);
        let d = Vec3::new(109.0, 100.0, 14.0);
        let mk = |p: [Vec3; 3]| {
            let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
            Poly {
                verts: p,
                plane: Plane::new(n, -n.dot(p[0])),
            }
        };
        land.shapes_in(
            0x0102_0025,
            vec![Shape::Poly(mk([a, d, c])), Shape::Poly(mk([a, c, b]))],
        );
        let begin = at(108.0, 108.0, 10.005);
        let end = at(110.0, 108.0, 10.005);
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        assert!(r.blocked, "the wall did not block the step");
        assert!(
            r.position.origin().x < 109.0,
            "the body walked through a wall to {}",
            r.position.origin().x
        );
    }

    /// The body stands on a static's walkable top surface — §3.9's "standing on a
    /// bridge deck", which is what §6 C6 measures on real captures.
    #[test]
    fn a_static_deck_is_stood_on() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        // A horizontal deck at z = 11, covering the cell's middle.
        let quad = [
            Vec3::new(100.0, 100.0, 11.0),
            Vec3::new(116.0, 100.0, 11.0),
            Vec3::new(116.0, 116.0, 11.0),
            Vec3::new(100.0, 116.0, 11.0),
        ];
        let mk = |p: [Vec3; 3]| Poly {
            verts: p,
            plane: Plane::new(Vec3::Z, -11.0),
        };
        land.shapes_in(
            0x0102_0025,
            vec![
                Shape::Poly(mk([quad[0], quad[1], quad[2]])),
                Shape::Poly(mk([quad[0], quad[2], quad[3]])),
            ],
        );
        let begin = at(108.0, 108.0, 11.005);
        let end = at(108.5, 108.0, 11.005);
        let r = transition(&standing_input(), &begin, &end, &land).unwrap();
        assert!(
            (r.position.origin().z - 11.005).abs() < 0.01,
            "the body left the deck: z {}",
            r.position.origin().z
        );
        assert!(r.contact_plane.is_some_and(|c| c.cell_id != 0));
    }

    // ---- indoors (§3.12) --------------------------------------------------------

    /// The interior cell id the room tests live in, and the room's placement:
    /// deliberately **rotated and offset**, because §3.12(a) step 4's re-base
    /// into the cell's own frame is the step with no outdoor analogue and a
    /// test in an axis-aligned identity-framed room cannot see it missing
    /// (`envcell.md`: 806 of 935 sampled retail cells are rotated).
    const ROOM: u32 = (BLOCK << 16) | 0x0100;

    fn room_frame() -> Frame {
        Frame::new(Vec3::new(30.0, 40.0, 12.0), quat_for_heading(37.0)).expect("unit quat")
    }

    /// A point in the room's own frame, expressed in the block frame.
    fn in_room(local: Vec3) -> Vec3 {
        let f = room_frame();
        f.origin + f.local_to_global_vec(local)
    }

    fn room_land() -> FlatLandscape {
        let mut l = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        // Floor at z = 0 in the cell's frame, 10 m square, 4 m tall.
        l.add_room(ROOM, room_frame(), 10.0, 4.0, 0.0);
        open_air(&mut l, ROOM);
        l
    }

    /// The room's one physics leaf is its AIR — the space the body stands in —
    /// so it is not `solid`. `add_room` builds the leaf with the flag set, and
    /// `bsp.md` §3.1's first arm (item CR1) reads it: under `PLACEMENT_INSERT`
    /// `solid_check` is 1 for a cell's tree and §3.2's leaf answers `flag ∧
    /// solid → 1` before any polygon — §3.7.2: "a body cannot be *placed*
    /// inside the box". The step-down's confirming PLACEMENT insert
    /// (`collision.md` §3.6) therefore refused every position in a room whose
    /// only leaf was solid, which is a closed box and not a room.
    fn open_air(land: &mut FlatLandscape, cell: u32) {
        land.env_mut(cell).expect("the room").physics_bsp.solid = false;
    }

    fn at_room(local: Vec3) -> Position {
        Position::new(
            LandcellId(ROOM),
            Frame::new(in_room(local), quat_for_heading(0.0)).expect("unit quat"),
        )
    }

    /// An interior cell that is **not loaded** is §3.8's ordinary unloaded cell:
    /// the id is tracked, nothing collides, and the transition still runs. This
    /// replaces the refusal B.2 removed — the old behaviour was to return `None`
    /// for every indoor position, loaded or not.
    #[test]
    fn an_unloaded_indoor_cell_contributes_nothing_but_does_not_refuse() {
        let land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        let indoor = at_room(Vec3::new(5.0, 5.0, 1.0));
        let r = transition(&standing_input(), &indoor, &indoor, &land).expect("no refusal");
        assert!(
            r.contact_plane.is_none(),
            "no geometry, so nothing to stand on"
        );
    }

    /// The standing law is the SAME law indoors: the first sphere's bottom sits
    /// exactly on the floor plane, so the origin sits `+0.005` above it — and
    /// the floor is one of the cell BSP's own polygons, found through the tree,
    /// in a rotated cell frame.
    #[test]
    fn a_body_stands_on_an_env_cell_floor_at_the_same_offset() {
        let land = room_land();
        let floor = in_room(Vec3::new(5.0, 5.0, 0.0)).z;
        // Dropped in a metre above the floor.
        let begin = at_room(Vec3::new(5.0, 5.0, 1.0));
        let r = transition(&standing_input(), &begin, &begin, &land).expect("no refusal");
        // The room's frame is a pure-Z heading, which a horizontal floor plane
        // is invariant under -- so this test canNOT see §3.12(a) step 4's
        // re-base go missing. `a_body_is_stopped_by_an_env_cell_wall` is the
        // one that pins it, and it was sabotage-checked for exactly that.
        let cp = r.contact_plane.expect("the room floor");
        assert_eq!(
            cp.cell_id, ROOM,
            "the contact plane names the interior cell"
        );
        assert!(
            (r.position.origin().z - (floor + 0.005)).abs() < 0.01,
            "indoor standing z {} is not floor {} + 0.005",
            r.position.origin().z,
            floor
        );
    }

    /// Walking into an interior wall stops the body, and reports it as an
    /// ENVIRONMENT collision — the same flag a building sets (§3.12(a) step 6),
    /// not an object one.
    #[test]
    fn a_body_is_stopped_by_an_env_cell_wall() {
        let land = room_land();
        // Standing a metre from the +x wall (local x = 10), walking into it.
        let begin = at_room(Vec3::new(9.0, 5.0, 0.005));
        let end = at_room(Vec3::new(12.0, 5.0, 0.005));
        let r = transition(&standing_input(), &begin, &end, &land).expect("no refusal");
        assert!(r.collided_env, "an indoor wall is an environment collision");
        let f = room_frame();
        let travelled = f.global_to_local_vec(r.position.origin() - f.origin).x - 9.0;
        assert!(
            travelled < 1.0,
            "the body walked {travelled} m into a wall 1 m away"
        );
    }

    /// Nothing stops the body crossing the room, which is the control the wall
    /// test needs: a machine that refused every indoor step would pass that one.
    #[test]
    fn a_body_walks_across_the_room() {
        let land = room_land();
        let begin = at_room(Vec3::new(2.0, 5.0, 0.005));
        let end = at_room(Vec3::new(7.0, 5.0, 0.005));
        let r = transition(&standing_input(), &begin, &end, &land).expect("no refusal");
        let f = room_frame();
        let x = f.global_to_local_vec(r.position.origin() - f.origin).x;
        assert!(x > 6.5, "the body only reached local x {x} of 7.0");
        assert!(!r.collided_env, "an open floor is not a collision");
    }

    /// §3.12(d): a resident neighbour is admitted by ITS OWN cell BSP, not by
    /// the portal polygon — the sentence §3.12 calls the most important one for
    /// B.2. The portal here is placed so the body has NOT reached its plane;
    /// gating on the polygon would refuse the neighbour.
    #[test]
    fn a_resident_neighbour_is_admitted_by_its_own_cell_bsp() {
        let mut land = room_land();
        let other = (BLOCK << 16) | 0x0101;
        // A second room butted against the first along +x, overlapping it by a
        // metre so a body near the shared wall is inside both boundaries.
        let f = room_frame();
        let next = Frame::new(
            f.origin + f.local_to_global_vec(Vec3::new(9.0, 0.0, 0.0)),
            f.quat(),
        )
        .expect("unit quat");
        land.add_room(other, next, 10.0, 4.0, 0.0);
        // The portal's polygon sits at local x = 20 — far past the body — so a
        // portal-polygon gate would never fire.
        let poly = bsp::NPoly {
            verts: vec![
                Vec3::new(20.0, 0.0, 0.0),
                Vec3::new(20.0, 10.0, 0.0),
                Vec3::new(20.0, 10.0, 4.0),
                Vec3::new(20.0, 0.0, 4.0),
            ],
            plane: Plane::new(Vec3::X, -20.0),
        };
        land.env_mut(ROOM).expect("the room").portals = vec![super::super::EnvPortal {
            other_cell_id: other,
            other_portal_id: 0,
            side_negative: true,
            poly: Some(poly),
        }];
        land.env_mut(ROOM).expect("the room").stab_list = vec![other];

        let begin = at_room(Vec3::new(9.5, 5.0, 0.005));
        let mut t = Transition::new(&standing_input(), &begin, &begin, &land);
        t.touched_cells();
        assert!(
            t.cells.contains(&other),
            "the resident neighbour was not admitted: {:?}",
            t.cells
        );
        assert!(t.hits_interior_cell, "§3.12(c) sets hits_interior_cell");
    }

    /// Walking through the shared wall of two rooms **changes the body's cell**:
    /// §3.8's new-cell pick, resolved through the neighbour's own CELL BSP. This
    /// is the hand-off the item exists for — without it a body crosses a portal
    /// and keeps reporting the cell it started in.
    #[test]
    fn crossing_into_a_neighbour_changes_the_bodys_cell() {
        let mut land = room_land();
        let other = (BLOCK << 16) | 0x0101;
        let f = room_frame();
        // The neighbour starts at local x = 9, so 9..10 is shared and 10..19 is
        // only the neighbour's.
        let next = Frame::new(
            f.origin + f.local_to_global_vec(Vec3::new(9.0, 0.0, 0.0)),
            f.quat(),
        )
        .expect("unit quat");
        land.add_room(other, next, 10.0, 4.0, 0.0);
        open_air(&mut land, other);
        // The doorway: a portal is a HOLE, so neither room's physics tree covers
        // the shared face. Faces are floor, -x, +x, -y, +y, ceiling.
        land.open_wall(ROOM, 2);
        land.open_wall(other, 1);
        land.env_mut(ROOM).expect("the room").portals = vec![super::super::EnvPortal {
            other_cell_id: other,
            other_portal_id: 0,
            side_negative: true,
            poly: Some(bsp::NPoly {
                verts: vec![
                    Vec3::new(9.5, 0.0, 0.0),
                    Vec3::new(9.5, 10.0, 0.0),
                    Vec3::new(9.5, 10.0, 4.0),
                    Vec3::new(9.5, 0.0, 4.0),
                ],
                plane: Plane::new(Vec3::X, -9.5),
            }),
        }];
        land.env_mut(ROOM).expect("the room").stab_list = vec![other];

        // Start inside the overlap, where BOTH boundaries contain the body: the
        // pick must take the FIRST array entry that contains it, which is the
        // start cell, so this asserts the pick does not thrash.
        let begin = at_room(Vec3::new(9.5, 5.0, 0.005));
        let r = transition(&standing_input(), &begin, &begin, &land).expect("no refusal");
        assert_eq!(
            r.position.objcell.raw(),
            ROOM,
            "standing still must not move the body between cells"
        );

        // Now walk past local x = 10, which only the neighbour contains.
        let end = at_room(Vec3::new(12.0, 5.0, 0.005));
        let r = transition(&standing_input(), &begin, &end, &land).expect("no refusal");
        assert_eq!(
            r.position.objcell.raw(),
            other,
            "the body did not hand off to the neighbour (still {:#010x})",
            r.position.objcell.raw()
        );
        assert!(!r.collided_env, "the shared wall is a portal, not a wall");
    }

    /// §3.12(c)'s no-load prune: an interior id that is neither the start cell
    /// nor a member of its stab list is removed from the array.
    #[test]
    fn the_stab_list_bounds_the_touched_cell_array() {
        let mut land = room_land();
        let stranger = (BLOCK << 16) | 0x0202;
        // An ABSENT neighbour, admitted by the portal-plane arm, but not in the
        // stab list — the prune must drop it.
        let poly = bsp::NPoly {
            verts: vec![
                Vec3::new(10.0, 0.0, 0.0),
                Vec3::new(10.0, 10.0, 0.0),
                Vec3::new(10.0, 10.0, 4.0),
                Vec3::new(10.0, 0.0, 4.0),
            ],
            plane: Plane::new(Vec3::X, -10.0),
        };
        land.env_mut(ROOM).expect("the room").portals = vec![super::super::EnvPortal {
            other_cell_id: stranger,
            other_portal_id: 0,
            side_negative: true,
            poly: Some(poly),
        }];
        let begin = at_room(Vec3::new(9.8, 5.0, 0.005));

        // With the stranger in the stab list it is admitted...
        land.env_mut(ROOM).expect("the room").stab_list = vec![stranger];
        let mut t = Transition::new(&standing_input(), &begin, &begin, &land);
        t.touched_cells();
        assert!(t.cells.contains(&stranger), "{:?}", t.cells);

        // ...and with an empty stab list the same portal admits it and the
        // prune takes it straight back out.
        land.env_mut(ROOM).expect("the room").stab_list = Vec::new();
        let mut t = Transition::new(&standing_input(), &begin, &begin, &land);
        t.touched_cells();
        assert!(!t.cells.contains(&stranger), "{:?}", t.cells);
    }

    // ---- `collision.md` §3.13: a dynamic object in the body's path ----
    //
    // The three arms, one test each, plus the two details that are easy to lose:
    // that BOTH bits are needed for the silent arm, and that the step-down probe
    // ignores an ethereal obstruction.

    /// A door leaf across the body's path, as two triangles of a vertical quad.
    fn leaf_at(x: f32) -> Vec<Shape> {
        let a = Vec3::new(x, 100.0, 10.0);
        let b = Vec3::new(x, 116.0, 10.0);
        let c = Vec3::new(x, 116.0, 14.0);
        let d = Vec3::new(x, 100.0, 14.0);
        let mk = |p: [Vec3; 3]| {
            let n = (p[1] - p[0]).cross(p[2] - p[0]).normalize();
            Poly {
                verts: p,
                plane: Plane::new(n, -n.dot(p[0])),
            }
        };
        vec![Shape::Poly(mk([a, b, c])), Shape::Poly(mk([a, c, d]))]
    }

    /// The cell the body walks through in these tests.
    const DOOR_CELL: u32 = 0x0102_0025;

    fn walk_east(land: &FlatLandscape) -> TransitionResult {
        let begin = at(108.0, 108.0, 10.005);
        let end = at(110.0, 108.0, 10.005);
        transition(&standing_input(), &begin, &end, land).unwrap()
    }

    /// Row 3 — neither bit: the non-OK state propagates and **the body stops**.
    #[test]
    fn a_closed_door_stops_the_body() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        land.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 0xDEAD_BEEF,
                weenie: Default::default(),
                parent: false,
                // 0x10008 — the state 190,759 retail closed-door creates carry:
                // HAS_PHYSICS_BSP | REPORT_COLLISIONS, no ETHEREAL.
                state: 0x0001_0008,
                shapes: leaf_at(109.0),
            },
        );
        let r = walk_east(&land);
        assert!(r.blocked, "a closed door did not stop the step");
        assert!(
            r.position.origin().x < 109.0,
            "the body walked through a closed door to {}",
            r.position.origin().x
        );
        // §3.13's recording tail: a DYNAMIC target goes to `add_object`, not to
        // `collided_with_environment`. A caller reading `collided_env` to mean
        // "I hit something" would misattribute the door to the building.
        assert!(!r.collided_env, "a door is not an environment collision");
        assert!(r.collision_normal.is_some(), "the door recorded no normal");
    }

    /// Row 3, second case — `IGNORE_COLLISIONS_PS` **alone** still blocks.
    ///
    /// 42,193 of 232,955 solid door creates carry `0x10018` (§3.13's own
    /// unexplained tail). A client that took either bit for the silent arm would
    /// walk through every one of them.
    #[test]
    fn ignore_collisions_without_ethereal_still_stops_the_body() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        land.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 1,
                weenie: Default::default(),
                parent: false,
                state: 0x0001_0018,
                shapes: leaf_at(109.0),
            },
        );
        assert!(walk_east(&land).blocked, "0x10018 let the body through");
    }

    /// Row 2 — `ETHEREAL_PS` alone: the geometry is tested and the result is
    /// overwritten with OK. The body passes, and the sweep is left exactly as it
    /// was found.
    #[test]
    fn an_ethereal_door_reports_and_passes() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        land.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 2,
                weenie: Default::default(),
                parent: false,
                // 0x1000c — the state 5,665 retail OPEN doors are delivered with.
                state: 0x0001_000C,
                shapes: leaf_at(109.0),
            },
        );
        let r = walk_east(&land);
        assert!(!r.blocked, "an ethereal door blocked the step");
        assert!(
            r.position.origin().x > 109.0,
            "the body stopped short at {}",
            r.position.origin().x
        );
        assert!(
            r.collision_normal.is_none(),
            "the pass left a normal behind"
        );
    }

    /// Row 1 — both bits: `OK_TS` **before touching any geometry**.
    #[test]
    fn both_bits_pass_silently() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        land.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 3,
                weenie: Default::default(),
                parent: false,
                state: 0x0001_001C,
                shapes: leaf_at(109.0),
            },
        );
        let r = walk_east(&land);
        assert!(!r.blocked);
        assert!(r.collision_normal.is_none());
    }

    /// **The mechanism §3.13 is actually about**: the leaf MOVES, and that alone
    /// is what unblocks the body. Same object, same `PhysicsState` — no state
    /// change is ever sent while a door swings (`messages-inbound.md` §3.7.11) —
    /// and only the geometry differs.
    #[test]
    fn an_opened_door_passes_by_geometry_with_no_state_change() {
        const CLOSED: u32 = 0x0001_0008;
        let mut shut = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        shut.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 4,
                weenie: Default::default(),
                parent: false,
                state: CLOSED,
                shapes: leaf_at(109.0),
            },
        );
        assert!(walk_east(&shut).blocked);

        // The leaf has swung aside: the SAME state word, geometry out of the
        // sweep. `ac_world::seq` + `partcoll::place_parts` are what produce this in
        // production; here it is the endpoint of that, stated directly.
        let mut open = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        let mut swung = leaf_at(109.0);
        for s in &mut swung {
            if let Shape::Poly(p) = s {
                for v in &mut p.verts {
                    v.y += 20.0;
                }
                p.plane.d -= p.plane.normal.y * 20.0;
            }
        }
        open.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 4,
                weenie: Default::default(),
                parent: false,
                state: CLOSED,
                shapes: swung,
            },
        );
        let r = walk_east(&open);
        assert!(!r.blocked, "the opened leaf still blocked");
        assert!(r.position.origin().x > 109.0);
    }

    /// A body standing over an ethereal object must not find ground on it: §3.13's
    /// ethereal arm "returns immediately when `SPHEREPATH::step_down` is set".
    #[test]
    fn a_step_down_probe_ignores_an_ethereal_obstruction() {
        let mut land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        // A horizontal ETHEREAL deck at z = 11, right where a step-down probe
        // would look. Were the ethereal arm not short-circuited the probe would
        // still test it, and this asserts the whole sweep is unchanged by it.
        let quad = [
            Vec3::new(100.0, 100.0, 11.0),
            Vec3::new(116.0, 100.0, 11.0),
            Vec3::new(116.0, 116.0, 11.0),
            Vec3::new(100.0, 116.0, 11.0),
        ];
        let mk = |p: [Vec3; 3]| Poly {
            verts: p,
            plane: Plane::new(Vec3::Z, -11.0),
        };
        land.dynamic_in(
            DOOR_CELL,
            super::super::DynObject {
                id: 5,
                weenie: Default::default(),
                parent: false,
                state: 0x0001_000C,
                shapes: vec![
                    Shape::Poly(mk([quad[0], quad[1], quad[2]])),
                    Shape::Poly(mk([quad[0], quad[2], quad[3]])),
                ],
            },
        );
        let r = walk_east(&land);
        assert!(!r.blocked);
        // Still standing on the terrain at 10.005, not lifted onto the deck.
        assert!(
            (r.position.origin().z - 10.005).abs() < 0.02,
            "z {}",
            r.position.origin().z
        );
    }

    /// A cell with no dynamics behaves exactly as it did before §3.13 — the
    /// default `Landscape::dynamics` is empty, and nothing else changed.
    #[test]
    fn a_cell_with_no_dynamics_is_unchanged() {
        let land = FlatLandscape::block(BLOCK, 10.0, Vec3::Z);
        let r = walk_east(&land);
        assert!(!r.blocked);
        assert!(r.position.origin().x > 109.0);
    }

    // ---- the camera sweep (`render/camera.md` §3.11 / §3.11.1) -------------

    /// The eye sphere's radius, `SmartBox::SmartBox`'s `viewer_sphere`.
    const EYE: f32 = 0.3;

    /// Sweep the eye in the rotated room from `from` by `dx` along the room's
    /// own x, under `state`; the local x it came to rest at, and the sweep.
    fn sweep_x(from: Vec3, dx: f32, state: u32) -> (f32, ViewerSweep) {
        let land = room_land();
        let begin = at_room(from);
        let end = at_room(from + Vec3::new(dx, 0.0, 0.0));
        let v = viewer_transition(state, EYE, &begin, &end, &land).expect("a sweep");
        let f = room_frame();
        (f.global_to_local_vec(v.position.origin() - f.origin).x, v)
    }

    /// §3.11.1's law at the default 2.87 m: `floor(2.87 / 0.3) + 1 = 10` steps,
    /// and a clear sightline lands on the sought eye **exactly** — the short
    /// last step is the remainder, not a full radius past the end.
    #[test]
    fn a_clear_viewer_sweep_takes_ten_steps_and_reaches_the_eye() {
        let (x, v) = sweep_x(Vec3::new(5.0, 5.0, 2.0), 2.87, object_info::VIEWER);
        assert_eq!(v.num_steps, 10);
        assert!(!v.stopped);
        assert!(
            (x - 7.87).abs() < 1e-4,
            "clear sweep ended at x {x}, not 7.87"
        );
        assert_eq!(v.position.objcell, LandcellId(ROOM));
        // A sweep shorter than one radius is one short step (`floor(n) + 1`).
        let (x, v) = sweep_x(Vec3::new(5.0, 5.0, 2.0), 0.2, object_info::VIEWER);
        assert_eq!(v.num_steps, 1);
        assert!((x - 5.2).abs() < 1e-4);
    }

    /// **§3.3.1 on the camera**: behind a wall the eye rests TOUCHING it — the
    /// 0.3 m sphere's contact, inside §3.6's 0.02-of-a-step bracket and never
    /// through it — and with `PERFECT_CLIP_OI` off it rests at the last clean
    /// STEP instead, `floor(1.15 / 0.3) · 0.3 = 0.9` m out, 0.25 m short.
    #[test]
    fn the_eye_clips_onto_the_wall_and_without_perfect_clip_stops_a_step_short() {
        // The −x wall is the plane x = 0; the eye touches it at x = 0.3, which
        // is 1.15 m from a pivot at x = 1.45 — mid-way through the 4th step.
        let pivot = Vec3::new(1.45, 5.0, 2.0);
        let (x, v) = sweep_x(pivot, -2.87, object_info::VIEWER);
        assert_eq!(v.num_steps, 10);
        assert!(
            (EYE - 1e-4..=EYE + 0.02 * EYE + 1e-4).contains(&x),
            "perfect clip left the eye at x {x}, not on the contact at {EYE}"
        );
        let (y, v) = sweep_x(
            pivot,
            -2.87,
            object_info::VIEWER & !object_info::PERFECT_CLIP,
        );
        assert!(
            v.stopped,
            "without the bit the step is rejected and the sweep stops"
        );
        assert!(
            (y - (1.45 - 0.9)).abs() < 1e-4,
            "without the bit the eye should rest at the last clean step (x 0.55), got {y}"
        );
    }

    /// The same wall with the pivot a whole number of radii out: both arms
    /// agree, which is the control that says the difference above is the bit
    /// and not the geometry.
    #[test]
    fn on_a_step_boundary_both_arms_agree() {
        let pivot = Vec3::new(1.5, 5.0, 2.0);
        let (x, _) = sweep_x(pivot, -2.87, object_info::VIEWER);
        let (y, _) = sweep_x(
            pivot,
            -2.87,
            object_info::VIEWER & !object_info::PERFECT_CLIP,
        );
        assert!((x - y).abs() < 0.02 * EYE + 1e-3, "{x} vs {y}");
    }
}

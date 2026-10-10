//! MoveTo / TurnTo — the autonomous navigation loop. From
//! `specs/physics/movement.md` §3.8.
//!
//! A node queue steers the object by writing the same raw motion slots a player's keys
//! would: `MoveToPosition` builds [turn to face the target] + [move] + [final turn],
//! `TurnToHeading` builds one turn node. Per physics tick (with contact required) the
//! head node runs until it completes and pops.

use ac_types::position::Position;

use crate::command::{command, HoldKey};
use crate::object::{PhysicsError, PhysicsObj};
use crate::state::RawMotionState;

/// `MovementParameters` bit names (§3.8; corroborated `xref:` ACE
/// `MovementParamFlags`).
pub mod param {
    pub const CAN_WALK: u32 = 0x1;
    pub const CAN_RUN: u32 = 0x2;
    pub const CAN_SIDESTEP: u32 = 0x4;
    pub const CAN_WALK_BACKWARDS: u32 = 0x8;
    pub const CAN_CHARGE: u32 = 0x10;
    pub const FAIL_WALK: u32 = 0x20;
    pub const USE_FINAL_HEADING: u32 = 0x40;
    pub const STICKY: u32 = 0x80;
    pub const MOVE_AWAY: u32 = 0x100;
    pub const MOVE_TOWARDS: u32 = 0x200;
    pub const USE_SPHERES: u32 = 0x400;
    pub const SET_HOLD_KEY: u32 = 0x800;
    pub const AUTONOMOUS: u32 = 0x1000;
    pub const MODIFY_RAW_STATE: u32 = 0x2000;
    pub const MODIFY_INTERPRETED_STATE: u32 = 0x4000;
    pub const CANCEL_MOVE_TO: u32 = 0x8000;
    pub const STOP_COMPLETELY: u32 = 0x10000;
    pub const DISABLE_JUMP_DURING_LINK: u32 = 0x20000;
}

/// `FOLLOW_TURNING_THRESHHOLD` (§3.8): steer with an auxiliary turn past this heading
/// error, in degrees.
pub const FOLLOW_TURNING_THRESHHOLD: f32 = 20.0;
/// `UPDATE_RADIUS` — a voyeur's target update is sent only past this distance
/// (`movement.md` §3.11.2 (d)).
pub const TARGET_UPDATE_RADIUS: f32 = 0.5;
/// `CheckProgressMade`'s approach-rate floor, m/s (§3.8).
pub const MIN_APPROACH_RATE: f32 = 0.25;

/// `MovementParameters` (§3.8), with the ctor defaults.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovementParameters {
    pub bitfield: u32,
    pub distance_to_object: f32,
    pub min_distance: f32,
    pub fail_distance: f32,
    pub speed: f32,
    pub walk_run_threshhold: f32,
    pub desired_heading: f32,
    pub hold_key_to_apply: HoldKey,
    pub context_id: u32,
    pub action_stamp: u32,
}

impl Default for MovementParameters {
    fn default() -> MovementParameters {
        MovementParameters {
            bitfield: 0x1EE0F,
            distance_to_object: 0.6,
            min_distance: 0.0,
            fail_distance: f32::MAX,
            speed: 1.0,
            walk_run_threshhold: 15.0,
            desired_heading: 0.0,
            hold_key_to_apply: HoldKey::Invalid,
            context_id: 0,
            action_stamp: 0,
        }
    }
}

impl MovementParameters {
    pub fn has(&self, bit: u32) -> bool {
        self.bitfield & bit != 0
    }
}

/// One queued node. Types are the wire's (§3.10): 7 = move-to-position,
/// 9 = turn-to-heading.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Node {
    MoveToPosition {
        target: Position,
        params: MovementParameters,
    },
    TurnToHeading {
        heading: f32,
        params: MovementParameters,
        /// The turn direction, latched by `BeginTurnToHeading` when the node begins —
        /// the head node at the order (item PCRE3), a later node on the tick its
        /// predecessor pops. It must **not** be re-chosen per tick: recomputing it after the
        /// heading crosses the target flips the direction and the object oscillates
        /// around it forever instead of completing.
        right: Option<bool>,
    },
}

/// Why a MoveTo ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveToEnd {
    /// `CancelMoveTo(0x36)` — a payload, a jump, a `StopCompletely` (§3.8.4).
    Cancelled,
    Arrived,
    /// Wandered past `fail_distance` — retail's error 0x3D.
    FailedDistance,
}

/// `MoveToManager` (§3.8) — the node machine.
///
/// Retail's `fail_progress_count` is **vestigial**: incremented and reset, never read
/// for a cancel decision (§4). It is counted here for parity of observation and
/// deliberately not acted on. ACE's port *does* act on its counter; copying that
/// would make this client give up where retail keeps walking.
#[derive(Debug, Clone, Default)]
pub struct MoveToManager {
    queue: Vec<Node>,
    start: Option<Position>,
    /// §3.8 `MoveToObject`: the object being followed — *"the manager
    /// re-targets on server updates (`HandleUpdateTarget`)"* — so the caller
    /// that sees the target's positions can hand each one to
    /// [`MoveToManager::retarget`]. `None` for a `MoveToPosition`. Item DG3.
    pub followed: Option<u32>,
    /// **Item CO5c** — `BeginNextNode` on an empty queue with the §3.8 Sticky
    /// bit (`0x80`): the hand-off to `StickyManager::StickTo` with the
    /// followed gid, taken by the owner (`Motions::step`).
    pub sticky_handoff: Option<u32>,
    /// Progress bookkeeping for the current move node.
    progress: Option<Progress>,
    pub fail_progress_count: u32,
    /// Set when the queue drained or a node failed.
    pub last_end: Option<MoveToEnd>,
    /// **Item MV1** — `sought_object_radius` (`+0x134`) / `sought_object_height`
    /// (`+0x138`): the TARGET's cylinder, captured once when a `MoveToObject` arrives
    /// (`movement.md` §3.8.2 (c)) and never refreshed. 0.0 for a `MoveToPosition`.
    pub sought_object_radius: f32,
    pub sought_object_height: f32,
    /// The last target update applied — its time and position — for §3.11.2 (d)'s gate
    /// (`MIN_TARGETTING_QUANTUM` 0.5 s, `UPDATE_RADIUS` 0.5 m; item MB1).
    last_update: Option<(f64, Position)>,
    /// **Item PB3** — the watcher's `TargettedVoyeurInfo.quantum` (`movement.md` §3.8.3 (f),
    /// A·R375 #299): the mover's time-to-arrival, the seconds a target update projects the
    /// target along its own velocity. `set_target` registers it 0.0 ([`Self::move_to_object`]);
    /// `HandleMoveToPosition` re-sets it ([`Self::handle_move`]).
    target_quantum: f64,
}

#[derive(Debug, Clone, Copy)]
struct Progress {
    window_start_time: f64,
    window_start_distance: f32,
    overall_start_distance: f32,
}

impl MoveToManager {
    pub fn new() -> MoveToManager {
        MoveToManager::default()
    }

    pub fn is_idle(&self) -> bool {
        self.queue.is_empty()
    }

    /// `MoveToManager::CancelMoveTo` — every inbound movement message does this first
    /// (§3.10), as does any player input taking control.
    pub fn cancel(&mut self) {
        self.queue.clear();
        self.progress = None;
        self.start = None;
        self.followed = None;
        self.sought_object_radius = 0.0;
        self.sought_object_height = 0.0;
    }

    /// `MoveToManager::CancelMoveTo(code)` (`movement.md` §3.8.4): the nodes freed,
    /// `CleanUp` (`movement_type` back to 0), `StopCompletely(0)` — so a turn or a walk a
    /// MoveTo put in the motion state does not outlive it (item MJ1). Every
    /// `CPhysicsObj::cancel_moveto` caller reaches this: an inbound movement payload,
    /// `CMotionInterp::jump`, `StopCompletely`.
    ///
    /// [DERIVED — §3.8.4 states the body, not a test for an idle manager; a manager with
    /// no MoveTo running (`is_moving_to()` false, §3.11.1) does nothing here, so a jump
    /// or a payload never stops a player's own keyed run.]
    pub fn cancel_move_to(&mut self, obj: &mut PhysicsObj) -> Result<(), PhysicsError> {
        if self.queue.is_empty() {
            return Ok(());
        }
        self.cancel();
        self.last_end = Some(MoveToEnd::Cancelled);
        self.stop_completely(obj)
    }

    /// `CPhysicsObj::MoveToObject` (§3.8, §3.10 row 6): the same nodes as
    /// [`Self::move_to_position`] on the target's position as the wire
    /// carried it, with the target REMEMBERED so every later position of it
    /// re-aims the move node ([`Self::retarget`]). Item DG3.
    ///
    /// **Item MV1** (§3.8.2 (c)): `target_radius` / `target_height` are the TARGET's
    /// `CPartArray::GetRadius` / `GetHeight` (its own Setup × scale, 0.0 with no part
    /// array), read once by the caller when the order arrives; they are stored before the
    /// nodes are built, so the move node's `get_command` already measures cylinders.
    pub fn move_to_object(
        &mut self,
        obj: &PhysicsObj,
        target_gid: u32,
        target: Position,
        target_radius: f32,
        target_height: f32,
        params: MovementParameters,
    ) {
        self.build_move_to(obj, target, target_radius, target_height, params, true);
        self.followed = Some(target_gid);
        self.last_update = None;
        // `set_target` registers the watcher with quantum 0.0 (§3.8.3 (f) 3); the build's
        // position is the first `TargetInfo`'s RAW one (`AddVoyeur`, (f) 1).
        self.target_quantum = 0.0;
    }

    /// `HandleUpdateTarget` (§3.8): the followed object moved — the move node
    /// now aims at where it is. A queue with no move node (arrived, or a turn
    /// alone) is untouched.
    ///
    /// **Item MB1** — the update arrives as §3.11.2 (d) sends it: the target's
    /// `HandleTargetting` runs at most every `MIN_TARGETTING_QUANTUM` 0.5 s and sends only
    /// when the target moved more than `UPDATE_RADIUS` 0.5 m from the last one sent; and
    /// `HandleUpdateTarget`'s re-aim arm resets the progress clocks (`movement.md` §3.8.3
    /// (a), §3.8.5 (b) 5: `previous_distance` / `original_distance` to FLT_MAX), so the
    /// next window passes and the 15 m cap stays live on a moving target.
    ///
    /// **Item PB3** — the update carries the target's `interpolated_position` (§3.8.3 (f),
    /// A·R375 #299): its position with the origin moved along its `cached_velocity` ×
    /// [`Self::target_quantum`] — no re-cell, heading unchanged; the 0.5 m gate measures the
    /// projected point against the last one sent.
    pub fn retarget(&mut self, target: Position, target_velocity: glam::Vec3, now: f64) {
        if !self
            .queue
            .iter()
            .any(|n| matches!(n, Node::MoveToPosition { .. }))
        {
            return;
        }
        let mut target = target;
        target.frame.origin += target_velocity * self.target_quantum as f32;
        if let Some((t, p)) = self.last_update {
            if now - t < crate::sticky::MIN_TARGETTING_QUANTUM {
                return;
            }
            if p.distance(&target) <= TARGET_UPDATE_RADIUS {
                return;
            }
        }
        self.last_update = Some((now, target));
        for n in self.queue.iter_mut() {
            if let Node::MoveToPosition { target: t, .. } = n {
                *t = target;
            }
        }
        self.progress = None;
    }

    /// `MoveToManager::MoveToPosition` (§3.8): [turn to face] + [move] + optional
    /// [final turn].
    pub fn move_to_position(
        &mut self,
        obj: &PhysicsObj,
        target: Position,
        params: MovementParameters,
    ) {
        self.build_move_to(obj, target, 0.0, 0.0, params, false);
    }

    /// The nodes both entries build. **Item MV1**: the move node is queued only when
    /// `get_command` asks for movement at the order's distance (§3.8: *"[move] (only if
    /// `get_command` says movement is needed)"*; §3.8.2 (d): a move-to that starts inside
    /// the threshold queues no move node).
    fn build_move_to(
        &mut self,
        obj: &PhysicsObj,
        target: Position,
        target_radius: f32,
        target_height: f32,
        params: MovementParameters,
        object: bool,
    ) {
        self.cancel();
        self.sought_object_radius = target_radius;
        self.sought_object_height = target_height;
        self.start = Some(obj.position);
        let bearing = obj.position.heading(&target);
        let moving_away = params.has(param::MOVE_AWAY) && !params.has(param::MOVE_TOWARDS);
        let heading = wrap360(bearing + desired_heading_offset(moving_away));
        self.queue.push(Node::TurnToHeading {
            heading,
            params,
            right: None,
        });
        if movement_needed(self.current_distance(obj, &target, params), params) {
            self.queue.push(Node::MoveToPosition { target, params });
        }
        if params.has(param::USE_FINAL_HEADING) {
            // §3.8.3 (A·R279): `MoveToObject_Internal` turns to the BEARING it took at the
            // build plus `desired_heading`, with ONE subtraction of 360 when ≥ 360 and no
            // other normalisation — frozen, never recomputed; `MoveToPosition` pushes
            // `desired_heading` raw (item MJ1).
            let heading = if object {
                let h = bearing + params.desired_heading;
                if h >= 360.0 {
                    h - 360.0
                } else {
                    h
                }
            } else {
                wrap360(params.desired_heading)
            };
            self.queue.push(Node::TurnToHeading {
                heading,
                params,
                right: None,
            });
        }
        self.begin_next_node(obj);
    }

    /// `MoveToManager::TurnToHeading` (§3.8): one turn node.
    pub fn turn_to_heading(&mut self, obj: &PhysicsObj, heading: f32, params: MovementParameters) {
        self.cancel();
        self.queue.push(Node::TurnToHeading {
            heading: wrap360(heading),
            params,
            right: None,
        });
        self.begin_next_node(obj);
    }

    /// **Item PCRE3** — `BeginNextNode` as the order is built (§3.8 (a) step 5; `movement.md`
    /// §3.10 ¶"The pre-world frame", A·R499: *"`BeginTurnToHeading`, called at the create
    /// through `BeginNextNode`, compares it with heading 0"*): the head turn node latches its
    /// direction against the mover's heading AT THE ORDER — at a create, the pre-world
    /// frame's — not on its first contact tick.
    fn begin_next_node(&mut self, obj: &PhysicsObj) {
        if let Some(Node::TurnToHeading { heading, right, .. }) = self.queue.first_mut() {
            *right = Some(heading_diff(obj.position.frame.heading(), *heading, true) <= 180.0);
        }
    }

    /// `MovementManager::UseTime` (§3.8), called per physics step from
    /// `UpdateObjectInternal`. Ground contact is required.
    pub fn use_time(
        &mut self,
        obj: &mut PhysicsObj,
        now: f64,
        quantum: f64,
    ) -> Result<(), PhysicsError> {
        if !obj.contact() {
            return Ok(());
        }
        let _ = quantum;
        // A completed node hands off to the next one in the same tick
        // (`BeginNextNode`, §3.8); the loop is bounded by the queue length because
        // every iteration either pops or returns.
        for _ in 0..=self.queue.len() {
            let Some(&node) = self.queue.first() else {
                return Ok(());
            };
            let done = match node {
                Node::TurnToHeading {
                    heading,
                    params,
                    right,
                } => self.handle_turn(obj, heading, params, right)?,
                Node::MoveToPosition { target, params } => {
                    self.handle_move(obj, &target, params, now)?
                }
            };
            if !done {
                return Ok(());
            }
            // **Item MT1** — a handler that CANCELLED (the fail-distance arm's
            // `CancelMoveTo(0x3D)` → `CleanUp`) has emptied the list: that is not a node
            // completing, so there is nothing to pop and no `BeginNextNode` — no second
            // `StopCompletely`, no Sticky hand-off, no `Arrived`.
            if self.queue.is_empty() {
                return Ok(());
            }
            let sticky = match node {
                Node::MoveToPosition { params, .. } | Node::TurnToHeading { params, .. } => {
                    params.has(param::STICKY)
                }
            };
            self.queue.remove(0);
            self.progress = None;
            if self.queue.is_empty() {
                // `BeginNextNode` on an empty queue: `CleanUp` → `StopCompletely`
                // → and with the Sticky bit `StickTo(gid, radius, height)`
                // (§3.8, §3.11.2(c) 2) — handed to the owner, who knows the
                // target's radius and position.
                self.stop_completely(obj)?;
                self.last_end.get_or_insert(MoveToEnd::Arrived);
                if sticky {
                    if let Some(gid) = self.followed {
                        self.sticky_handoff = Some(gid);
                    }
                }
                return Ok(());
            }
        }
        Ok(())
    }

    /// `HandleTurnToHeading` / `BeginTurnToHeading` (§3.8).
    fn handle_turn(
        &mut self,
        obj: &mut PhysicsObj,
        target: f32,
        params: MovementParameters,
        latched: Option<bool>,
    ) -> Result<bool, PhysicsError> {
        let current = obj.position.frame.heading();
        // `BeginTurnToHeading` picks the direction once, by the shorter arc (the head
        // node's was picked at the order, `begin_next_node`); every
        // later tick reuses it and only asks whether the heading has passed the
        // target (the 180°-window compare).
        let right = match latched {
            Some(r) => r,
            None => {
                let r = heading_diff(current, target, true) <= 180.0;
                if let Some(Node::TurnToHeading { right, .. }) = self.queue.first_mut() {
                    *right = Some(r);
                }
                r
            }
        };
        if heading_passed(current, target, right) {
            // Snap exactly and pop (§3.8).
            let mut raw = obj.raw.clone();
            raw.turn_command = 0;
            obj.set_raw_state(raw)?;
            obj.position.frame.set_heading(target);
            return Ok(true);
        }
        let mut raw = obj.raw.clone();
        raw.turn_command = if right {
            command::TURN_RIGHT
        } else {
            command::TURN_LEFT
        };
        raw.turn_speed = params.speed;
        if raw != obj.raw {
            obj.set_raw_state(raw)?;
        }
        Ok(false)
    }

    /// `HandleMoveToPosition` + `BeginMoveForward` (§3.8).
    fn handle_move(
        &mut self,
        obj: &mut PhysicsObj,
        target: &Position,
        params: MovementParameters,
        now: f64,
    ) -> Result<bool, PhysicsError> {
        // **Item MV1** — `GetCurrentDistance` (§3.8.2 (a)): the one distance every
        // consumer below reads.
        let distance = self.current_distance(obj, target, params);
        let moving_away = params.has(param::MOVE_AWAY) && !params.has(param::MOVE_TOWARDS);
        // **Item PB3** — §3.8.3 (f) 3: with a target object, the mover's own speed
        // `|cached_velocity|` over 0.1 m/s gives `distance / speed`, set as the target quantum
        // when it differs from the current one by more than 1.0 s.
        if self.followed.is_some() {
            let speed = obj.cached_velocity.length();
            if speed > 0.1 {
                let arrival = f64::from(distance / speed);
                if (arrival - self.target_quantum).abs() > 1.0 {
                    self.target_quantum = arrival;
                }
            }
        }

        // `CheckProgressMade`: over ≥1 s windows both the recent and the overall
        // approach rate must be ≥ 0.25 m/s; inside the first second of a window it
        // passes. The counter is kept, never acted on (§4).
        let progress = match self.progress {
            None => {
                self.progress = Some(Progress {
                    window_start_time: now,
                    window_start_distance: distance,
                    overall_start_distance: distance,
                });
                true
            }
            // §3.8.5 (f) 3: compared only after MORE than 1.0 s (item MB1).
            Some(p) if now - p.window_start_time > 1.0 => {
                let dt = (now - p.window_start_time) as f32;
                let recent = (p.window_start_distance - distance) / dt;
                let overall = (p.overall_start_distance - distance) / dt;
                let made = recent >= MIN_APPROACH_RATE && overall >= MIN_APPROACH_RATE;
                if !made {
                    self.fail_progress_count += 1;
                }
                self.progress = Some(Progress {
                    window_start_time: now,
                    window_start_distance: distance,
                    ..p
                });
                made
            }
            Some(_) => true,
        };

        // Arrival (§3.8.2 (d)): `distance ≤ distance_to_object` — ≤, not < — and only
        // on a tick whose progress check passed; a failing tick skips the test.
        if progress {
            if !moving_away && distance <= params.distance_to_object {
                self.stop_completely(obj)?;
                self.last_end = Some(MoveToEnd::Arrived);
                return Ok(true);
            }
            if moving_away && distance >= params.min_distance {
                self.stop_completely(obj)?;
                self.last_end = Some(MoveToEnd::Arrived);
                return Ok(true);
            }
            // §3.8.5 (b) 4 (item MB1): on a tick whose progress passed and whose arrival
            // failed, `Position::distance(starting_position, m_position)` — straight-line,
            // 3-D, from where the order found the mover — against `fail_distance`; greater
            // → `CancelMoveTo(0x3D)` (nodes, `CleanUp`, `StopCompletely`). SILENT: the
            // client prints nothing ("You charged too far!" is the server's line). A
            // failing tick skips it (§3.8.5 (b) 5). **Item MT1**: the node list is gone
            // when this returns, so [`Self::use_time`] must not pop.
            // **Item PB3** — §3.8.4 (A·R375 #688): the arm is `CancelMoveTo(0x3D)` ALONE —
            // the nodes freed and `CleanUp` first, the motion stopped inside, after them.
            if let Some(start) = self.start {
                if start.distance(&obj.position) > params.fail_distance {
                    self.cancel();
                    self.last_end = Some(MoveToEnd::FailedDistance);
                    self.stop_completely(obj)?;
                    return Ok(true);
                }
            }
        }

        // Steering: the heading error against the bearing to the target.
        let bearing = obj.position.heading(target);
        let desired = wrap360(bearing + desired_heading_offset(moving_away));
        let current = obj.position.frame.heading();
        let error_right = heading_diff(current, desired, true);
        let error = error_right.min(360.0 - error_right);

        let mut raw = obj.raw.clone();
        // `BeginMoveForward`'s command + hold key: run until the last
        // `walk_run_threshhold` metres, then walk (§3.8).
        // `get_command` (§3.8) picks WalkForward for both directions — moving *away*
        // is expressed by the 180° flip already folded into `desired`, not by a
        // different command.
        raw.forward_command = command::WALK_FORWARD;
        raw.forward_speed = params.speed;
        // `MovementParameters::get_command`'s hold key (§3.8.5 (b) 1, item MB1): CanCharge
        // → Run, tested FIRST — a charge runs the whole way, at the order's `speed` × the
        // run rate (§3.4's `apply_run_to_command`); else CanRun clear → none (walk);
        // CanWalk clear → Run; else walk inside the last `walk_run_threshhold` metres.
        let walk = if params.has(param::CAN_CHARGE) {
            false
        } else if !params.has(param::CAN_RUN) {
            true
        } else if !params.has(param::CAN_WALK) {
            false
        } else {
            (distance - params.distance_to_object) <= params.walk_run_threshhold
        };
        raw.current_holdkey = if walk { HoldKey::None } else { HoldKey::Run };
        raw.turn_command = if error > FOLLOW_TURNING_THRESHHOLD && error_right < 360.0 - 20.0 {
            if error_right < 180.0 {
                command::TURN_RIGHT
            } else {
                command::TURN_LEFT
            }
        } else {
            0
        };
        raw.turn_speed = params.speed;
        if raw != obj.raw {
            obj.set_raw_state(raw)?;
        }
        Ok(false)
    }

    /// `MoveToManager::GetCurrentDistance` (§3.8.2 (a)): bit `0x400` (UseSpheres) of the
    /// RECEIVED bitfield → `cylinder_distance` between the mover's cylinder — re-read on
    /// every call ([`PhysicsObj::get_radius`] / [`PhysicsObj::get_height`]) — and the
    /// target's captured one; clear → `Position::distance`. `target` is the target's
    /// position as last reported to the mover, never an extrapolated one.
    pub fn current_distance(
        &self,
        obj: &PhysicsObj,
        target: &Position,
        params: MovementParameters,
    ) -> f32 {
        if params.has(param::USE_SPHERES) {
            obj.position.cylinder_distance(
                obj.get_radius(),
                obj.get_height(),
                target,
                self.sought_object_radius,
                self.sought_object_height,
            ) as f32
        } else {
            obj.position.distance(target)
        }
    }

    /// `CMotionInterp::StopCompletely` (§3.4): both states back to defaults.
    fn stop_completely(&self, obj: &mut PhysicsObj) -> Result<(), PhysicsError> {
        let style = obj.raw.current_style;
        obj.set_raw_state(RawMotionState {
            current_style: style,
            ..Default::default()
        })
    }
}

/// The 180° flip `get_desired_heading` applies when walking forward *away* (§3.8).
/// `get_command` (§3.8) asks for movement at `distance`: MoveTowards → while `distance >
/// distance_to_object` (or NaN); MoveAway → while `distance < min_distance`; both → either; neither
/// → no command.
fn movement_needed(distance: f32, params: MovementParameters) -> bool {
    let towards = params.has(param::MOVE_TOWARDS)
        && (distance > params.distance_to_object || distance.is_nan());
    let away = params.has(param::MOVE_AWAY) && distance < params.min_distance;
    towards || away
}

fn desired_heading_offset(moving_away: bool) -> f32 {
    if moving_away {
        180.0
    } else {
        0.0
    }
}

pub fn wrap360(deg: f32) -> f32 {
    let d = deg % 360.0;
    if d < 0.0 {
        d + 360.0
    } else {
        d
    }
}

/// `heading_diff(from, to, right)` (§3.8): how far to turn in that direction, degrees.
pub fn heading_diff(from: f32, to: f32, right: bool) -> f32 {
    if right {
        wrap360(to - from)
    } else {
        wrap360(from - to)
    }
}

/// `heading_greater` (§3.8): has the heading reached or passed the target, inside the
/// 180° window?
///
/// DERIVED — the spec names the compare's shape ("180°-window wraparound") but not its
/// arithmetic. Measuring **from the target to the current heading** in the turn
/// direction is the reading that behaves: it is ≥ 180° for the whole approach, and
/// drops below 180° exactly when the heading arrives or overshoots (so a turn that is
/// already on target completes instead of spinning a full circle).
pub fn heading_passed(current: f32, target: f32, right: bool) -> bool {
    heading_diff(target, current, right) < 180.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::frame::{quat_for_heading, Frame};
    use ac_types::LandcellId;
    use glam::Vec3;

    fn obj_at(x: f32, y: f32, heading: f32) -> PhysicsObj {
        let p = Position::new(
            LandcellId(0x0102_0001),
            Frame::new(Vec3::new(x, y, 0.0), quat_for_heading(heading)).unwrap(),
        );
        let mut o = PhysicsObj::standing(p, 0.0);
        o.run_rate = 2.0;
        o
    }

    fn target_at(x: f32, y: f32) -> Position {
        Position::new(
            LandcellId(0x0102_0001),
            Frame::new(Vec3::new(x, y, 0.0), quat_for_heading(0.0)).unwrap(),
        )
    }

    /// Drive the sim by hand at the fixed step.
    fn run(obj: &mut PhysicsObj, mgr: &mut MoveToManager, seconds: f64) {
        let mut q = Vec::new();
        let mut t = obj.stepper.update_time;
        while t < seconds {
            t += 0.1;
            let plan = obj.stepper.plan(t, &mut q);
            if plan != crate::time::StepOutcome::Stepped {
                continue;
            }
            for &dt in q.iter() {
                obj.step(dt as f32).unwrap();
                mgr.use_time(obj, t, dt).unwrap();
            }
        }
    }

    #[test]
    fn default_parameters_match_the_ctor() {
        let p = MovementParameters::default();
        assert_eq!(p.bitfield, 0x1EE0F);
        assert_eq!(p.distance_to_object, 0.6);
        assert_eq!(p.walk_run_threshhold, 15.0);
        assert_eq!(p.fail_distance, f32::MAX);
        assert!(p.has(param::CAN_WALK) && p.has(param::CAN_RUN));
    }

    #[test]
    fn turn_to_heading_stops_on_the_target_and_snaps() {
        let mut o = obj_at(96.0, 96.0, 0.0);
        let mut m = MoveToManager::new();
        m.turn_to_heading(&o, 90.0, MovementParameters::default());
        run(&mut o, &mut m, 5.0);
        assert!(m.is_idle(), "the node should have completed");
        let h = o.position.frame.heading();
        assert!((h - 90.0).abs() < 1e-2, "heading {h}");
        assert_eq!(o.raw.turn_command, 0, "the turn must stop when it arrives");
    }

    #[test]
    fn turn_to_heading_picks_the_shorter_arc() {
        // From 10° to 350° is 20° left, not 340° right.
        let mut o = obj_at(96.0, 96.0, 10.0);
        let mut m = MoveToManager::new();
        m.turn_to_heading(&o, 350.0, MovementParameters::default());
        let mut q = Vec::new();
        o.stepper.plan(0.1, &mut q);
        m.use_time(&mut o, 0.1, 0.1).unwrap();
        assert_eq!(o.interpreted.turn_command, command::TURN_RIGHT);
        assert!(
            o.interpreted.turn_speed < 0.0,
            "a left turn is a negative right"
        );
    }

    #[test]
    fn move_to_position_walks_the_last_fifteen_metres() {
        let mut o = obj_at(96.0, 96.0, 0.0);
        let mut m = MoveToManager::new();
        m.move_to_position(&o, target_at(96.0, 106.0), MovementParameters::default());
        run(&mut o, &mut m, 1.0);
        // Inside walk_run_threshhold: CanWalk wins, so no Run hold key.
        assert_eq!(o.raw.current_holdkey, HoldKey::None);
    }

    #[test]
    fn move_to_position_arrives_and_stops() {
        let mut o = obj_at(96.0, 96.0, 0.0);
        let mut m = MoveToManager::new();
        m.move_to_position(&o, target_at(96.0, 110.0), MovementParameters::default());
        run(&mut o, &mut m, 30.0);
        assert!(m.is_idle());
        assert_eq!(m.last_end, Some(MoveToEnd::Arrived));
        let d = o.position.distance(&target_at(96.0, 110.0));
        assert!(d < 0.6, "stopped {d} m away");
        assert_eq!(o.raw.forward_command, command::READY);
    }

    #[test]
    fn a_far_target_runs_first() {
        let mut o = obj_at(96.0, 96.0, 0.0);
        let mut m = MoveToManager::new();
        m.move_to_position(&o, target_at(96.0, 180.0), MovementParameters::default());
        run(&mut o, &mut m, 2.0);
        assert_eq!(o.raw.current_holdkey, HoldKey::Run);
        assert_eq!(o.interpreted.forward_command, command::RUN_FORWARD);
    }

    #[test]
    fn heading_helpers_wrap_at_the_seam() {
        assert!((heading_diff(350.0, 10.0, true) - 20.0).abs() < 1e-4);
        assert!((heading_diff(350.0, 10.0, false) - 340.0).abs() < 1e-4);
        assert!(!heading_passed(350.0, 10.0, true), "still 20 deg to go");
        assert!(heading_passed(20.0, 10.0, true), "overshot to the right");
        assert!(heading_passed(10.0, 10.0, true), "already on target");
    }
}

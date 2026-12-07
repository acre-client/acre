//! The outbound movement layer (C4.3): `ac-physics` drives, the wire reports.
//!
//! [`MoveDriver`] owns one [`Sim`] and turns its track into the three client→server
//! movement GameActions of `specs/physics/movement.md` §3.9:
//!
//! * **MoveToState `0xF61C`** — edge-triggered on every input-driven raw-state change.
//! * **AutonomousPosition `0xF753`** — `ShouldSendPositionEvent`: once the 1 s interval
//!   has elapsed *and* the position changed, or immediately on an objcell or
//!   contact-plane change. Only with ground contact and a valid position.
//! * **Jump `0xF61B`** — on the charge release, carrying the takeoff velocity in the
//!   object's **local** axes (`collision.md` §3.11 resolves §3.9's contradiction: the
//!   pack is built *after* `LeaveGround`, so `velocity.z` is the takeoff `v_z`).
//!
//! Every one of them carries the same four `u16` timestamps, bound to
//! `CPhysicsObj::update_times[]` by the `PhysicsTimeStamp` enum — **[8] instance,
//! [5] server_controlled_move, [4] teleport, [6] force_position** — seeded from the
//! player's own `ObjectCreate` (`messages-inbound.md` §3.7.4's nine-timestamp block,
//! same order) and kept fresh by what the server sends back (§3.10's two 16-bit
//! wraparound gates, half-range `0x7FFF` — `CPhysicsObj::is_newer`, A·R498).
//!
//! Nothing here talks to a socket: a caller feeds it frame times and gets
//! [`ac_proto::outbound::GameAction`]s to send, exactly as [`crate::Session`] returns
//! datagrams rather than sending them. That is what lets the same driver run live and
//! be unit-tested.

use ac_inventory::enums::is_newer;
use ac_physics::collide::{Landscape, Plane};
use ac_physics::command::{command, resolve_index, HoldKey};
use ac_physics::moveto::MovementParameters;
use ac_physics::sim::{Command, Sim};
use ac_physics::state::{ActionEntry, InterpretedMotionState, RawMotionState};
use ac_physics::PhysicsError;
use ac_proto::movement::{
    is_newer_15bit, InterpretedMotionStateWire, MotionItem, MovementBody, MovementEvent,
    MovementParametersWire, PositionOrigin,
};
use ac_proto::objects::{self, PositionPack};
use ac_proto::outbound as out;
use ac_types::frame::{Frame, Quat};
use ac_types::position::Position;
use ac_types::LandcellId;
use glam::Vec3;
use std::sync::Arc;

/// `time_between_position_events` — the `CommandInterpreter` ctor's 1.0 s (§3.9).
pub const TIME_BETWEEN_POSITION_EVENTS: f64 = 1.0;

/// The entry-completion GameAction opcode — `messages-outbound.md` §3.6's
/// `0x00A1 LoginComplete`. See [`MoveDriver::login_complete`].
pub const LOGIN_COMPLETE: u32 = 0x00A1;

/// The entry-completion action as a payload, for a caller that has no driver yet.
///
/// **Sending this raw does NOT complete the arrival as far as this client is
/// concerned.** It puts the right bytes on the wire — the shard is satisfied and
/// says nothing — but it leaves `initialLoginComplete` false, and
/// [`crate::Session::save_player_module`] refuses every `0x01A1` until that flag
/// is true (`messages-outbound.md` §3.7.4.6 item 4). It also skips §3.7.4.3's
/// ordering gate, firing the instant the player object lands rather than when the
/// contained-object stream has.
///
/// Prefer [`crate::Session::login_complete_tick`], which does both. This helper
/// stays because `main.rs`'s gate harnesses use it in sixteen places and none of
/// them saves a module — but that is one call away from the A2 seam regression,
/// where `acre`'s unattended entry used it here and window placements
/// stopped persisting with nothing on either end saying why.
pub fn login_complete_action() -> out::ActionPayload {
    out::ActionPayload::Other {
        opcode: LOGIN_COMPLETE,
        payload: Vec::new(),
    }
}

/// The `PhysicsTimeStamp` indices §3.9 binds the four movement timestamps to.
mod ts_index {
    pub const POSITION: usize = 0;
    pub const MOVEMENT: usize = 1;
    pub const TELEPORT: usize = 4;
    pub const SERVER_CONTROL: usize = 5;
    pub const FORCE_POSITION: usize = 6;
    pub const INSTANCE: usize = 8;
}

/// Why a position event fired — reported so a run log can show §3.9's two branches
/// apart rather than asserting the cadence blindly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionReason {
    /// (a) the 1 s interval elapsed and the position changed.
    Interval,
    /// (b) the objcell changed inside the interval — sent immediately.
    CellChange,
    /// (b) the contact plane changed inside the interval — sent immediately.
    ContactChange,
}

/// One thing the driver decided to put on the wire. It carries no `eventCounter_`:
/// §3.2's counter is shared by **every** GameAction the client sends, so it belongs
/// to the thing that owns the wire ([`crate::Session::send_action`]), not to one
/// producer of actions.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    pub payload: out::ActionPayload,
    /// A short label for the run log (`"MoveToState"`, `"AutonomousPosition(cell)"`).
    pub what: String,
}

/// What the server sent back about us, classified (§3.10/§3.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerReaction {
    /// A movement the client itself authored, echoed back with `autonomous` set:
    /// timestamp-consumed and **not** applied (§3.10). This is acceptance.
    OwnEcho,
    /// A **non-autonomous** movement addressed to the player, applied — `SetObjectMovement`'s
    /// answer 1: on `0xF74C` / `0xF619` `LoseControlToServer`, the server overriding our
    /// motion; the in-place re-create discards it (item PCRE2, §3.10).
    ServerControl,
    /// A non-autonomous **walk** (§3.10 type 6/7) that [`MoveDriver::suppress_server_walks`]
    /// withheld from the body: `LoseControlToServer` was still taken and the
    /// position report is still owed, but the body did not move. Only a control
    /// leg ever sees this.
    ServerWalkSuppressed,
    /// `HandleReceivedPosition`'s ORDINARY arm (`movement.md` §3.11.2 (j) LOCAL 3): a newer
    /// `POSITION_TS`, the teleport stamp not newer. `ConstrainTo` and then
    /// `UsePositionFromServer` = `autonomy_level != 2` → 0 for a normal player → no
    /// `InterpolateTo`: the leash is re-anchored and the body is NOT moved (item SY1).
    PositionOrdinary,
    /// The TELEPORT arm: a newer `TELEPORT_TS` → `TeleportPlayer` (adopt, velocity := 0,
    /// `PlayerPositionUpdated(1, FLT_MAX)` — the camera snaps), then `ConstrainTo`.
    PositionTeleport,
    /// The FORCE-POSITION arm: a newer `FORCE_POSITION_TS` → `BlipPlayer` (adopt,
    /// `PlayerPositionUpdated(0, distance)` — the camera snaps only past
    /// `GetAutonomyBlipDistance`, [`MoveDriver::blip_snaps`]); it returns before any leash.
    PositionBlip,
    /// A message whose timestamps are older than what we already hold — dropped by
    /// the §3.10 gates before it means anything.
    Stale,
}

/// The movement driver: one simulated body, one outbound event counter, one set of
/// timestamps.
pub struct MoveDriver {
    pub sim: Sim,
    /// **Item TP7 — the player has NO cell** (`physics/collision.md` §3.10 (3), A·R437): a far
    /// `TeleportPlayer` stored the requested position unplaced (`SetPositionInternal`'s
    /// no-cell arm: `store_position`, `GotoLostCell`, `ACTIVE` cleared). He is not updated
    /// until [`MoveDriver::reenter_visibility`] places him in his loaded cell.
    pub no_cell: bool,
    /// `update_times[]`, in `PhysicsTimeStamp` order (nine slots; four are sent).
    times: [u16; 9],
    /// `last_sent_position_time` (`+0x60`) for `ShouldSendPositionEvent`: written by a sent
    /// `SendPositionEvent` AND by every `SendMovementEvent` (`movement.md` §3.9.3 (b) 5).
    last_position_send: f64,
    /// `last_sent_position` (`+0x6C` cell / `+0x70` frame): the position the last
    /// AutonomousPosition reported — every comparand of §3.9.3 (b) is the last **SENT**
    /// value. `None` is this driver's teleport sentinel (§3.9.3 CLIENT 2: "differs").
    last_sent_position: Option<Position>,
    /// `last_sent_contact_plane` (`+0xB0`): the contact plane the last AutonomousPosition
    /// was sent on, compared by `Plane::operator==` ([`Plane::is_equal`], §3.9.3 (b) 6) inside
    /// the interval only (§3.9.3 (b) 2).
    last_sent_contact_plane: Option<Plane>,
    /// `CommandInterpreter` +0x34 `controlled_by_server` — §3.9's control-transfer half. The
    /// ctor writes 1 (item PCRE2, §3.9 PRECISION A·R498); `LoseControlToServer` writes 1,
    /// `TakeControlFromServer` 0 — no other writer.
    ///
    /// **It does NOT gate the position report.** §3.9 gates AutonomousPosition on
    /// `autonomy_level == 2` — a *different* field, 2 by default and moved only by
    /// `AutonomyLevel 0xF752`. Reading this flag as that one is board defect 28(a):
    /// see [`MoveDriver::position_event`].
    controlled_by_server: bool,
    /// `BlipPlayer`'s `distance` for `PlayerPositionUpdated(0, distance)`: the body's
    /// straight-line distance to the last force-position arm's received position (item SY1).
    last_blip_distance: f32,
    /// A type-0 payload's `sticky_gid` (§3.11.2 (c) 1), for the owner to `StickTo` —
    /// it knows the target's position and radius (item MJ1).
    pub pending_stick: Option<u32>,
    /// The object the last server-driven `MoveToObject` (§3.10 type 6) named.
    /// Recorded rather than acted on: see [`MoveDriver::apply_server_payload`].
    moveto_target: Option<u32>,
    /// How many non-autonomous payloads have been **applied**. Counted because
    /// the difference between applying one and dropping it is invisible from
    /// outside once a short approach has completed — and dropping them was
    /// board defect 28(a).
    server_moves_applied: u32,
    /// The last error an apply produced, if any. A payload the sim refuses is a
    /// result, not a silence: swallowing it is how "the client did not walk"
    /// becomes unattributable.
    last_apply_error: Option<String>,
    /// Set while the jump key is held (`charge_jump` → `DoJump`).
    charging: bool,
    /// The last §3.10 type-8 `TurnToObject` applied, as `(target_gid, heading)` —
    /// board defect 70. Kept for the same reason [`MoveDriver::server_moves_applied`]
    /// is: a turn that was routed and a turn that was dropped look identical from
    /// outside once the character is facing somewhere, so a live gate cannot ask
    /// "did it turn?" without first being able to ask "was it asked to?".
    last_turn_to_object: Option<(u32, f32)>,
    turns_to_object_applied: u32,
    /// `--probe-door-control`: while set, a server-driven **walk** (§3.10 types 6
    /// and 7) addressed to the player is consumed and recorded but NOT run on the
    /// body. A control leg wants every metre in its log to be the body's own; a
    /// server `MoveTo` that closes the last few metres to a door makes "the
    /// body stood at the door" true for a reason the leg did not produce
    /// (`--probe-door` run 2, 2026-09-10). The timestamps and the
    /// `LoseControlToServer` bookkeeping are still done — only the walk is withheld — and turns (types 8/9) and
    /// interpreted states (type 0) still apply, because none of them moves the
    /// body across ground. Never set outside a control leg: retail runs the walk.
    suppress_server_walks: bool,
    /// How many server walks the suppression withheld, and the last one's
    /// target gid (type 6) — printed so a run says the walk WAS sent.
    server_walks_suppressed: u32,
    last_suppressed_walk: Option<Option<u32>>,
    /// `CMotionInterp::server_action_stamp` (§3.10 row 0): the 15-bit stamp of
    /// the newest action accepted off a type-0 payload; an entry is issued only
    /// when its stamp is newer (window `0x4000`). `None` before the first —
    /// the ctor's value is not in the spec, and a fresh driver must accept the
    /// session's first action whatever its stamp (item C2, stated).
    server_action_stamp: Option<u16>,
    /// The client's own action stamp for `do_motion` (see it for the DERIVED rule).
    local_action_stamp: u16,
    /// The actions the LAST type-0 payload issued, as `(full command, speed)`
    /// — what the run log names (item C2: `LogOut 0x1000011E` at log-off).
    last_actions_issued: Vec<(u32, f32)>,
    /// How many wire actions were consumed as the player's own echo (the
    /// autonomous bit set): stamp taken, nothing issued.
    actions_echoed: u32,
}

/// `movement.md` §3.10 row 0's action walk, the ONE gate for every creature
/// (item C4): each `commands[]` entry whose 15-bit stamp is newer than
/// `stamp` (window 0x4000, `is_newer_15bit`; the first entry when no stamp is
/// held yet) is accepted and its stamp latched. On an object with no weenie or
/// whose weenie `IsThePlayer` (`the_player`, §3.4's owner test, item DP1) an
/// autonomous entry is the client's own echo — its stamp is consumed and nothing
/// is issued (§3.4 / §3.10's player rule; §3.17(d)); any other object has no such
/// gate and every accepted entry is issued. Answers the entries to issue, in
/// order, and how many echoes were consumed.
pub fn accept_actions(
    stamp: &mut Option<u16>,
    items: &[MotionItem],
    the_player: bool,
) -> (Vec<MotionItem>, u32) {
    let mut out = Vec::new();
    let mut echoed = 0;
    for item in items {
        if let Some(s) = *stamp {
            if !is_newer_15bit(item.stamp, s) {
                continue;
            }
        }
        *stamp = Some(item.stamp);
        if the_player && item.autonomous {
            echoed += 1;
            continue;
        }
        out.push(*item);
    }
    (out, echoed)
}

impl MoveDriver {
    /// Start driving `sim`, seeded with the player's own create timestamps.
    pub fn new(sim: Sim, create_timestamps: [u16; 9]) -> MoveDriver {
        let t = sim.timer.cur_time();
        MoveDriver {
            sim,
            no_cell: false,
            times: create_timestamps,
            // Retail's `last_send_time` starts at 0, so the first frame in world is
            // already past the interval and reports where the server put us.
            last_position_send: t - TIME_BETWEEN_POSITION_EVENTS,
            last_sent_position: None,
            last_sent_contact_plane: None,
            // Item PCRE2 — `movement.md` §3.9 PRECISION (A·R498): the `CommandInterpreter` ctor
            // writes `autonomy_level` +0x30 := 2 and `controlled_by_server` +0x34 := 1, so the
            // player enters the world server-controlled until a key's `TakeControlFromServer`.
            controlled_by_server: true,
            pending_stick: None,
            last_blip_distance: 0.0,
            moveto_target: None,
            last_turn_to_object: None,
            turns_to_object_applied: 0,
            server_moves_applied: 0,
            last_apply_error: None,
            charging: false,
            suppress_server_walks: false,
            server_walks_suppressed: 0,
            last_suppressed_walk: None,
            server_action_stamp: None,
            // `action_stamp`: the ctor stores 1 (§3.9.2 (f) 2).
            local_action_stamp: 1,
            last_actions_issued: Vec::new(),
            actions_echoed: 0,
        }
    }

    /// The actions the last type-0 payload issued into the body's motion
    /// path, `(full command, speed)`, and how many the echo filter consumed.
    pub fn last_actions_issued(&self) -> (&[(u32, f32)], u32) {
        (&self.last_actions_issued, self.actions_echoed)
    }

    /// Withhold server-driven walks from the body (see the field). A control
    /// leg's switch, on for the leg and never otherwise.
    pub fn set_suppress_server_walks(&mut self, on: bool) {
        self.suppress_server_walks = on;
    }

    pub fn suppress_server_walks(&self) -> bool {
        self.suppress_server_walks
    }

    /// `(how many server walks were withheld, the last one's type-6 target)`.
    pub fn server_walks_suppressed(&self) -> (u32, Option<Option<u32>>) {
        (self.server_walks_suppressed, self.last_suppressed_walk)
    }

    /// The verdict of the body's most recent transition, and how many it has
    /// run — for a leg that prints per tick and has to know a tick happened.
    pub fn last_step(&self) -> (ac_physics::object::StepVerdict, u64) {
        (self.sim.obj.last_step, self.sim.obj.steps_run)
    }

    /// How many validated steps a DYNAMIC object rejected (`collision.md` §3.13
    /// row 3), and which object did so last. The door's counterpart to
    /// [`MoveDriver::env_collisions`], kept separate because a door does not set
    /// `collided_with_environment`.
    pub fn obj_collisions(&self) -> (u32, Option<u32>) {
        (self.sim.obj.obj_collisions, self.sim.obj.last_obj_collision)
    }

    /// Give the sim a collision surface after construction (the landscape is built
    /// from the block the server placed us in, which is only known post-entry).
    pub fn set_landscape(&mut self, land: Arc<dyn Landscape + Send + Sync>) {
        self.sim.land = Some(land);
    }

    /// **Item DG2** — run the body on the collision surface AS IT STANDS.
    /// `world/portals.md` §4.1 step 7: on every cell change the new cell's
    /// `grab_visible_cells` makes its visible set resident, and retail has one
    /// world for the draw and the body. This client's residency
    /// (`residency::Landscapes::ensure_cell`) grabs that set from more than one
    /// caller (the scene rebuild on a crossing, the input tick, a server
    /// position), each producing a new snapshot handle; the sim holds ONE
    /// snapshot, so it is refreshed here, before a step, whenever the surface
    /// has moved on — by identity, never by who loaded it. `true` when it did.
    ///
    /// Until DG2 the input tick refreshed only when ITS OWN `ensure_cell`
    /// added something; a set the crossing's scene rebuild had already grabbed
    /// answered false there, and the body ran for the rest of the visit on the
    /// surface its ARRIVAL built — in the Holtburg dungeon, 0114's visible set,
    /// which does not hold 0104, the room past the doorway the character could not
    /// cross (§3.12(d): a neighbour tracked by id with no cell is a boundary).
    pub fn adopt_landscape(&mut self, land: Arc<dyn Landscape + Send + Sync>) -> bool {
        if self
            .sim
            .land
            .as_ref()
            .is_some_and(|l| Arc::ptr_eq(l, &land))
        {
            return false;
        }
        self.sim.land = Some(land);
        true
    }

    pub fn position(&self) -> Position {
        self.sim.obj.position
    }

    /// Item EXT9 (move-to mode): `MoveToPosition` started by the client for a host — the
    /// machine of `physics/movement.md` §3.8 walking the body; the frame's
    /// `AutonomousPosition` reports it.
    pub fn host_move_to(&mut self, target: Position, stop_distance: f32) {
        // Run the whole way (the owner: the default 15 m walk-in looked slow); a player
        // holding run walks only when they choose to.
        let params = ac_physics::moveto::MovementParameters {
            distance_to_object: stop_distance.max(0.1),
            walk_run_threshhold: 0.0,
            ..Default::default()
        };
        self.sim.obj.last_move_was_autonomous = true;
        self.apply(&Command::MoveTo {
            target,
            params: Box::new(params),
        });
    }

    /// Item EXT9: the host's move-to cancelled (`CancelMoveTo`, both motion states back to
    /// Ready through the machine's own cancel).
    pub fn host_stop_move_to(&mut self) {
        let _ = self.sim.moveto.cancel_move_to(&mut self.sim.obj);
    }

    /// Item EXT9: a move-to is under way.
    pub fn moving_to(&self) -> bool {
        !self.sim.moveto.is_idle()
    }

    pub fn heading(&self) -> f32 {
        self.sim.obj.position.frame.heading()
    }

    /// `CommandInterpreter::TakeControlFromServer`'s base (`physics/movement.md` §3.8.4,
    /// `ui/panels.md` §6.11.6.10 (b) item 2): only while server-controlled (autonomy is at
    /// its default 2 here) and not dead — `controlled_by_server = 0`, then
    /// `StopCompletely(1)`: `cancel_moveto` → `CancelMoveTo(0x36)` (the server's approach
    /// dropped locally: nodes, `CleanUp`) and both motion states back to `Ready`, the style
    /// kept. The key's own command is the caller's next raw-state apply. Answers whether it
    /// took control.
    pub fn take_control_from_server(&mut self, dead: bool) -> Result<bool, PhysicsError> {
        if !self.controlled_by_server || dead {
            return Ok(false);
        }
        self.controlled_by_server = false;
        // Item PB3 — §3.9 (A·R375 #716): `TakeControlFromServer` writes `player->+0xCC = 1`.
        self.sim.obj.last_move_was_autonomous = true;
        self.sim.moveto.cancel_move_to(&mut self.sim.obj)?;
        let style = self.sim.obj.raw_state().current_style;
        self.sim.obj.set_raw_state(RawMotionState {
            current_style: style,
            ..RawMotionState::default()
        })?;
        Ok(true)
    }

    /// `SmartBox::HandleReceivedPosition`'s leash for the LOCAL player (`movement.md`
    /// §3.11.2 (j) "The leash on the LOCAL player" 3, A·R284, item LH1): every accepted
    /// `0xF748` of the player — the teleport arm and the ordinary arm, whatever the MoveTo
    /// state or the autonomy — `ConstrainTo(received, start, max)` with the accumulator at
    /// the body's distance from the received position; 5 / 20 m indoors, 10 / 50 m
    /// outdoors. The force-position arm (`BlipPlayer`) returns before it: the old anchor
    /// stays — the caller calls this for [`ServerReaction::PositionTeleport`] and
    /// [`ServerReaction::PositionOrdinary`] only (item SY1). Answers the starting distance.
    pub fn leash_received(&mut self, received: &PositionPack) -> Option<f32> {
        let p = to_typed(received.objcell_id, received.origin, received.quat)?;
        let cell = p.objcell.raw();
        let d = p.distance(&self.sim.obj.position);
        self.sim.obj.constraint.constrain_to_at(
            ac_physics::object::start_constraint_distance(true, cell),
            ac_physics::object::max_constraint_distance(true, cell),
            d,
        );
        Some(d)
    }

    pub fn controlled_by_server(&self) -> bool {
        self.controlled_by_server
    }

    /// The raw state's current forward command (`movement.md` §3.3). A caller that
    /// is standing in for a held key reads it to notice when an applied server
    /// payload has cleared the key out from under it (§3.10 re-applies the
    /// interpreted state, which is what a `MoveToState` sets).
    pub fn raw_forward(&self) -> u32 {
        self.sim.obj.raw.forward_command
    }

    /// The **interpreted** forward command — what the body is actually doing (§3.4).
    /// It is not the raw one: `apply_interpreted_movement` forces `Falling` when the
    /// contact gate refuses locomotion, and it is only re-derived on a raw-state
    /// change, so a raw state set during a moment without contact stays refused
    /// until something sets it again.
    pub fn interpreted_forward(&self) -> u32 {
        self.sim.obj.interpreted.forward_command
    }

    /// `(contact, on_walkable)` — the two halves of §3.4's contact gate.
    /// `COLLISIONINFO::collided_with_environment`, counted over the run — what a
    /// live leg reads to say the body was STOPPED rather than merely slow.
    pub fn env_collisions(&self) -> u32 {
        self.sim.obj.env_collisions
    }

    pub fn ground(&self) -> (bool, bool) {
        (self.sim.obj.contact(), self.sim.obj.on_walkable())
    }

    /// The interpreted state's `forward_command` + `forward_speed`
    /// (`movement.md` §3.3/§3.4), the run rate the motion asks for (§3.5's
    /// `InqRunRate` answer, else `my_run_rate`) and its velocity —
    /// `--debug-line`'s motion fields, in the spec's own names.
    pub fn motion(&self) -> (u32, f32, f32, glam::Vec3) {
        let o = &self.sim.obj;
        (
            o.interpreted.forward_command,
            o.interpreted.forward_speed,
            o.inq_run_rate(),
            o.velocity,
        )
    }

    /// Everything that decides whether the body translates this frame, in one line —
    /// for a gate that has to say WHY a held key produced no movement rather than
    /// just that it did not.
    pub fn debug_motion(&self) -> String {
        let o = &self.sim.obj;
        format!(
            "active={} contact={} walkable={} interp={:#010x}@{:.2} \
             run_rate={:.2} vel={:?} pos={:?}",
            o.is_active(),
            o.contact(),
            o.on_walkable(),
            o.interpreted.forward_command,
            o.interpreted.forward_speed,
            o.inq_run_rate(),
            o.velocity,
            o.position.frame.origin,
        )
    }

    /// The object a server-driven approach is currently walking us to, if any
    /// (§3.10 type 6). `None` once the node queue drains.
    pub fn walking_to(&self) -> Option<u32> {
        self.moveto_target.filter(|_| !self.sim.moveto.is_idle())
    }

    /// The object the last server-driven `MoveToObject` named, whether or not
    /// the approach has finished.
    pub fn last_moveto_target(&self) -> Option<u32> {
        self.moveto_target
    }

    /// The last §3.10 type-8 `TurnToObject` applied, `(target_gid, heading)`, and how
    /// many have been (board defect 70).
    pub fn last_turn_to_object(&self) -> Option<(u32, f32)> {
        self.last_turn_to_object
    }

    pub fn turns_to_object_applied(&self) -> u32 {
        self.turns_to_object_applied
    }

    /// How many non-autonomous movement payloads have been applied (§3.10).
    pub fn server_moves_applied(&self) -> u32 {
        self.server_moves_applied
    }

    /// The last error applying a server payload produced, and clears it.
    pub fn take_apply_error(&mut self) -> Option<String> {
        self.last_apply_error.take()
    }

    /// The four timestamps every movement action carries (§3.9).
    fn timestamps(&self) -> out::Timestamps {
        out::Timestamps {
            instance: self.times[ts_index::INSTANCE],
            server_control: self.times[ts_index::SERVER_CONTROL],
            teleport: self.times[ts_index::TELEPORT],
            force_position: self.times[ts_index::FORCE_POSITION],
        }
    }

    /// The current pose as the fixed 32-byte movement `Position` (§3.3).
    fn wire_position(&self) -> out::Position {
        let p = self.sim.obj.position;
        let q = p.frame.quat();
        out::Position {
            objcell: LandcellId(p.objcell.raw()),
            origin: p.frame.origin.to_array(),
            quat: q.to_array(),
        }
    }

    /// `contact = (transient & 3) == 3` (§3.9) — contact **and** on-walkable.
    fn contact_flag(&self) -> bool {
        self.sim.obj.contact() && self.sim.obj.on_walkable()
    }

    // ---- outbound ------------------------------------------------------------------

    /// `CmdInterp` slot `+0x98` with one argument `1` (`ui/chat.md` §1.10 — `Pose`'s
    /// animation): `DoMotion(command, 1.0)` on the player, and the `MoveToState` the
    /// changed raw state edge-triggers (§3.9), its action list carrying the emote.
    ///
    /// The action's stamp is the interpreter's `action_stamp` (`movement.md` §3.9.2 (f)
    /// 2 / 5): the ctor stores 1, and only the SUCCESS of an ACTION adds one — a refused
    /// motion, a stance or a held state leaves it. A refusal answers `MotionRefused`
    /// with `MovePlayer`'s code and sends nothing here (the caller's `SendMovementEvent`
    /// goes out whatever the answer, (d) 7).
    pub fn do_motion(&mut self, command: u32) -> Result<Vec<Outgoing>, PhysicsError> {
        let stamp = self.local_action_stamp;
        self.sim.command(&Command::DoMotion {
            command,
            speed: 1.0,
            stamp,
        })?;
        if command & ac_physics::command::class::ACTION != 0 {
            self.local_action_stamp = (self.local_action_stamp % 0x7FFF) + 1;
        }
        let raw = self.sim.obj.raw.clone();
        Ok(vec![self.move_to_state(&raw, "MoveToState")])
    }

    /// Apply a raw motion state (a key press/release) and emit the MoveToState it
    /// edge-triggers (§3.9). Suppressed while the server holds control.
    /// The body's raw state now — the base a key edge edits (§3.9's per-slot `DoMotion`).
    pub fn raw_state(&self) -> RawMotionState {
        self.sim.obj.raw_state().clone()
    }

    pub fn set_raw_state(&mut self, raw: RawMotionState) -> Result<Vec<Outgoing>, PhysicsError> {
        self.apply_key_edge(&raw)?;
        Ok(vec![self.move_to_state(&raw, "MoveToState")])
    }

    /// [`Self::set_raw_state`]'s apply with NO `SendMovementEvent` — the mouse-turn edge the
    /// 0.5 s throttle holds (item OP2). No `0xF61C` is built, so the interval clock is not
    /// restarted (§3.9.3 (b) 5 is the sender's write).
    ///
    /// Item JUMP1 — control is NOT taken back here: a key press's take-back is the caller's
    /// [`Self::take_control_from_server`] (`HandleKeyboardCommand`, `MovePlayer` step 4;
    /// `physics/movement.md` §3.8.4), the whole body, never a bare flag clear.
    pub fn apply_key_edge(&mut self, raw: &RawMotionState) -> Result<(), PhysicsError> {
        // Item JUMP1 — §3.9 (A·R375 #716): every key reaches the body through `MovePlayer` →
        // `CPhysicsObj::DoMotion` / `StopMotion`, which write +0xCC := 1 (every local motion).
        self.sim.obj.last_move_was_autonomous = true;
        self.sim
            .command(&Command::MoveToState(Box::new(raw.clone())))
    }

    /// `ApplyCurrentMovement`'s apply alone (`physics/movement.md` §3.9.1 (c) 5): the raw
    /// state applied to the body, control untouched, nothing sent — the caller's
    /// `SendMovementEvent` reports it (a `MoveToState` command cancels a MoveTo, §3.10; a
    /// re-apply is not a movement message).
    pub fn apply_raw_state(&mut self, raw: RawMotionState) -> Result<(), PhysicsError> {
        // Item JUMP1 — §3.9 (A·R375 #716): `MovePlayer` per slot → `CPhysicsObj::DoMotion` /
        // `StopMotion`, +0xCC := 1.
        self.sim.obj.last_move_was_autonomous = true;
        self.sim.obj.set_raw_state(raw)
    }

    /// `CMotionInterp::set_hold_run(run, 1)` on the player (`physics/movement.md` §3.2,
    /// `ui/panels.md` §6.10.2 item 8): the raw hold key `(run != 0) + HoldKey_None`, applied,
    /// and nothing sent — the next movement event carries it.
    pub fn set_hold_run(&mut self, run: bool) -> Result<(), PhysicsError> {
        let mut raw = self.sim.obj.raw_state().clone();
        raw.current_holdkey = ac_physics::object::hold_key_for_run(run);
        self.sim.obj.set_raw_state(raw)
    }

    /// `SendMovementEvent` alone — the raw state reported, the body not commanded and
    /// control not taken back. `LoseKeyboardFocus`'s tail while the player is dead
    /// (`ui/panels.md` §6.11.7 item 1): `MovePlayer` drops the apply, the report goes.
    pub fn send_movement_event(&mut self, raw: &RawMotionState, what: &str) -> Outgoing {
        self.move_to_state(raw, what)
    }

    fn move_to_state(&mut self, raw: &RawMotionState, what: &str) -> Outgoing {
        // §3.9.3 (b) 5: `SendMovementEvent` writes `last_sent_position_time` and nothing
        // else — the interval clock restarts, the position and the plane stay.
        self.last_position_send = self.sim.timer.cur_time();
        let flags = if self.contact_flag() {
            out::MoveToState::FLAG_CONTACT
        } else {
            0
        } | if self.sim.obj.standing_longjump {
            out::MoveToState::FLAG_LONGJUMP
        } else {
            0
        };
        Outgoing {
            payload: out::ActionPayload::MoveToState(out::MoveToState {
                motion: to_wire_raw(raw),
                position: self.wire_position(),
                timestamps: self.timestamps(),
                flags,
            }),
            what: what.to_string(),
        }
    }

    /// The entry-completion action. `messages-outbound.md` §3.6 names `0x00A1
    /// LoginComplete` in its own client→server census but leaves the payload to §5,
    /// so the payload here is **measured, not assumed**: all 120 captured instances
    /// are a bare `{0xF7B1, sequence, 0x00A1}` with nothing after, which the `net-msg`
    /// parity check asserts.
    ///
    /// It matters to movement: until it arrives ACE keeps the character in its
    /// entering state — it applies the *actions* (a jump still costs stamina) but not
    /// the *positions* they carry, so the character stands frozen at its entry point
    /// and never finishes materialising for other players. Measured live: without it
    /// the server reports 0 position updates for us and saves the entry position on
    /// logout; with it, 23 and the walked-to position.
    pub fn login_complete(&self) -> Outgoing {
        Outgoing {
            payload: login_complete_action(),
            what: "LoginComplete".to_string(),
        }
    }

    /// A **client-initiated** `MoveToManager::TurnToHeading` — the same node machine
    /// an inbound §3.10 type 8 or 9 drives, entered from our own side.
    ///
    /// Its one caller is `render/camera.md` §3.5's `Rotate` arm 2: in first person
    /// there is no camera yaw at all, so `CameraRotateLeft` / `Right` turn the
    /// **body** by `CAMERA_TURN_INCREMENT` degrees "through the command
    /// interpreter's turn-to-heading slot" — which is this. `degrees` is an absolute
    /// compass heading and is wrapped here, because the caller works in deltas.
    ///
    /// Nothing is sent from here: the turn is autonomous movement like any other, so
    /// the next [`MoveDriver::frame`] reports it through the ordinary
    /// position/`MoveToState` path rather than through a message of its own.
    pub fn turn_to_heading(&mut self, degrees: f32) {
        let heading = degrees.rem_euclid(360.0);
        self.apply(&Command::TurnTo {
            heading,
            params: Box::new(MovementParameters::default()),
        });
    }

    /// Item EXT28: the body's heading written at once (`Frame::set_heading`, `physics/frame.md`
    /// §3.5.4), every motion left running — a host's snap steer (`Action::SetHeading`). Nothing is
    /// sent from here: the next [`MoveDriver::frame`] reports the new orientation through the
    /// ordinary position path. [DERIVED — host seam: the RynthCore plugin contract, not a retail
    /// player path; retail's turn is [`MoveDriver::turn_to_heading`].]
    pub fn set_heading(&mut self, degrees: f32) {
        self.sim
            .obj
            .position
            .frame
            .set_heading(degrees.rem_euclid(360.0));
    }

    /// The jump key going **down** (`CommenceJump`, §3.7): charge, and report the
    /// state change — §3.9 lists jump-charge start among MoveToState's triggers
    /// (§3.7.3: *"the charge posture goes to the server at once"*). `load` is the
    /// character's `InqLoad` for the charge gate's 0x49.
    pub fn charge_jump(&mut self, load: f32) -> Result<Vec<Outgoing>, PhysicsError> {
        self.sim.command(&Command::ChargeJump { load })?;
        self.charging = true;
        let raw = self.sim.obj.raw.clone();
        Ok(vec![self.move_to_state(&raw, "MoveToState(jump-charge)")])
    }

    /// `ClientCombatSystem::FinishJump`'s motion half (§3.7.3): *"clears the
    /// motion interpolator's `standing_longjump`"*. The bar half is the combat
    /// model's (`acre::jumpbar`). Run on both `DoJump` arms and on the two
    /// cancel paths (`LoseKeyboardFocus`, the Escape ladder), which send no
    /// `Jump`.
    pub fn finish_jump(&mut self) {
        self.sim.obj.standing_longjump = false;
        self.charging = false;
    }

    /// The jump key going **up**: take off, and send the JumpPack (§3.9/§3.11).
    ///
    /// `extent` is the charge (0..1), `jump_skill`/`load` the character's quality
    /// inputs to `jump_height` (§3.7). The pack's velocity is the object's global
    /// velocity in local axes *after* takeoff.
    pub fn jump(
        &mut self,
        extent: f32,
        jump_skill: Option<f32>,
        load: f32,
    ) -> Result<Vec<Outgoing>, PhysicsError> {
        self.sim.command(&Command::Jump {
            extent,
            jump_skill,
            load,
        })?;
        self.charging = false;
        let v_local = self
            .sim
            .obj
            .position
            .frame
            .global_to_local_vec(self.sim.obj.velocity);
        Ok(vec![Outgoing {
            payload: out::ActionPayload::Jump(out::Jump {
                extent,
                velocity: v_local.to_array(),
                position: self.wire_position(),
                timestamps: self.timestamps(),
            }),
            what: "Jump".to_string(),
        }])
    }

    /// One rendered frame: step the sim, then run `ShouldSendPositionEvent` (§3.9).
    pub fn frame(&mut self, raw_seconds: f64) -> Result<Vec<Outgoing>, PhysicsError> {
        // Item TP7: a body with no cell is not ACTIVE — the clock runs, the object does not
        // (`collision.md` §3.10 (3)); nothing is reported from no cell.
        if self.no_cell {
            self.sim.frame_inactive(raw_seconds);
            return Ok(Vec::new());
        }
        self.sim.frame(raw_seconds)?;
        Ok(self.position_event().into_iter().collect())
    }

    /// `CommandInterpreter::UseTime` → `ShouldSendPositionEvent` (§3.9). Returns the
    /// AutonomousPosition to send, if this frame is one that sends.
    ///
    /// **Board defect 28(a) lived here.** This body used to end with *"suppressed
    /// while the server drives us"* — a `controlled_by_server` reject. §3.9's gate is
    /// `autonomy_level == 2`, which is a different field: it is 2 by default and only
    /// `AutonomyLevel 0xF752` moves it, while `controlled_by_server` is the
    /// `CommandInterpreter`'s control flag and per §3.9 *starts set*. Conflating them
    /// silenced the position stream **permanently** from the first server movement,
    /// because nothing clears the flag but a movement key press.
    ///
    /// That is what left a walk-to-the-item pickup unfinished. The server answers an
    /// out-of-range `PutItemInContainer` with a `MoveToObject` approach (§3.10 type
    /// 6); the client walks it; and then — with the reports off — the server never
    /// learns the character arrived, so it never sends the answer that
    /// `world/inventory.md` §3.8.10 says is the **only** thing that clears
    /// `prevRequest`. The request stays outstanding for that object forever and the
    /// gate correctly refuses every retry. The refusal was the symptom; this was the
    /// cause. [DERIVED — §3.9's two named fields; the completion path is `physics/movement.md`
    /// §3.8.1 (A·R64): nothing on the client completes a type-6 approach.]
    fn position_event(&mut self) -> Option<Outgoing> {
        let now = self.sim.timer.cur_time();
        let pos = self.sim.obj.position;
        // §3.9.3 (b) 4 — `SendPositionEvent` sends only with `transient_state` bits 0x1 AND
        // 0x2 and a valid position; a refused frame writes nothing, so the report stays owed.
        if !self.contact_flag() || !pos.frame.is_valid() {
            return None;
        }
        let plane = self.sim.obj.contact_plane.map(|p| p.plane);
        // §3.9.3 (b) 1–3: every comparand is the last SENT value; the plane only inside the
        // interval. `None` (no report yet, or the teleport sentinel) differs in both arms.
        let past_interval = now > self.last_position_send + TIME_BETWEEN_POSITION_EVENTS;
        let reason = match self.last_sent_position {
            None if past_interval => Some(PositionReason::Interval),
            None => Some(PositionReason::CellChange),
            Some(p) if p.objcell.raw() != pos.objcell.raw() => Some(if past_interval {
                PositionReason::Interval
            } else {
                PositionReason::CellChange
            }),
            Some(p) if past_interval => {
                (!p.frame.is_equal(&pos.frame)).then_some(PositionReason::Interval)
            }
            // §3.9.3 (b) 6: `Plane::operator==`, a tolerance — never the derived exact `==`.
            // `None` (no contact plane) equals only `None`.
            Some(_) => {
                let same = match (plane, self.last_sent_contact_plane) {
                    (Some(a), Some(b)) => a.is_equal(&b),
                    (a, b) => a.is_none() && b.is_none(),
                };
                (!same).then_some(PositionReason::ContactChange)
            }
        };
        let reason = reason?;
        self.last_position_send = now;
        self.last_sent_position = Some(pos);
        self.last_sent_contact_plane = plane;
        Some(Outgoing {
            payload: out::ActionPayload::AutonomousPosition(out::AutonomousPosition {
                position: self.wire_position(),
                timestamps: self.timestamps(),
                contact: u8::from(self.contact_flag()),
            }),
            what: format!("AutonomousPosition({reason:?})"),
        })
    }

    // ---- inbound -------------------------------------------------------------------

    /// A movement carrier addressed to the player (§3.10): run the two 16-bit gates,
    /// then classify. An autonomous one is the client's own echo — timestamp-consumed,
    /// never applied. A non-autonomous one is `LoseControlToServer` **and is applied**.
    ///
    /// Applying it is the half this driver used to skip, and skipping it is A1 board
    /// defect 28(a): retail walks the character to the item you try to pick up, and
    /// the walk is not the client's idea — the server sends a **`MoveToObject`**
    /// (§3.10 type 6) and the client's own `MoveToManager` runs it. A client that
    /// consumes the timestamps and drops the payload stands still, so a pickup only
    /// works at point-blank range, and its console fills with "the server took control
    /// of our movement" — which was the server doing exactly what it should.
    pub fn on_server_movement(&mut self, ev: &MovementEvent) -> ServerReaction {
        self.on_server_movement_toward(ev, None)
    }

    /// [`Self::on_server_movement`] with the payload's TARGET resolved by the
    /// caller — the world-space origin of the object a type-6/type-8 names, when
    /// the client has its create. §3.8: `MoveToObject` and `TurnToObject` first
    /// request **target tracking** (`set_target`, radius 0.5) and build their
    /// nodes on the `HandleUpdateTarget` callback, i.e. against the object's own
    /// position; §3.10 row 8's `TurnToHeading` is the **unknown-gid** fallback.
    /// This driver has no target-info feed, so the caller hands the position in
    /// once, which is right for a stationary target (a door) and one-shot for a
    /// moving one.
    ///
    /// Measured live, 2026-09-10 (`--probe-door` run 4, ace-vanilla, door
    /// `0x7a9b401f`): the Use was answered by a type 8 with **`desired_heading
    /// 0.0`** while the door stood at bearing **318.1°**, 0.59 m away — and the
    /// body turned to face NORTH. That is the reported turn to a point that is
    /// not the door's centre: the point was the payload's heading, not the
    /// door. With the target resolved the turn goes to the object.
    ///
    /// **Left open, stated:** whether a KNOWN gid's payload heading is also an
    /// OFFSET on the bearing (as `HandleMoveToPosition`'s `bearing +
    /// get_desired_heading` is) or is ignored. Every ACE type 8 seen here carries
    /// 0.0, where the two readings agree; the corpus's non-zero body headings
    /// (13,394 of 13,489, `phys-move`) do not settle it. Filed as an RE gap.
    pub fn on_server_movement_toward(
        &mut self,
        ev: &MovementEvent,
        target: Option<MoveTarget>,
    ) -> ServerReaction {
        let r = self.set_object_movement(ev, target);
        if matches!(
            r,
            ServerReaction::ServerControl | ServerReaction::ServerWalkSuppressed
        ) {
            // The answer 1 ⇒ the dispatcher's `LoseControlToServer` (§3.10 ¶"Which path a
            // carrier takes", the `0xF74C` / `0xF619` row).
            self.lose_control_to_server();
        }
        r
    }

    /// **Item PCRE2 — the in-place re-create's movement on the player** (`movement.md` §3.10
    /// ¶"Which path a carrier takes", the in-place row; `world/objects.md` A·R412;
    /// `animation.md` §3.19 step 6): `HandleCreateObject` hands a held gid's payload at an
    /// equal instance stamp to the 6-arg `SetObjectMovement` — both gates, an autonomous
    /// payload consumed unapplied, a non-autonomous one applied — and **discards the answer**:
    /// no `LoseControlToServer` on this arm.
    pub fn on_in_place_movement(
        &mut self,
        ev: &MovementEvent,
        target: Option<MoveTarget>,
    ) -> ServerReaction {
        self.set_object_movement(ev, target)
    }

    /// `CommandInterpreter::LoseControlToServer`'s flag half (§3.9.1 (e) #7): `controlled_by_server
    /// := 1` (`autonomy_level` is 2 here, never 0). `SetAutoRun(0, 0)` and `FinishJump` are the
    /// App's (`App::lose_control_to_server`). It SENDS NOTHING (§3.9's A·R323 CONTRADICTION;
    /// §3.9.3 CLIENT 4): the server learns an approach's progress from the ordinary §3.9.3 (b)
    /// rule as the body moves (defect 28(a)'s stream, never gated on who steers).
    pub fn lose_control_to_server(&mut self) {
        self.controlled_by_server = true;
    }

    /// The 6-arg `CPhysics::SetObjectMovement` core on the player (§3.10 PRECISION, A·R498): gate
    /// 1 — `movement_ts` strictly newer than `update_times[1]` (16-bit, half-range `0x7FFF`), else
    /// `Stale` with nothing stored; stored. Gate 2 — `Stale` when `update_times[5]` is newer than
    /// the incoming `server_control_ts` (equal passes; `[1]` already stored); stored. The player's
    /// autonomous payload is `OwnEcho` (stamps stored, payload unapplied, +0xCC untouched); any
    /// other stores its autonomous word (0) into +0xCC and runs `unpack_movement` — the answer 1
    /// is `ServerControl`. Who acts on the answer is the carrier's caller.
    fn set_object_movement(
        &mut self,
        ev: &MovementEvent,
        target: Option<MoveTarget>,
    ) -> ServerReaction {
        if !is_newer(self.times[ts_index::MOVEMENT], ev.movement_ts) {
            return ServerReaction::Stale;
        }
        self.times[ts_index::MOVEMENT] = ev.movement_ts;
        if is_newer(ev.server_control_ts, self.times[ts_index::SERVER_CONTROL]) {
            return ServerReaction::Stale;
        }
        self.times[ts_index::SERVER_CONTROL] = ev.server_control_ts;
        if ev.autonomous {
            return ServerReaction::OwnEcho;
        }
        // Item PB3 — `movement.md` §3.9 (A·R375 #716): `CPhysics::SetObjectMovement` stores the
        // payload's autonomous flag (0) into `last_move_was_autonomous` (+0xCC) BEFORE
        // `unpack_movement`; it stays 0 until the next local motion or the take-back.
        self.sim.obj.last_move_was_autonomous = false;
        if self.suppress_server_walks {
            let walk = match &ev.payload.body {
                MovementBody::MoveToObject { target_gid, .. } => Some(Some(*target_gid)),
                MovementBody::MoveToPosition { .. } => Some(None),
                _ => None,
            };
            if let Some(target) = walk {
                self.server_walks_suppressed += 1;
                self.last_suppressed_walk = Some(target);
                return ServerReaction::ServerWalkSuppressed;
            }
        }
        // `unpack_movement`'s one `DoMotion(style)` runs inside `apply_movement_body` — after
        // `cancel_moveto` + `unstick_from_object`, before the type switch (§3.4 A·R497, item
        // STYLE1; the stance survives the next key edge, item CS1).
        self.apply_server_payload(ev.payload.style_index, &ev.payload.body, target);
        // §3.10 row 0 / §3.11.2 (c) 1: `motion_flags & 1` → `stick_to_object(gid)` — the
        // owner resolves the target (item MJ1).
        if let MovementBody::InterpretedState {
            sticky_gid: Some(gid),
            ..
        } = &ev.payload.body
        {
            self.pending_stick = Some(*gid);
        }
        ServerReaction::ServerControl
    }

    /// **Item PCRE1 — the player's OWN create's `MOVEMENT` payload** (`movement.md` §3.10
    /// carrier table row 2). His `0xF745` is the FRESH arm of `SmartBox::HandleCreateObject`
    /// (`world/objects.md` A·R412): `CreateObject` → `set_description`, whose order is
    /// `SetMotionTableID` → `unpack_movement` → `set_state`, all before `enter_world`
    /// (`animation.md` §3.19 step 1) — `CPhysics::SetObjectMovement` and its two gates are
    /// the in-place re-create arm's (§3.19 step 6), not this one. So: the create's
    /// `autonomous` word into `last_move_was_autonomous` (`set_description`, §3.9's +0xCC
    /// writer census), then the payload through the ONE `unpack_movement` body
    /// ([`apply_movement_body`]) every carrier takes. The nine stamps are the driver's
    /// from [`MoveDriver::new`]. Called before the placement (`build_player_body`).
    /// **Item PCRE3**: every type (0, 6–9) through [`apply_create_body`] — at the pre-world
    /// frame; `target` is a type 6 / 8 target the caller resolved (`None`: §3.10's fallback).
    pub fn apply_create_movement(
        &mut self,
        style_index: Option<u16>,
        body: &MovementBody,
        target: Option<MoveTarget>,
        autonomous: bool,
    ) {
        self.sim.obj.last_move_was_autonomous = autonomous;
        // Item PCRE3 — at the pre-world frame (§3.10 ¶"The pre-world frame", case (iii)).
        let r = apply_create_body(
            &mut self.sim,
            style_index,
            body,
            target,
            &mut self.server_action_stamp,
            true,
        );
        if let Some(e) = r.error {
            self.last_apply_error = Some(e);
        }
    }

    /// The sweep gate's answer on the last [`MoveDriver::frame`] — see
    /// [`Sim::sweep_delta`]. The camera lerp steps on exactly this
    /// (`render/camera.md` §3.4.1).
    pub fn sweep_delta(&self) -> Option<f64> {
        self.sim.sweep_delta()
    }

    /// `Timer::cur_time` as the physics latched it this frame
    /// (`physics/frame.md` §3.4).
    pub fn cur_time(&self) -> f64 {
        self.sim.timer.cur_time()
    }

    /// `MovementManager::unpack_movement`'s apply half for the **player** (§3.10).
    ///
    /// On entry it *always* cancels any running MoveTo and unsticks — that is the
    /// spec's own first sentence about the payload, and it holds for every type,
    /// including the ones this client does not yet route.
    ///
    /// All five types are routed:
    ///
    /// | Type | What runs |
    /// |---|---|
    /// | 0 `InterpretedState` | `move_to_interpreted_state` — adopt the style and the three locomotion slots |
    /// | 6 `MoveToObject` | `MoveToManager::MoveToPosition` against the **unpacked origin the message carries** |
    /// | 7 `MoveToPosition` | `MoveToManager::MoveToPosition` |
    /// | 8 `TurnToObject` | `MoveToManager::TurnToHeading` against the payload's **body** heading |
    /// | 9 `TurnToHeading` | `MoveToManager::TurnToHeading` |
    ///
    /// **Type 0 is the one ace-vanilla actually uses for a pickup approach**,
    /// measured 2026-09-07: the server answers a ground `PutItemInContainer` by
    /// pushing a non-autonomous interpreted state whose forward slot is a run
    /// command, and a stand when it arrives — not a `MoveToObject`. Retail's own
    /// corpus carries 12,761 `MoveToObject`s against 246,232 interpreted states
    /// (§3.10's census), so both are real traffic and both are routed.
    ///
    /// The state arrives **already adjusted** (§3.4 ran on the sender), so it is
    /// adopted through `set_interpreted_state` rather than fed to
    /// `set_raw_state`, which would apply the run/backwards normalisation a
    /// second time.
    ///
    /// The type-0 **action list** (item C2, 2026-09-16): each entry whose 15-bit
    /// stamp is newer than `server_action_stamp` is accepted; a non-autonomous
    /// one is issued as `DoInterpretedMotion` through the body's motion path
    /// (`PhysicsObj::set_interpreted_state`), an autonomous one is the client's
    /// own echo and only moves the stamp. The log-off dissolve is one of these
    /// (`world/portalspace.md` §8.1.4a).
    ///
    /// **Type 6 is the spec's own unknown-gid fallback taken unconditionally, and
    /// that is a deliberate narrowing, not a reading of the spec.** §3.8 says
    /// `MoveToObject` first requests target tracking (`set_target`, radius 0.5) and
    /// builds its nodes on the `HandleUpdateTarget` callback, so retail *follows* a
    /// target that moves while you approach. This driver has no target-info feed —
    /// nothing surfaces another object's position updates to it — so it builds the
    /// node from the origin the message already carries, which is exactly what §3.10
    /// row 6 prescribes when the gid is unknown, and records the gid in
    /// [`MoveDriver::moveto_target`] so the gap is visible rather than silent. For a
    /// ground item, which is what defect 28(a) is about, the two are the same walk;
    /// for a fleeing creature they are not. The tracking half is in `BACKLOG.md`.
    ///
    /// **Type 8 takes §3.10 row 8's own unknown-gid fallback, and which heading that
    /// fallback turns to is a MEASUREMENT, not a reading.** Row 8 gives the payload two
    /// headings — a bare `f32 desired_heading` of its own, and the one inside the
    /// 12-byte `MovementParameters` — and then says only "`TurnToObject` (unknown gid ⇒
    /// `TurnToHeading`)", which does not say which. The corpus does: across all **13,489**
    /// type-8 payloads in the §6 [C] set the *params* heading is `0.0` **every time**,
    /// while the *body* heading is non-zero in **13,394** of them and spans the whole
    /// compass (max 359.99 — degrees, the unit [`Command::TurnTo`] already takes). So the
    /// body field is the turn target and the params field carries nothing here. That is
    /// asserted, not remembered: `cargo xtask parity phys-move` fails if either count
    /// moves.
    ///
    /// The narrowing is the same one type 6 takes and is stated for the same reason:
    /// §3.8's `TurnToObject` requests target tracking (`set_target`) and re-aims on the
    /// `HandleUpdateTarget` callback, so retail keeps facing a target that walks away.
    /// A `TurnToObject` is aimed ONCE (§3.8: only a MoveToObject re-aims; §3.11.1), so it
    /// turns to the bearing as the order lands and records the gid in
    /// [`MoveDriver::moveto_target`]. A MoveToObject's move node is re-aimed by the
    /// owner's `App::retarget_approaches` from the target's live position every tick —
    /// the same updates the creatures' approaches take (item MF2).
    ///
    /// **No arrival hook is added, deliberately.** §3.8.1 settled that the client does
    /// **nothing** when a server-driven approach completes — `BeginNextNode` on an empty
    /// queue reaches only `CleanUp` / `StopCompletely` / `StickTo`, with no send and no
    /// re-issue — so a turn that finishes finishes, and the server fires whatever it
    /// queued behind it.
    fn apply_server_payload(
        &mut self,
        style_index: u16,
        body: &MovementBody,
        target: Option<MoveTarget>,
    ) {
        self.moveto_target = None;
        self.server_moves_applied += 1;
        // Item DG3: ONE body for the player and every creature
        // (`apply_movement_body`); this driver keeps its counters off the report.
        let r = apply_movement_body(
            &mut self.sim,
            Some(style_index),
            body,
            target,
            &mut self.server_action_stamp,
            true,
        );
        self.moveto_target = r.target;
        if let MovementBody::InterpretedState { .. } = body {
            self.last_actions_issued = r.actions_issued;
            self.actions_echoed += r.echoed;
        }
        if let Some(t) = r.turn_to_object {
            self.last_turn_to_object = Some(t);
            self.turns_to_object_applied += 1;
        }
        if let Some(e) = r.error {
            self.last_apply_error = Some(e);
        }
    }

    /// Run one applied command, keeping the failure rather than dropping it.
    fn apply(&mut self, c: &Command) {
        if let Err(e) = self.sim.command(c) {
            self.last_apply_error = Some(e.to_string());
        }
    }

    /// A `0xF748 UpdatePosition` addressed to the player — `SmartBox::HandleReceivedPosition`'s
    /// arm selection (`movement.md` §3.11.2 (j) "The leash on the LOCAL player" 3, item SY1):
    /// a teleport stamp OLDER than ours drops it; a newer `FORCE_POSITION_TS` →
    /// [`ServerReaction::PositionBlip`]; otherwise a newer `POSITION_TS` → the teleport arm on
    /// a newer `TELEPORT_TS`, else the ordinary arm; anything else is stale. Each stamp slot
    /// keeps the newer-only law. There is NO distance test here: a position is adopted only by
    /// the blip and teleport arms — the ordinary arm only re-anchors the leash.
    pub fn on_server_position(&mut self, pack: &PositionPack) -> ServerReaction {
        let Some(p) = to_typed(pack.objcell_id, pack.origin, pack.quat) else {
            return ServerReaction::Stale;
        };
        // The instance timestamp advances with every server-side position message.
        self.times[ts_index::INSTANCE] = pack.instance_ts;
        // Item PCRE2 — every stamp gate is `CPhysicsObj::is_newer`'s 16-bit wraparound
        // (`messages-inbound.md` §3.7.1; `movement.md` §3.10 PRECISION, A·R498).
        if is_newer(pack.teleport_ts, self.times[ts_index::TELEPORT]) {
            return ServerReaction::Stale;
        }
        if is_newer(self.times[ts_index::FORCE_POSITION], pack.force_position_ts) {
            self.times[ts_index::FORCE_POSITION] = pack.force_position_ts;
            self.last_blip_distance = self.sim.obj.position.distance(&p);
            return ServerReaction::PositionBlip;
        }
        if !is_newer(self.times[ts_index::POSITION], pack.position_ts) {
            return ServerReaction::Stale;
        }
        self.times[ts_index::POSITION] = pack.position_ts;
        if is_newer(self.times[ts_index::TELEPORT], pack.teleport_ts) {
            self.times[ts_index::TELEPORT] = pack.teleport_ts;
            ServerReaction::PositionTeleport
        } else {
            ServerReaction::PositionOrdinary
        }
    }

    /// `SmartBox::PlayerPositionUpdated(0, distance)`'s snap test for the blip arm
    /// (`render/camera.md` §3.12; `movement.md` §3.11's `GetAutonomyBlipDistance`, A·R204):
    /// the camera snaps only when the blip's distance EXCEEDS the player's blip distance in
    /// his (adopted) cell — 100 m outdoors, 25 m indoors. Call after [`Self::adopt`].
    pub fn blip_snaps(&self) -> bool {
        self.last_blip_distance
            > ac_physics::object::autonomy_blip_distance(true, self.sim.obj.position.objcell.raw())
    }

    /// `TeleportPlayer`'s `velocity := 0` (`movement.md` §3.11.2 (j) LOCAL 3): the teleport
    /// arm's body after [`Self::adopt`].
    pub fn teleport_stop(&mut self) {
        self.sim.obj.velocity = Vec3::ZERO;
    }

    /// **Item FX17 — `CPhysicsObj::teleport_hook`** (`physics/remote-objects.md` §5, reached from
    /// `collision.md` §3.10's `PlayerPositionUpdated(1, FLT_MAX)`), in the § order: cancel the
    /// MoveTo (`0x3C`; the code is never read, §3.8.4), the `PositionManager` exit — unstick
    /// (`movement.md` §3.11.2 (h)'s teleport row), `StopInterpolating`, `UnConstrain` — the
    /// target cleared — and LAST `report_collision_end(force = 1)` (§5's order; the sweep is
    /// `collision.md` §3.7.1's, item TOUCH1: the table emptied, every record's end reported;
    /// `resolve` is `CObjectMaint::GetObjectA` → the other's state word). The teleport arm
    /// only — never the blip arm (`PlayerPositionUpdated(0, …)`).
    pub fn teleport_hook(
        &mut self,
        resolve: &mut dyn FnMut(u32) -> Option<u32>,
    ) -> Result<(), PhysicsError> {
        self.sim.moveto.cancel_move_to(&mut self.sim.obj)?;
        self.sim.obj.unstick(ac_physics::sticky::Unstick::ExitWorld);
        if let Some(i) = self.sim.obj.interp.as_mut() {
            i.stop();
        }
        self.sim.obj.constraint.unconstrain();
        self.sim.moveto.followed = None;
        self.sim.obj.report_collision_end(true, resolve);
        Ok(())
    }

    /// Adopt a server position outright — the teleport case (§3.11's blip, and the
    /// `0xF751` teleport that follows a portal). The wire cell id is authoritative
    /// and is never recomputed (`frame.md` §3.5's ownership law).
    ///
    /// **Item PB3** — `physics/collision.md` §3.10 (A·R378): `TeleportPlayer` and `BlipPlayer`
    /// both call `SetPositionSimple(pos, 1)` = `SetPosition` with `0x1012` (`SEND_POSITION_EVENT
    /// | SLIDE | TELEPORT`) — a sliding placement (probe, spot, spiral, ground snap; the clamp
    /// never meets the player): [`Sim::set_position_simple`], the canon placement, over the
    /// sim's own landscape. A placement that finds no free spot leaves the body where it was.
    pub fn adopt(&mut self, pack: &PositionPack) -> Result<bool, PhysicsError> {
        let Some(p) = to_typed(pack.objcell_id, pack.origin, pack.quat) else {
            return Ok(false);
        };
        let rep = self.sim.set_position_simple(p);
        // Item TP7: a placement that ran puts him in a cell; a refused one keeps the old
        // position — and its cell (A·R416).
        if rep.free {
            self.no_cell = false;
        }
        // Item TP6 — `remote-objects.md` §3.2 (A·R416): a refused placement writes nothing (the
        // body stays where it was), and `TeleportPlayer` / `MoveOrTeleport` never read the
        // result — `PlayerPositionUpdated` (the viewer's re-snap) runs either way, so the
        // callers' follow-ups run on a refusal too.
        if !rep.free {
            println!(
                "SetPositionSimple(0x1012): no free spot at {:#010x} — the body stays",
                p.objcell.raw()
            );
        }
        // §3.9.3 CLIENT 2: retail keeps the departure's `last_sent_position`, whose cell
        // differs from the new one; this sentinel "differs" in both arms — the same single
        // report on the first contact frame, against no teleport gate.
        self.last_sent_position = None;
        self.last_position_send = self.sim.timer.cur_time() - TIME_BETWEEN_POSITION_EVENTS;
        Ok(true)
    }
}

impl MoveDriver {
    /// **Item TP7 — the far `TeleportPlayer`** (`physics/collision.md` §3.10 (3), A·R437): the
    /// destination's cell is not in the loaded landscape, so `SetPositionSimple` takes
    /// `SetPositionInternal`'s NO-CELL arm — the REQUESTED position is stored with no probe,
    /// the player is parked with no cell (`GotoLostCell`, `ACTIVE` cleared) and the call
    /// answers OK. `PlayerPositionUpdated` then moves the viewer and the cell load to it;
    /// [`Self::reenter_visibility`] places him when the cell loads. Never the old position.
    pub fn store_no_cell(&mut self, pack: &PositionPack) -> bool {
        let Some(p) = to_typed(pack.objcell_id, pack.origin, pack.quat) else {
            return false;
        };
        self.sim.obj.position = p;
        self.no_cell = true;
        println!(
            "TeleportPlayer: {:#010x} is not loaded — the position stored with no cell (collision.md §3.10 (3)); placed when it loads",
            p.objcell.raw()
        );
        self.last_sent_position = None;
        self.last_position_send = self.sim.timer.cur_time() - TIME_BETWEEN_POSITION_EVENTS;
        true
    }

    /// **Item TP7 — `CPhysicsObj::reenter_visibility`** (`collision.md` §3.10 (3), A·R437:
    /// `InitObjCell` when the cell initialises, and `SmartBox::update_viewer` on every call while
    /// the player has no cell): `prepare_to_enter_world` + `SetPosition(m_position, 0x11 =
    /// PLACEMENT | SLIDE)` — the one placement body (§3.10 (2)) at the stored position, the cell
    /// derived from the point. Answers the placement; a refusal leaves him with no cell, to be
    /// tried again on the next call.
    pub fn reenter_visibility(&mut self) -> ac_physics::sim::Placement {
        // Item OBJM4 (`objects.md` §3.8.1 [P] + "The drain's order…", A·R485):
        // `reenter_visibility` = `prepare_to_enter_world` (the clock and the simulate bit;
        // the player's `update_viewer` arm included) THEN `SetPosition(m_position, 0x11)`.
        // The second call inside `SetPositionInternal` is idle.
        let now = self.sim.timer.cur_time();
        self.sim.obj.prepare_to_enter_world(now);
        let pos = self.sim.obj.position;
        let rep = self.sim.set_position_simple(pos);
        if rep.free {
            self.no_cell = false;
            println!(
                "reenter_visibility: placed at {:#010x} (the 0x11 placement on the loaded cell)",
                rep.placed.objcell.raw()
            );
        }
        rep
    }
}

/// The wire's type-0 `InterpretedMotionState` → the sim's in-memory form (§3.3/§3.10).
///
/// Each slot is a **packed command index**, resolved through
/// `ac_physics::command::resolve_index` (§3.2's low-word-is-the-index invariant); an
/// absent slot takes the field's documented default (`Ready` forward, 0 sidestep and
/// turn, the non-combat style, speed 1.0), and an index outside the command table
/// leaves that slot at its default rather than inventing a command.
/// What [`apply_movement_body`] did, for the caller's own bookkeeping.
#[derive(Debug, Default, Clone)]
pub struct AppliedMovement {
    /// The followed / faced object (types 6 and 8), when the body named one.
    pub target: Option<u32>,
    /// The actions issued off a type-0 body, `(command, speed)`.
    pub actions_issued: Vec<(u32, f32)>,
    /// Type-0 actions consumed as the local player's own echo.
    pub echoed: u32,
    /// A type-8 turn: the target and the heading taken.
    pub turn_to_object: Option<(u32, f32)>,
    /// A command the sim refused, kept rather than dropped.
    pub error: Option<String>,
}

/// **`MovementManager::unpack_movement`'s per-type body, applied to ONE sim**
/// (`movement.md` §3.10's table) — the player's `MoveDriver` and every creature
/// (`acre::motions`, item DG3) go through this and nothing else. On entry it
/// cancels any MoveTo (§3.10: *"on entry it always cancels any MoveTo"*). Then:
///
/// * type 0 — `move_to_interpreted_state`: the state adopted and re-applied
///   (`Sim::command(InterpretedState)`), the action list walked under the 15-bit
///   stamp gate (`accept_actions`) and, for an object with no weenie or whose
///   weenie `IsThePlayer` only (§3.4, item DP1), the autonomous echo filter
///   (§3.17(d)) — a creature has no autonomous gate;
/// * type 6 — `CPhysicsObj::MoveToObject` (§3.8): the nodes on the target's
///   position as the wire carried it, the gid remembered for re-targeting
///   (`MoveToManager::followed`); an unknown gid is `MoveToPosition` on the
///   unpacked origin (§3.10 row 6);
/// * type 7 — `MoveToManager::MoveToPosition`;
/// * type 8 — `TurnToObject`: a KNOWN target is faced (§3.8's target
///   tracking), an unknown one takes the payload's heading (§3.10 row 8);
/// * type 9 — `TurnToHeading`.
///
/// **The wire's `my_run_rate` is the MOVER's** (§3.10: *"this is how NPC speeds
/// reach the client (§3.4/§3.5 use it whenever the object has no qualities to
/// compute one)"*): it is stored on a creature's object (`weenie_run_rate`) and
/// ignored for the local player, whose rate is his own qualities'.
/// **Item MV1** — a MoveTo / TurnTo target as the caller resolved it when the order
/// arrived: its position as last reported (`movement.md` §3.8.2 (a): the target's own
/// `m_position`, never an extrapolated one) and its `CPartArray` cylinder — Setup radius /
/// height × scale, 0.0 with no part array — read ONCE here (§3.8.2 (c)).
#[derive(Debug, Clone, Copy)]
pub struct MoveTarget {
    pub position: Position,
    pub radius: f32,
    pub height: f32,
}

/// A target known only by its position: no part array (radius and height 0.0).
impl From<Position> for MoveTarget {
    fn from(position: Position) -> MoveTarget {
        MoveTarget {
            position,
            radius: 0.0,
            height: 0.0,
        }
    }
}

/// **Item PCRE3 — the pre-world frame** (`movement.md` §3.10 ¶"The pre-world frame", A·R499):
/// the `CPhysicsObj` ctor's `m_position` — cell **0**, quaternion (1, 0, 0, 0), origin (0, 0, 0),
/// heading 0. Nothing on the create path writes it before `unpack_movement`, so a create's body
/// (a fresh `makeObject`, a promoted queued-blob stub, the player's own create) is applied here.
pub const PRE_WORLD: Position = Position {
    objcell: LandcellId(0),
    frame: Frame::IDENTITY,
};

/// **Item PCRE3 — a create's `MOVEMENT` payload through [`apply_movement_body`]** (§3.10 ¶"Which
/// path a carrier takes", the fresh row: `set_description` → `unpack_movement`, before
/// `enter_world`). Every type, one body: the object's `m_position` is [`PRE_WORLD`] for the call,
/// so a type 6 / 7 order's `starting_position` and its first turn node's bearing are taken from
/// block (0, 0) at heading 0 (§3.10 ¶"The pre-world frame") — and §3.8's fail-distance test later
/// measures from there. `placed` is the create's own position, which `enter_world` writes after
/// (ours: the position the body was built at, restored).
pub fn apply_create_body(
    sim: &mut Sim,
    style_index: Option<u16>,
    body: &MovementBody,
    target: Option<MoveTarget>,
    action_stamp: &mut Option<u16>,
    local_player: bool,
) -> AppliedMovement {
    let placed = sim.obj.position;
    sim.obj.position = PRE_WORLD;
    let r = apply_movement_body(sim, style_index, body, target, action_stamp, local_player);
    sim.obj.position = placed;
    r
}

/// `MovementManager::unpack_movement` for one object (`movement.md` §3.10): `cancel_moveto`
/// and `unstick_from_object`, the header style's one `DoMotion(style)` (§3.4 A·R497 — when
/// it differs from the INTERPRETED style; both states' resets inside that call; before the
/// type switch, every carrier alike), then the movement-type switch. `style_index` is the
/// payload header's style word (`None` for a body with no header, which skips the style).
pub fn apply_movement_body(
    sim: &mut Sim,
    style_index: Option<u16>,
    body: &MovementBody,
    target: Option<MoveTarget>,
    action_stamp: &mut Option<u16>,
    local_player: bool,
) -> AppliedMovement {
    let mut r = AppliedMovement::default();
    // `unpack_movement+0x028` (§3.11.2 (h)): `cancel_moveto` — `CancelMoveTo(0x36)`,
    // `CleanUp` + `StopCompletely` when a MoveTo runs (§3.8.4) — then
    // `unstick_from_object`, before anything is decoded (item MJ1).
    if let Err(e) = sim.moveto.cancel_move_to(&mut sim.obj) {
        r.error = Some(e.to_string());
    }
    sim.obj
        .unstick(ac_physics::sticky::Unstick::MovementPayload);
    // Item STYLE1 — §3.4 ¶"The `0xF74C` style change, in order": the one `DoMotion(style)`,
    // after the cancel + unstick and before the type switch, on every carrier
    // (`PhysicsObj::do_motion_style` holds the guard and the two resets).
    if let Some(style) = style_index.and_then(resolve_index) {
        sim.obj.do_motion_style(style);
    }
    let mut apply = |sim: &mut Sim, c: &Command| {
        if let Err(e) = sim.command(c) {
            r.error = Some(e.to_string());
        }
    };
    let move_target = |target: &PositionOrigin| -> Option<Position> {
        let frame = Frame::new(Vec3::from_array(target.origin), Quat::IDENTITY)?;
        Some(Position::new(LandcellId(target.objcell_id), frame))
    };
    match body {
        MovementBody::MoveToObject {
            target_gid,
            target: origin,
            params,
            my_run_rate,
        } => {
            if !local_player {
                sim.obj.weenie_run_rate = Some(*my_run_rate);
            }
            r.target = Some(*target_gid);
            // The target's position: where the client knows it to be, else
            // the origin the wire carried (a `PositionOrigin` has no
            // quaternion; the node machine reads only the origin).
            let at = target.map(|t| t.position).or_else(|| move_target(origin));
            // §3.8.2 (c): the target's cylinder, captured once, as the order arrives.
            let (radius, height) = target.map_or((0.0, 0.0), |t| (t.radius, t.height));
            match at {
                Some(at) => {
                    let params = to_move_params(params);
                    sim.moveto
                        .move_to_object(&sim.obj, *target_gid, at, radius, height, params);
                }
                None => r.error = Some(format!("unusable target origin {:?}", origin.origin)),
            }
        }
        MovementBody::MoveToPosition {
            target: origin,
            params,
            my_run_rate,
        } => {
            if !local_player {
                sim.obj.weenie_run_rate = Some(*my_run_rate);
            }
            match move_target(origin) {
                Some(at) => apply(
                    sim,
                    &Command::MoveTo {
                        target: at,
                        params: Box::new(to_move_params(params)),
                    },
                ),
                None => r.error = Some(format!("unusable target origin {:?}", origin.origin)),
            }
        }
        MovementBody::TurnToHeading { params } => apply(
            sim,
            &Command::TurnTo {
                heading: params.desired_heading,
                params: Box::new(to_move_params(params)),
            },
        ),
        MovementBody::InterpretedState { state, .. } => {
            let mut interp = to_interpreted(state, sim.obj.run_rate);
            // Item DP1: `move_to_interpreted_state`'s per-node test is §3.4's
            // owner test, asked of the object (`weenie_obj` + `IsThePlayer`).
            let the_player = sim.obj.weenie_absent_or_the_player();
            let (accepted, echoed) = accept_actions(action_stamp, &state.commands, the_player);
            r.echoed = echoed;
            for item in accepted {
                interp.actions.push(ActionEntry {
                    command_index: item.command_index,
                    stamp: item.stamp,
                    autonomous: false,
                    speed: item.speed,
                });
                if let Some(cmd) = resolve_index(item.command_index) {
                    r.actions_issued.push((cmd, item.speed));
                }
            }
            apply(sim, &Command::InterpretedState(Box::new(interp)));
        }
        MovementBody::TurnToObject {
            target_gid,
            desired_heading,
            params,
        } => {
            r.target = Some(*target_gid);
            let heading = match target {
                Some(t) => sim.obj.position.heading(&t.position),
                None => *desired_heading,
            };
            r.turn_to_object = Some((*target_gid, heading));
            apply(
                sim,
                &Command::TurnTo {
                    heading,
                    params: Box::new(to_move_params(params)),
                },
            );
        }
    }
    r
}

fn to_interpreted(w: &InterpretedMotionStateWire, run_rate: f32) -> InterpretedMotionState {
    let _ = run_rate;
    let d = InterpretedMotionState::default();
    let cmd = |i: Option<u16>, fallback: u32| i.and_then(resolve_index).unwrap_or(fallback);
    InterpretedMotionState {
        current_style: cmd(w.style_index, d.current_style),
        forward_command: cmd(w.forward_index, d.forward_command),
        forward_speed: w.forward_speed_or_default(),
        sidestep_command: cmd(w.sidestep_index, d.sidestep_command),
        sidestep_speed: w.sidestep_speed_or_default(),
        turn_command: cmd(w.turn_index, d.turn_command),
        turn_speed: w.turn_speed_or_default(),
        // §3.10's action list is walked by `MoveDriver::apply_server_payload`
        // (the stamp gate and the echo filter live there) and filled in after.
        actions: Vec::new(),
    }
}

/// The wire's `MovementParameters::UnPackNet` → the sim's in-memory form (§3.8/§3.10).
/// The two carry the same fields under the same names; `hold_key_to_apply`,
/// `context_id` and `action_stamp` have no wire form on either UnPackNet variant and
/// keep the ctor defaults.
fn to_move_params(w: &MovementParametersWire) -> MovementParameters {
    MovementParameters {
        bitfield: w.bitfield,
        distance_to_object: w.distance_to_object,
        min_distance: w.min_distance,
        fail_distance: w.fail_distance,
        speed: w.speed,
        walk_run_threshhold: w.walk_run_threshhold,
        desired_heading: w.desired_heading,
        ..MovementParameters::default()
    }
}

/// The `ObjectCreate`/`UpdatePosition` position → the physics one. `None` when the
/// quaternion fails `Frame::UnPack`'s unit gate (`frame.md` §3.3).
pub fn to_typed(objcell_id: u32, origin: [f32; 3], quat: [f32; 4]) -> Option<Position> {
    let frame = Frame::new(Vec3::from_array(origin), Quat::from_array(quat))?;
    Some(Position::new(LandcellId(objcell_id), frame))
}

/// The same for the entry position the session hands out.
pub fn typed_from(p: &objects::Position) -> Option<Position> {
    to_typed(p.objcell_id, p.origin, p.quat)
}

/// The physics `RawMotionState` (concrete values) → the wire one (§3.3's
/// present-when-non-default packing). The inverse of the `phys-track` harness's
/// `to_physics_raw`.
pub fn to_wire_raw(raw: &RawMotionState) -> out::RawMotionState {
    let some_if = |cond: bool, v: u32| if cond { Some(v) } else { None };
    out::RawMotionState {
        current_holdkey: some_if(
            raw.current_holdkey != HoldKey::None,
            raw.current_holdkey as u32,
        ),
        current_style: some_if(
            raw.current_style != out::RawMotionState::DEFAULT_STYLE,
            raw.current_style,
        ),
        forward_command: some_if(
            raw.forward_command != out::RawMotionState::DEFAULT_FORWARD_COMMAND,
            raw.forward_command,
        ),
        forward_holdkey: some_if(
            raw.forward_holdkey != HoldKey::Invalid,
            raw.forward_holdkey as u32,
        ),
        forward_speed: if raw.forward_speed == out::RawMotionState::DEFAULT_SPEED {
            None
        } else {
            Some(raw.forward_speed)
        },
        sidestep_command: some_if(raw.sidestep_command != 0, raw.sidestep_command),
        sidestep_holdkey: some_if(
            raw.sidestep_holdkey != HoldKey::Invalid,
            raw.sidestep_holdkey as u32,
        ),
        sidestep_speed: if raw.sidestep_speed == out::RawMotionState::DEFAULT_SPEED {
            None
        } else {
            Some(raw.sidestep_speed)
        },
        turn_command: some_if(raw.turn_command != 0, raw.turn_command),
        turn_holdkey: some_if(
            raw.turn_holdkey != HoldKey::Invalid,
            raw.turn_holdkey as u32,
        ),
        turn_speed: if raw.turn_speed == out::RawMotionState::DEFAULT_SPEED {
            None
        } else {
            Some(raw.turn_speed)
        },
        // The raw action list (`movement.md` §3.9.2 (g), `messages-outbound.md` §3.3's
        // CONTRADICTION note): each entry `{u16 command index, u16 stamp | 0x8000 when
        // autonomous, f32 speed}` — a client-issued emote rides every MoveToState until
        // `MotionDone` erases it.
        commands: raw
            .actions
            .iter()
            .map(|a| out::RawCommand {
                command: a.command_index,
                stamp: a.stamp | if a.autonomous { 0x8000 } else { 0 },
                value: a.speed.to_bits(),
            })
            .collect(),
    }
}

/// Standing still: the ctor defaults (§3.3).
pub fn standing() -> RawMotionState {
    RawMotionState::default()
}

/// Walking forward — `WalkForward` with the hold key explicitly **None**, which is
/// what a walk key press means when a run key is not also held (§3.4).
pub fn walking() -> RawMotionState {
    RawMotionState {
        forward_command: command::WALK_FORWARD,
        current_holdkey: HoldKey::None,
        ..RawMotionState::default()
    }
}

/// Running forward: the same press with the Run hold key — §3.4's
/// `apply_run_to_command` turns WalkForward into RunForward at the run rate.
pub fn running() -> RawMotionState {
    RawMotionState {
        forward_command: command::WALK_FORWARD,
        current_holdkey: HoldKey::Run,
        ..RawMotionState::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::outbound::{ActionPayload, GameAction};

    fn sim_at(x: f32, y: f32, z: f32) -> Sim {
        let p = Position::new(
            LandcellId(0xA9B4_0019),
            Frame::new(Vec3::new(x, y, z), Quat::IDENTITY).expect("unit quat"),
        );
        Sim::new(p, 100.0)
    }

    /// Start well inside one 24 m landcell and walk along its axis, so the cadence
    /// tests see §3.9's interval branch and not its cell-change branch.
    fn driver() -> MoveDriver {
        MoveDriver::new(sim_at(90.0, 4.0, 94.005), [1, 2, 3, 4, 5, 6, 7, 8, 9])
    }

    #[test]
    fn the_wire_raw_state_round_trips_through_the_codec() {
        // Encode → decode a MoveToState built from each scripted state; the motion
        // state must survive the present-when-non-default packing unchanged.
        for raw in [standing(), walking(), running()] {
            let mut d = driver();
            let out = d.set_raw_state(raw.clone()).unwrap();
            let blob = out::GameAction {
                sequence: 1,
                payload: out[0].payload.clone(),
            }
            .encode()
            .unwrap();
            let back = GameAction::decode(&blob).unwrap();
            match back.payload {
                ActionPayload::MoveToState(m) => assert_eq!(m.motion, to_wire_raw(&raw)),
                other => panic!("expected MoveToState, got {other:?}"),
            }
        }
    }

    #[test]
    fn hold_run_is_on_the_wire_and_walking_is_the_absence_of_it() {
        // The run key is the ONLY difference between walk and run on the wire: both
        // carry forward_command = WalkForward (§3.4 applies the run, the wire does
        // not). Dropping current_holdkey would silently make every run a walk.
        assert_eq!(to_wire_raw(&running()).current_holdkey, Some(2));
        assert_eq!(to_wire_raw(&walking()).current_holdkey, None);
        assert_eq!(
            to_wire_raw(&running()).forward_command,
            Some(command::WALK_FORWARD)
        );
    }

    #[test]
    fn the_driver_emits_the_actions_a_scripted_input_implies() {
        // The driver decides *what* goes out; `Session::send_action` stamps §3.2's
        // shared `eventCounter_`. Here: a state edge, a position heartbeat, the
        // jump-charge edge and the JumpPack, in that order.
        let mut d = driver();
        let mut what = Vec::new();
        for o in d.set_raw_state(walking()).unwrap() {
            what.push(o.what.clone());
        }
        for o in d.frame(101.5).unwrap() {
            what.push(o.what.clone());
        }
        for o in d.charge_jump(0.5).unwrap() {
            what.push(o.what.clone());
        }
        for o in d.jump(1.0, Some(100.0), 0.5).unwrap() {
            what.push(o.what.clone());
        }
        assert_eq!(
            what,
            vec![
                "MoveToState",
                "AutonomousPosition(Interval)",
                "MoveToState(jump-charge)",
                "Jump"
            ]
        );
    }

    #[test]
    fn the_entry_completion_action_is_the_bare_opcode_the_captures_show() {
        // `net-msg` asserts the other half of this: all 120 captured `0x00A1`
        // actions carry zero payload bytes.
        let d = driver();
        let o = d.login_complete();
        assert_eq!(o.what, "LoginComplete");
        match &o.payload {
            out::ActionPayload::Other { opcode, payload } => {
                assert_eq!(*opcode, LOGIN_COMPLETE);
                assert!(payload.is_empty());
            }
            other => panic!("expected a verbatim Other action, got {other:?}"),
        }
        // Encoded, it is exactly the 12-byte wrapper and nothing else.
        let blob = out::GameAction {
            sequence: 1,
            payload: o.payload,
        }
        .encode()
        .unwrap();
        assert_eq!(blob.len(), 12);
    }

    #[test]
    fn the_four_timestamps_are_the_physicstimestamp_slots_the_spec_names() {
        // [8] instance, [5] server_controlled_move, [4] teleport, [6] force_position.
        let mut d = MoveDriver::new(
            sim_at(87.0, 13.0, 94.005),
            [10, 11, 12, 13, 14, 15, 16, 17, 18],
        );
        let o = &d.set_raw_state(walking()).unwrap()[0];
        match &o.payload {
            ActionPayload::MoveToState(m) => {
                assert_eq!(m.timestamps.instance, 18);
                assert_eq!(m.timestamps.server_control, 15);
                assert_eq!(m.timestamps.teleport, 14);
                assert_eq!(m.timestamps.force_position, 16);
            }
            other => panic!("expected MoveToState, got {other:?}"),
        }
    }

    #[test]
    fn position_events_hold_the_one_second_cadence() {
        let mut d = driver();
        d.set_raw_state(walking()).unwrap();
        // The first frame in world reports where we are (retail's last_send_time
        // starts at 0); after that it is one per second while moving.
        let mut sends = Vec::new();
        let mut t = 100.0;
        while t < 105.0 {
            t += 1.0 / 60.0;
            for o in d.frame(t).unwrap() {
                if o.what.starts_with("AutonomousPosition") {
                    sends.push(d.sim.timer.cur_time());
                }
            }
        }
        assert!(
            (4..=6).contains(&sends.len()),
            "≈1 Hz over 5 s, got {} sends",
            sends.len()
        );
        for w in sends.windows(2) {
            let dt = w[1] - w[0];
            assert!((0.95..=1.10).contains(&dt), "cadence {dt} s");
        }
    }

    #[test]
    fn a_standing_still_client_stops_reporting_after_the_first_send() {
        // §3.9's (a) requires the position to have CHANGED since the last send.
        let mut d = driver();
        let mut sends = 0;
        let mut t = 100.0;
        while t < 106.0 {
            t += 1.0 / 60.0;
            sends += d
                .frame(t)
                .unwrap()
                .iter()
                .filter(|o| o.what.starts_with("AutonomousPosition"))
                .count();
        }
        assert_eq!(sends, 1, "one initial report, then silence while still");
    }

    #[test]
    fn a_server_movement_that_is_ours_is_an_echo_and_a_foreign_one_takes_control() {
        use ac_proto::movement::{MovementBody, MovementPayload};
        let mut d = driver();
        let ev = |ts: u16, autonomous: bool| MovementEvent {
            gid: 0x5000_0001,
            instance_ts: 9,
            movement_ts: ts,
            server_control_ts: 6,
            autonomous,
            position: None,
            payload: MovementPayload {
                movement_type: 0,
                flags: 0,
                style_index: 0x3D,
                body: MovementBody::TurnToHeading {
                    params: ac_proto::movement::MovementParametersWire {
                        bitfield: 0,
                        distance_to_object: 0.0,
                        min_distance: 0.0,
                        fail_distance: 0.0,
                        speed: 1.0,
                        walk_run_threshhold: 15.0,
                        desired_heading: 0.0,
                    },
                },
            },
        };
        // Item PCRE2 — §3.9 PRECISION (A·R498): the ctor's `controlled_by_server` is 1, and an
        // echo writes nothing to it.
        assert!(d.controlled_by_server());
        assert_eq!(d.on_server_movement(&ev(10, true)), ServerReaction::OwnEcho);
        assert!(d.controlled_by_server());
        // Older than the stored movement stamp: the §3.10 gate drops it.
        assert_eq!(d.on_server_movement(&ev(9, true)), ServerReaction::Stale);
        assert_eq!(
            d.on_server_movement(&ev(11, false)),
            ServerReaction::ServerControl
        );
        assert!(d.controlled_by_server());
        assert!(!d.sim.obj.last_move_was_autonomous);
        // Taking control back is a key press's `TakeControlFromServer` (§3.8.4, §3.9; item
        // JUMP1): the raw apply alone takes nothing back, the take-back writes +0xCC := 1.
        d.set_raw_state(walking()).unwrap();
        assert!(d.controlled_by_server());
        assert!(d.take_control_from_server(false).unwrap());
        assert!(!d.controlled_by_server());
        assert!(d.sim.obj.last_move_was_autonomous);
    }

    /// **Board defect 28(a)**, and item OUTB1. `LoseControlToServer` sends NOTHING (§3.9's
    /// A·R323 CONTRADICTION, §3.9.3 CLIENT 4), and the position stream keeps running
    /// afterwards — its gate is `autonomy_level`, not who is steering. This driver once
    /// went silent for the rest of the session on a takeover, which is why a server that
    /// queued a pickup behind an approach never saw the character arrive.
    #[test]
    fn a_server_takeover_sends_nothing_and_does_not_silence_the_stream() {
        use ac_proto::movement::{MovementBody, MovementPayload};
        let mut d = driver();
        // Settle past the first in-world report so the run is about the takeover.
        let mut t = 100.0;
        while t < 103.0 {
            t += 1.0 / 60.0;
            d.frame(t).unwrap();
        }
        let ev = MovementEvent {
            gid: 0x5000_0001,
            instance_ts: 9,
            movement_ts: 40,
            server_control_ts: 6,
            autonomous: false,
            position: None,
            payload: MovementPayload {
                movement_type: 6,
                flags: 0,
                style_index: 0x3D,
                body: MovementBody::MoveToObject {
                    target_gid: 0x8000_8F05,
                    target: PositionOrigin {
                        objcell_id: 0xA9B4_0019,
                        origin: [110.0, 4.0, 94.005],
                    },
                    params: ac_proto::movement::MovementParametersWire {
                        bitfield: 0x1EE0F,
                        distance_to_object: 0.6,
                        min_distance: 0.0,
                        fail_distance: f32::MAX,
                        speed: 1.0,
                        walk_run_threshhold: 15.0,
                        desired_heading: 0.0,
                    },
                    my_run_rate: 1.0,
                },
            },
        };
        assert_eq!(d.on_server_movement(&ev), ServerReaction::ServerControl);
        // No report of its own: the character has not moved yet, so no
        // `ShouldSendPositionEvent` arm fires, and the takeover sends nothing.
        t += 1.0 / 60.0;
        let owed: Vec<String> = d.frame(t).unwrap().into_iter().map(|o| o.what).collect();
        assert!(
            owed.is_empty(),
            "LoseControlToServer sends nothing: {owed:?}"
        );
        // …and the stream keeps running while the server drives: walking the
        // approach reports again, which is what tells the server we arrived.
        let mut later = 0usize;
        while t < 110.0 {
            t += 1.0 / 60.0;
            later += d
                .frame(t)
                .unwrap()
                .iter()
                .filter(|o| o.what.starts_with("AutonomousPosition"))
                .count();
        }
        assert!(d.controlled_by_server(), "still server-driven");
        assert!(
            later > 0,
            "the position stream must survive a server takeover (defect 28(a))"
        );
    }

    /// Board defect 70. Two things, and the second is the one that could silently be
    /// wrong: a type-8 payload must actually turn the character, and it must turn to
    /// the payload's **own** `desired_heading`, not the one inside its
    /// `MovementParameters`. The corpus says the params slot is 0.0 in all 13,489
    /// type-8 payloads (`cargo xtask parity phys-move` asserts it), so a client that
    /// read the wrong field would face north on every `UseWithTarget` and look, from a
    /// console, exactly like a client that worked.
    #[test]
    fn a_turn_to_object_turns_to_the_bodys_heading_not_the_parameters_one() {
        use ac_proto::movement::{MovementBody, MovementPayload};
        let turn = |body_heading: f32, params_heading: f32| MovementEvent {
            gid: 0x5000_0001,
            instance_ts: 9,
            movement_ts: 40,
            server_control_ts: 6,
            autonomous: false,
            position: None,
            payload: MovementPayload {
                movement_type: 8,
                flags: 0,
                style_index: 0x3D,
                body: MovementBody::TurnToObject {
                    target_gid: 0x8000_8F05,
                    desired_heading: body_heading,
                    params: MovementParametersWire {
                        bitfield: 0x1EE0F,
                        distance_to_object: 0.6,
                        min_distance: 0.0,
                        fail_distance: f32::MAX,
                        speed: 1.0,
                        walk_run_threshhold: 15.0,
                        desired_heading: params_heading,
                    },
                },
            },
        };

        // The wire pair the ace-vanilla trace and the corpus both show: a real bearing
        // in the body, a zero in the params. Reading the params would face north.
        let mut d = driver();
        assert_eq!(
            d.on_server_movement(&turn(90.0, 0.0)),
            ServerReaction::ServerControl
        );
        assert_eq!(d.take_apply_error(), None, "the sim refused the turn");
        assert_eq!(
            d.last_moveto_target(),
            Some(0x8000_8F05),
            "the gid is recorded"
        );
        let mut t = 100.0;
        while t < 104.0 {
            t += 1.0 / 60.0;
            d.frame(t).unwrap();
        }
        let got = d.position().frame.heading();
        assert!(
            (got - 90.0).abs() < 1.0,
            "turned to {got}, not the body's 90 (params carried 0)"
        );

        // And the negative that pins it: the same payload with the two fields swapped
        // must turn the OTHER way, or this test is measuring a coincidence.
        let mut d = driver();
        d.on_server_movement(&turn(0.0, 90.0));
        let mut t = 100.0;
        while t < 104.0 {
            t += 1.0 / 60.0;
            d.frame(t).unwrap();
        }
        let got = d.position().frame.heading();
        assert!(
            (got - 0.0).abs() < 1.0 || (got - 360.0).abs() < 1.0,
            "turned to {got}, not the body's 0 — the params heading is being read"
        );
    }

    /// Run 4's payload: `TurnToObject` with `desired_heading 0.0` and the door
    /// at bearing ~318°. With the target resolved the body faces the door; the
    /// unknown-gid path still takes the payload heading.
    #[test]
    fn a_turn_to_a_known_object_faces_the_object_not_the_payload_heading() {
        use ac_proto::movement::{MovementBody, MovementParametersWire, MovementPayload};
        let turn = |body_heading: f32| MovementEvent {
            gid: 0x5000_0001,
            instance_ts: 9,
            movement_ts: 40,
            server_control_ts: 6,
            autonomous: false,
            position: None,
            payload: MovementPayload {
                movement_type: 8,
                flags: 0,
                style_index: 0x3D,
                body: MovementBody::TurnToObject {
                    target_gid: 0x7a9b_401f,
                    desired_heading: body_heading,
                    params: MovementParametersWire {
                        bitfield: 0x1EE0F,
                        distance_to_object: 0.6,
                        min_distance: 0.0,
                        fail_distance: f32::MAX,
                        speed: 1.0,
                        walk_run_threshhold: 15.0,
                        desired_heading: 0.0,
                    },
                },
            },
        };
        let mut d = driver();
        let me = d.sim.obj.position;
        // A target to the north-west: bearing 315.
        let target = Position::new(
            me.objcell,
            ac_types::frame::Frame::from_origin(me.frame.origin + Vec3::new(-1.0, 1.0, 0.0)),
        );
        assert_eq!(
            d.on_server_movement_toward(
                &turn(0.0),
                Some(MoveTarget {
                    position: target,
                    radius: 0.0,
                    height: 0.0,
                }),
            ),
            ServerReaction::ServerControl
        );
        assert_eq!(d.take_apply_error(), None);
        assert!(
            (d.last_turn_to_object().unwrap().1 - 315.0).abs() < 0.01,
            "the recorded heading is the bearing to the target"
        );
        let mut t = 100.0;
        while t < 104.0 {
            t += 1.0 / 60.0;
            d.frame(t).unwrap();
        }
        let got = d.position().frame.heading();
        assert!((got - 315.0).abs() < 1.0, "turned to {got}, not 315");

        // The same payload with NO target resolved: the fallback, north.
        let mut d = driver();
        d.on_server_movement_toward(&turn(0.0), None);
        let mut t = 100.0;
        while t < 104.0 {
            t += 1.0 / 60.0;
            d.frame(t).unwrap();
        }
        let got = d.position().frame.heading();
        assert!(
            (got - 0.0).abs() < 1.0 || (got - 360.0).abs() < 1.0,
            "turned to {got}, not the payload's 0"
        );
    }

    #[test]
    fn a_player_position_takes_its_arm_by_stamp_never_by_distance() {
        // Item SY1 — §3.11.2 (j) LOCAL 3. Create stamps: position 1, teleport 5, force 7.
        let mut d = driver();
        let pack = |x: f32, pos: u16, tele: u16, force: u16| PositionPack {
            flags: 0,
            objcell_id: 0xA9B4_0019,
            origin: [x, 4.0, 94.005],
            quat: [1.0, 0.0, 0.0, 0.0],
            velocity: None,
            placement_id: None,
            has_contact: true,
            instance_ts: 1,
            position_ts: pos,
            teleport_ts: tele,
            force_position_ts: force,
        };
        // 30 m from the body, a newer position stamp only: the ordinary arm (leash only).
        assert_eq!(
            d.on_server_position(&pack(120.0, 2, 5, 7)),
            ServerReaction::PositionOrdinary
        );
        assert_eq!(
            d.on_server_position(&pack(120.0, 2, 5, 7)),
            ServerReaction::Stale
        );
        assert_eq!(
            d.on_server_position(&pack(120.0, 3, 6, 7)),
            ServerReaction::PositionTeleport
        );
        assert_eq!(
            d.on_server_position(&pack(90.1, 3, 6, 8)),
            ServerReaction::PositionBlip
        );
        assert!(
            !d.blip_snaps(),
            "0.1 m is inside the 100 m outdoor blip distance"
        );
        assert_eq!(
            d.on_server_position(&pack(90.1, 4, 5, 9)),
            ServerReaction::Stale
        );
    }
}

//! The combat state machine — the §3.9.7 attack gate, the stance, the bar, and the
//! reflection of the ten inbound outcome events.
//!
//! Everything here is `specs/net/messages-outbound.md` §3.9 and
//! `specs/net/messages-inbound.md` §3.9. It owns **no clock and no world**: the caller
//! passes `now`, says whether the player is in a ready position, and supplies the
//! target. That keeps the model pure and testable, and it is the same shape
//! `ac-inventory` uses for the `CSetup` holding location it cannot resolve.

use std::collections::BTreeSet;

use ac_proto::combat::{CombatAction, USE_POWER_BAR_LEVEL};
use ac_proto::combatevents::{CombatEvent, CombatEventMessage};
use ac_proto::wire::PString;
use ac_types::ObjectId;

use crate::enums::{
    power_bar_level, severity, AttackConditions, AttackHeight, BodyPart, CombatMode, DamageType,
    PowerBarMode, PowerBarNotice, Severity, DUAL_WIELD_COMBAT_STYLE,
};

/// What [`CombatModel::end_attack_request`] did with the player's intent.
#[derive(Debug, Clone, PartialEq)]
pub enum AttackRequest {
    /// Send this. The gate is now armed and no second attack goes out until
    /// `0x01A7 AttackDone` arrives.
    Send(CombatAction),
    /// **The gate deferred it** (§3.9.7). Unlike §3.8.10's inventory gate, which
    /// refuses with a message, this one remembers: `HandleAttackDoneEvent` replays
    /// exactly this one attack. A client that drops it loses the player's input; one
    /// that sends anyway is pipelining, which retail does not do.
    Deferred,
    /// `PlayerInReadyPosition` was false — the client prints and sends nothing.
    NotReady,
    /// `GetAttackTarget` / `ObjectIsAttackable` yielded nothing: *"You must select a
    /// valid combat target before attacking"*, and **no message**. `target` is never
    /// 0 on the wire because of this branch.
    NoTarget,
    /// `UseTime`'s leave-the-ready-position arm (§6.11.6.7 item 6): send `0x01B7`.
    Cancel,
}

/// What [`CombatModel::set_combat_mode`] did (§3.9.4).
#[derive(Debug, Clone, PartialEq)]
pub enum ModeRequest {
    Send(CombatAction),
    /// The requested mode already equals `combatMode`: the client returns immediately
    /// and **sends nothing**.
    NoOp,
    /// `PlayerInReadyPosition` was false: the request is stored in `pendingCombatMode`
    /// and sent by a later `UseTime` tick. See [`CombatModel::use_time`].
    Deferred,
    /// `notify == false` — the path that applies a mode the *server* dictated. State
    /// and UI move; nothing goes on the wire. A client that sends unconditionally
    /// echoes the server's own stance changes back at it.
    AppliedWithoutSending,
}

/// One notification event, decoded into what the client renders (§3.9.7).
#[derive(Debug, Clone, PartialEq)]
pub struct HitReport {
    /// The **other** party: the defender for your swing, the attacker for the incoming
    /// one.
    pub other: PString,
    pub damage_type: DamageType,
    /// The fraction of the defender's **maximum** health this removed.
    pub percent: f64,
    /// The absolute points. **Can be zero on a hit** — 33,970 captured, 1,162 of them
    /// also critical. A zero-damage hit is not a miss; a miss is a different opcode.
    pub damage: u32,
    /// `0x01B2` only — the one field that separates the two notifications.
    pub body_part: Option<BodyPart>,
    pub critical: bool,
    pub conditions: AttackConditions,
    /// The verb band, or `None` for a negative `percent`.
    pub severity: Option<Severity>,
}

/// What one inbound combat event meant, and anything it makes the client send.
#[derive(Debug, Clone, PartialEq)]
pub enum Reflection {
    /// `0x01B8` — the server began **a** swing. Arms both flags. It arrives *after*
    /// `AttackDone` and announces the **next** auto-repeat swing, so a client that
    /// waits for it before expecting outcomes stalls one swing behind forever.
    SwingArmed,
    /// `0x01A7` — the swing is over. Clears both flags, releases the inventory
    /// interlock, and replays the one deferred attack.
    SwingDone {
        error: u32,
        /// The attack the gate deferred, now replayed (§3.9.7).
        replay: Option<CombatAction>,
        /// A non-zero `error` while auto-repeating aborts the automatic attack, which
        /// **sends `0x01B7 CancelAttack`** (§3.9.3 point 4).
        cancel: Option<CombatAction>,
    },
    /// `0x01B1` — you hit.
    YouHit(Box<HitReport>),
    /// `0x01B2` — you were hit. Your health arrives separately, as an M5
    /// `Attribute_2nd` vital update; **nothing here moves it** (§3.9.5).
    YouWereHit(Box<HitReport>),
    /// `0x01B3` — you missed; the named defender evaded.
    YouMissed { defender: PString },
    /// `0x01B4` — you evaded. `retarget` is the side effect no other notification has:
    /// in an attacking stance with auto-target on and nothing selected, the handler
    /// calls `AutoTarget`, so dodging silently changes what the next attack hits.
    YouEvaded { attacker: PString, retarget: bool },
    /// `0x01AD` — you killed something.
    YouKilled { message: PString },
    /// `0x01AC` — you died. Which of the folded pair means this is settled by the
    /// **wire**, not the binary (§3.9.6).
    YouDied { message: PString },
    /// `0x019E` — a player died, broadcast to everyone nearby. `killer` is `None` for
    /// an environmental death (155 of 4,061). The client suppresses its own chat line
    /// when the local player is either id — it has already had the second-person form.
    PlayerDeath {
        victim: ObjectId,
        killer: Option<ObjectId>,
        suppress_chat: bool,
    },
    /// `0x01C0` — a subscribed target's health **fraction**. Not a quality write.
    TargetHealth {
        object: ObjectId,
        health: f32,
        /// Does this answer *our* `QueryHealth` subscription?
        subscribed: bool,
    },
}

/// The counters the corpus check and a live run both read (§6G `[C]`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoopStats {
    /// Attacks this client sent (`ExecuteAttack` arming the gate).
    pub attacks_sent: u64,
    /// Attacks the gate deferred rather than sending.
    pub attacks_deferred: u64,
    /// Deferred attacks replayed by `AttackDone`.
    pub attacks_replayed: u64,
    /// `0x01B8` received.
    pub commence: u64,
    /// `0x01B8` that arrived while `attackInProgress` was still set — 111 in the whole
    /// retail partition.
    pub commence_while_armed: u64,
    /// `0x01A7` received.
    pub done: u64,
    /// `0x01A7` that closed a cycle something had armed.
    pub cycles_closed: u64,
    /// `0x01A7` that found nothing armed — a capture that starts mid-fight.
    pub done_without_arm: u64,
    /// `0x01A7` with a non-zero `error`.
    pub done_with_error: u64,
    pub hits_dealt: u64,
    pub hits_taken: u64,
    pub misses: u64,
    pub evasions: u64,
    pub kills: u64,
    pub deaths: u64,
    pub player_deaths: u64,
    pub health_updates: u64,
    /// `0x01B2` followed by an `Attribute_2nd` vital update before the next one
    /// (§3.9.5's 97.0 %).
    pub defended_then_vital: u64,
    /// `0x01B1` followed by a `0x01C0` before the next one (§3.9.5's 54.0 %).
    pub attacked_then_health: u64,
}

/// The client's combat state: the gate, the stance, the bar, and what the server has
/// said about the last swing.
#[derive(Debug, Clone)]
pub struct CombatModel {
    player: Option<ObjectId>,
    combat_mode: CombatMode,
    pending_combat_mode: Option<CombatMode>,
    requested_attack_height: AttackHeight,

    // --- §3.9.7's gate ------------------------------------------------------------
    /// `attackServerResponsePending` — set by our own send *and* by `0x01B8`, cleared
    /// only by `0x01A7`. **There is no timeout.**
    attack_server_response_pending: bool,
    /// `ACCWeenieObject::attackInProgress` — the global with exactly three references
    /// in the whole image: stored 1 by the `0x01B8` handler, stored 0 by the `0x01A7`
    /// handler, and **read by the inventory send gate** (§3.9.4 inbound). Two combat
    /// events, and nothing else, decide whether an item action may be sent.
    attack_in_progress: bool,
    /// The UI busy counter `0x01B8` increments and `0x01A7` decrements.
    ui_busy: u32,
    /// `attackWhenResponseReceived` + `_Power` — the one attack the gate remembers.
    deferred: Option<(ObjectId, AttackHeight, f32)>,
    /// `repeatAttacking` (`+0x44`, `ui/panels.md` §6.11.6.7 item 2): set in exactly one
    /// place — `ExecuteAttack`, right after a send, when the option is on.
    auto_repeat: bool,
    /// PlayerOption `AutoRepeatAttack` (`options_` bit 1, §6.11.6.7 item 1).
    repeat_option: bool,
    /// `currentBuildIsAutomatic` (`+0x45`): the build `AttackDone` started to refill the
    /// meter between server-driven swings; `UseTime` stops it without sending.
    build_is_automatic: bool,
    /// Meter notices raised off the frame's own path (an abort's hidden meter), for the
    /// caller to drain ([`CombatModel::take_notices`]).
    notices: Vec<PowerBarNotice>,

    // --- §3.9.3.1's request machine (`messages-outbound.md`, A·R268) ---------------
    /// `attackRequestInProgress` (`+0x3E`): a height press started a request its release
    /// has not ended.
    request_in_progress: bool,
    /// `requestedAttackPower` (`+0x40`): 1.0 at the start, the release's power after.
    requested_attack_power: f32,
    /// `m_rUIRequestedPower` (`+0x4C`) — the classic slider, `Begin`'s seed 0.5.
    ui_power: f32,
    /// PlayerOption `AdvancedCombatUI`: the release sends the raw bar at once.
    advanced_ui: bool,
    /// A classic release came before the bar reached the slider: `UseTime` fires the
    /// attack when it gets there (§3.9.3.1 item 5, "released early").
    awaiting_auto_release: bool,

    // --- the bar (§3.9.3) ---------------------------------------------------------
    build_start: Option<f64>,
    /// `m_rUIRequestedPower`, the classic UI's slider in sixths. `None` is the
    /// advanced UI, where the sent value is the raw bar level.
    ui_requested_power: Option<f32>,
    /// The player's physics style is `DualWieldCombat`, so the bar fills in 0.8 s.
    dual_wield: bool,
    /// `ClientCombatSystem::powerBarMode` — which bar the build is for (§6.11.1).
    power_bar_mode: PowerBarMode,
    /// `ClientCombatSystem::jump_pending` (`physics/movement.md` §3.7.3): set by
    /// `CommenceJump`, cleared by `FinishJump`; a repeat key-down while set is
    /// swallowed.
    jump_pending: bool,
    /// **Sabotage knob — never set by production.** The pre-JH2 client's charge:
    /// `seconds held / 1.0` with no stance test (the 0.8 s dual-wield period
    /// unread) and NO power-bar notices (no bar was ever shown). `parity
    /// jump-charge` sets it to prove its rows fail by name.
    pub sabotage_pre_jh2_charge: bool,

    // --- selection and the health subscription (§3.9.6) ---------------------------
    selected: Option<ObjectId>,
    auto_target: bool,
    health_subscription: Option<ObjectId>,
    /// The last `0x01C0`: which object, and its fraction in `[0, 1]`.
    target_health: Option<(ObjectId, f32)>,
    /// Set by `0x01B4` when the handler would call `AutoTarget`. The model has no
    /// world, so the *caller* picks; this says it must.
    retarget_requested: bool,

    // --- the outcome surface ------------------------------------------------------
    /// Objects a death notice has named. **A mark, not a deletion** — removing the
    /// object is `0xF747`/`0x0024`, `ac-inventory`'s job.
    dead: BTreeSet<ObjectId>,
    awaiting_vital_update: bool,
    awaiting_target_health: bool,
    stats: LoopStats,
}

impl Default for CombatModel {
    fn default() -> CombatModel {
        CombatModel::new(None)
    }
}

impl CombatModel {
    pub fn new(player: Option<ObjectId>) -> CombatModel {
        CombatModel {
            player,
            // The client starts sheathed; `0x0053` is what changes it.
            combat_mode: CombatMode::NonCombat,
            pending_combat_mode: None,
            // §3.9.2: the *last* height set is what every attack carries;
            // `ClientCombatSystem::Begin` seeds MEDIUM (§3.9.3.1 item 5, item CB2).
            requested_attack_height: AttackHeight::Medium,
            attack_server_response_pending: false,
            attack_in_progress: false,
            ui_busy: 0,
            deferred: None,
            auto_repeat: false,
            repeat_option: false,
            build_is_automatic: false,
            notices: Vec::new(),
            request_in_progress: false,
            requested_attack_power: 1.0,
            ui_power: 0.5,
            advanced_ui: false,
            awaiting_auto_release: false,
            build_start: None,
            ui_requested_power: None,
            dual_wield: false,
            power_bar_mode: PowerBarMode::Undef,
            jump_pending: false,
            sabotage_pre_jh2_charge: false,
            selected: None,
            auto_target: true,
            health_subscription: None,
            target_health: None,
            retarget_requested: false,
            dead: BTreeSet::new(),
            awaiting_vital_update: false,
            awaiting_target_health: false,
            stats: LoopStats::default(),
        }
    }

    pub fn set_player(&mut self, player: ObjectId) {
        self.player = Some(player);
    }
    pub fn player(&self) -> Option<ObjectId> {
        self.player
    }
    pub fn stats(&self) -> LoopStats {
        self.stats
    }
    pub fn combat_mode(&self) -> CombatMode {
        self.combat_mode
    }
    pub fn attack_height(&self) -> AttackHeight {
        self.requested_attack_height
    }
    /// `SetRequestedAttackHeight` — three input actions, and the last one set is what
    /// every subsequent attack carries (§3.9.2).
    pub fn set_attack_height(&mut self, h: AttackHeight) {
        self.requested_attack_height = h;
    }
    pub fn set_dual_wield(&mut self, dual_wield: bool) {
        self.dual_wield = dual_wield;
    }
    /// The stance test `GetPowerBarLevel` reads (§3.7.3): the player's INTERPRETED
    /// `current_style` is `DualWieldCombat 0x80000046` ⇒ the 0.8 s period. The
    /// model holds no physics; the caller hands the style in whenever it reads the
    /// level (`acre::jumpbar` does, on every tick of a build).
    pub fn set_style(&mut self, current_style: u32) {
        self.dual_wield = current_style == DUAL_WIELD_COMBAT_STYLE;
    }
    pub fn power_bar_mode(&self) -> PowerBarMode {
        self.power_bar_mode
    }
    pub fn jump_pending(&self) -> bool {
        self.jump_pending
    }
    pub fn build_in_progress(&self) -> bool {
        self.build_start.is_some()
    }
    /// Switch to the classic UI's slider rule: the sent value is the **larger** of the
    /// bar and this level (§3.9.3). `None` restores the advanced UI's raw bar.
    pub fn set_ui_requested_power(&mut self, level: Option<f32>) {
        self.ui_requested_power = level;
    }
    /// PlayerOption `AutoRepeatAttack` (§6.11.6.7 item 1). The loop itself arms only in
    /// `ExecuteAttack` ([`CombatModel::repeating`]).
    pub fn set_auto_repeat(&mut self, on: bool) {
        self.repeat_option = on;
    }
    /// PlayerOption `AutoRepeatAttack`.
    pub fn repeat_option(&self) -> bool {
        self.repeat_option
    }
    /// `repeatAttacking` (`+0x44`) — the loop is running.
    pub fn auto_repeat(&self) -> bool {
        self.auto_repeat
    }
    /// `requestedAttackPower` (`+0x40`).
    pub fn requested_attack_power(&self) -> f32 {
        self.requested_attack_power
    }
    /// The combat meter is up: a combat build (classic or advanced), or `0x01B8`'s frozen
    /// meter.
    pub fn combat_meter_showing(&self) -> bool {
        is_combat_bar(self.power_bar_mode)
    }

    /// The bar a combat build runs on (`net/messages-outbound.md` §3.9.3.1 item 4:
    /// `AttemptStartBuildingAttack` *"picks `PBM_COMBAT` (classic) or `PBM_ADVANCED_COMBAT`"*,
    /// item RC5). [DERIVED — the automatic rebuild of §6.11.6.7 item 4 (d) and the held key's
    /// restart of 4 (e) take the same pick; their own mode is not stated.]
    fn combat_bar(&self) -> PowerBarMode {
        if self.advanced_ui {
            PowerBarMode::AdvancedCombat
        } else {
            PowerBarMode::Combat
        }
    }

    /// A combat build's start (`StartPowerBarBuild` from a combat caller, `panels.md`
    /// §6.11.1): the mode latched, the build clock stamped, then `BeginPowerbar(mode)` and
    /// the meter at 0 — `gmPowerbarUI` returns at once on `PBM_COMBAT` (the classic bar is
    /// `gmCombatUI`'s own meter), so only the advanced build shows the floaty bar.
    fn begin_combat_build(&mut self, now: f64, out: &mut Vec<PowerBarNotice>) {
        let mode = self.combat_bar();
        self.power_bar_mode = mode;
        self.start_power_build(now);
        out.push(PowerBarNotice::Begin(mode));
        out.push(PowerBarNotice::SetLevel(mode, 0.0));
    }
    /// `RepeatAttackInProgress()` (§6.11.6.7 item 6): the option on and (`attackInProgress`
    /// or the combat meter showing).
    pub fn repeat_attack_in_progress(&self) -> bool {
        self.repeat_option && (self.attack_in_progress || self.combat_meter_showing())
    }
    /// The meter notices raised since the last call, in order.
    pub fn take_notices(&mut self) -> Vec<PowerBarNotice> {
        std::mem::take(&mut self.notices)
    }
    pub fn set_auto_target(&mut self, on: bool) {
        self.auto_target = on;
    }
    pub fn selected(&self) -> Option<ObjectId> {
        self.selected
    }
    pub fn health_subscription(&self) -> Option<ObjectId> {
        self.health_subscription
    }
    /// The most recent `0x01C0`: the object and its health **fraction**.
    pub fn target_health(&self) -> Option<(ObjectId, f32)> {
        self.target_health
    }
    pub fn ui_busy(&self) -> u32 {
        self.ui_busy
    }
    /// Has a death notice named this object? A mark, never a deletion.
    pub fn is_dead(&self, id: ObjectId) -> bool {
        self.dead.contains(&id)
    }
    pub fn dead(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.dead.iter().copied()
    }
    /// Did the last `0x01B4` ask the client to pick a new target (§3.9.5)? The caller
    /// with the world does the picking; [`CombatModel::on_selection_changed`] records
    /// the result.
    pub fn retarget_requested(&self) -> bool {
        self.retarget_requested
    }

    // --- the two gate flags, and the interlock ------------------------------------

    /// `attackServerResponsePending` — while it is set, a second attack is deferred.
    pub fn attack_pending(&self) -> bool {
        self.attack_server_response_pending
    }
    /// `ACCWeenieObject::attackInProgress`.
    pub fn attack_in_progress(&self) -> bool {
        self.attack_in_progress
    }
    /// **The interlock** (inbound §3.9.4): `IsPlayerReadyToMakeInventoryRequest` reads
    /// `attackInProgress`, so an outstanding attack blocks every `CM_Inventory` send —
    /// *"You cannot move or use an item while attacking"*. A client that never
    /// processes `0x01A7` stops being able to pick anything up.
    pub fn may_send_inventory_action(&self) -> bool {
        !self.attack_in_progress
    }

    // --- the bar (§3.9.3) ---------------------------------------------------------

    /// `StartPowerBarBuild` / `AttemptStartBuildingAttack`: stamps `buildStartTime
    /// = Timer::cur_time` and raises `buildInProgress` (§3.7.3). The caller's `now`
    /// is the frame's one clock read — the wall clock, not a fixed step.
    pub fn start_power_build(&mut self, now: f64) {
        self.build_start = Some(now);
    }

    // --- the jump's build (`physics/movement.md` §3.7.3) --------------------------

    /// `ClientCombatSystem::CommenceJump`'s bar half, AFTER the caller's
    /// `charge_jump` succeeded (the charge gate is the motion interpolator's) and
    /// its `Event_CancelAttack` ([`CombatModel::on_movement_interrupt`]). In §3.7.3's
    /// order: `SetPowerbarLevel(<old mode>, 0.0)`; set `jump_pending`; `powerBarMode =
    /// PBM_JUMP`; `BeginPowerbar(PBM_JUMP)`; `StartPowerBarBuild` (the stamp, plus one
    /// more `SetPowerbarLevel(PBM_JUMP, 0.0)`). The notices come back in send order.
    ///
    /// *"`CommenceJump` with `jump_pending` already set does nothing"* — the caller
    /// tests [`CombatModel::jump_pending`] first; this body assumes it did.
    pub fn commence_jump(&mut self, now: f64) -> Vec<PowerBarNotice> {
        let old = self.power_bar_mode;
        self.jump_pending = true;
        self.power_bar_mode = PowerBarMode::Jump;
        self.start_power_build(now);
        if self.sabotage_pre_jh2_charge {
            return Vec::new();
        }
        vec![
            PowerBarNotice::SetLevel(old, 0.0),
            PowerBarNotice::Begin(PowerBarMode::Jump),
            PowerBarNotice::SetLevel(PowerBarMode::Jump, 0.0),
        ]
    }

    /// `ClientCombatSystem::UseTime`'s `PBM_JUMP` arm (§3.7.3): *"exactly one
    /// thing: `SetPowerBarLevel(level)` → `SendNotice_SetPowerbarLevel(PBM_JUMP,
    /// level)`"* — once per tick while the build is in progress. No arm ends the
    /// jump build or auto-releases it: holding past full does nothing.
    pub fn use_time_jump(&self, now: f64) -> Option<PowerBarNotice> {
        (self.power_bar_mode == PowerBarMode::Jump
            && self.build_start.is_some()
            && !self.sabotage_pre_jh2_charge)
            .then(|| PowerBarNotice::SetLevel(PowerBarMode::Jump, self.power_bar_level(now)))
    }

    /// `ClientCombatSystem::FinishJump` (§3.7.3) — *"the cleanup, not a cancel of
    /// its own"*: clears `buildInProgress`, zeroes `buildStartTime`, sends
    /// `FinishPowerbar(mode)` (for `PBM_COMBAT`, `SetPowerbarLevel(PBM_COMBAT, 0.0)`
    /// instead), sets `powerBarMode = PBM_UNDEF`, clears `jump_pending`. The
    /// motion interpolator's `standing_longjump` is the caller's to clear. `DoJump`
    /// runs this on both arms; `LoseKeyboardFocus` and the Escape ladder are its
    /// only other callers, and a cancel sends no `Jump`.
    pub fn finish_jump(&mut self) -> Vec<PowerBarNotice> {
        self.build_start = None;
        let mode = self.power_bar_mode;
        let notice = if mode == PowerBarMode::Combat {
            PowerBarNotice::SetLevel(PowerBarMode::Combat, 0.0)
        } else {
            PowerBarNotice::Finish(mode)
        };
        self.power_bar_mode = PowerBarMode::Undef;
        self.jump_pending = false;
        if self.sabotage_pre_jh2_charge {
            return Vec::new();
        }
        vec![notice]
    }
    /// `GetPowerBarLevel` — `clamp((now − buildStart) / T, 0, 1)`, `T` selected by the
    /// dual-wield stance. Zero when no build has started.
    pub fn power_bar_level(&self, now: f64) -> f32 {
        match self.build_start {
            None => 0.0,
            Some(start) => {
                power_bar_level(now, start, self.dual_wield && !self.sabotage_pre_jh2_charge)
            }
        }
    }
    /// What `EndAttackRequest` would actually send: the bar, or — in the classic UI —
    /// the larger of the bar and the slider.
    fn resolve_power(&self, requested: f32, now: f64) -> f32 {
        if requested.to_bits() != USE_POWER_BAR_LEVEL.to_bits() {
            return requested;
        }
        let bar = self.power_bar_level(now);
        match self.ui_requested_power {
            Some(slider) => bar.max(slider),
            None => bar,
        }
    }

    // --- sending (outbound §3.9) --------------------------------------------------

    /// `EndAttackRequest` — the player asked to attack.
    ///
    /// `power` may be [`USE_POWER_BAR_LEVEL`], which is what the input handler always
    /// passes: it means *"read the bar"* and is resolved here so the **sentinel never
    /// reaches the wire**.
    pub fn end_attack_request(
        &mut self,
        target: Option<ObjectId>,
        power: f32,
        now: f64,
        ready: bool,
    ) -> AttackRequest {
        // `ExecuteAttack` calls `PlayerInReadyPosition` first and prints instead of
        // sending when it fails.
        if !ready {
            return AttackRequest::NotReady;
        }
        let Some(target) = target.filter(|t| t.raw() != 0) else {
            return AttackRequest::NoTarget;
        };
        let power = self.resolve_power(power, now);
        let height = self.requested_attack_height;
        if self.attack_server_response_pending {
            // §3.9.7: it *queues*, it does not refuse — and it keeps exactly one.
            self.deferred = Some((target, height, power));
            self.stats.attacks_deferred += 1;
            return AttackRequest::Deferred;
        }
        AttackRequest::Send(self.arm_and_build(target, height, power))
    }

    /// Build the attack for the current stance and arm the gate on the send, which is
    /// what `ExecuteAttack` does — the swing the player asked for needs no server
    /// permission (§3.9.2 inbound).
    fn arm_and_build(
        &mut self,
        target: ObjectId,
        height: AttackHeight,
        power: f32,
    ) -> CombatAction {
        self.attack_server_response_pending = true;
        self.stats.attacks_sent += 1;
        // §6.11.6.7 item 2: `repeatAttacking`'s one setter, after the send, option on.
        if self.repeat_option {
            self.auto_repeat = true;
        }
        CombatAction::attack(
            self.combat_mode == CombatMode::Missile,
            target,
            height.to_wire(),
            power,
        )
    }

    /// Record that an attack **was** sent, as a capture shows, without re-running the
    /// gate that decided to send it.
    ///
    /// This is the replay hook `messages-inbound.md` §6G `[C]` needs: over the corpus
    /// the decision is already made and on the wire, so what is being tested is the
    /// *loop* — an outbound `0x0008`/`0x000A` arms the gate, `0x01B8` arms
    /// `attackInProgress`, `0x01A7` clears both. A live client calls
    /// [`CombatModel::end_attack_request`] instead and never this.
    pub fn note_attack_sent(&mut self) {
        self.attack_server_response_pending = true;
        self.stats.attacks_sent += 1;
    }

    // --- §3.9.3.1: the height keys, the power keys, the release (item CB2) ----------

    /// `m_rUIRequestedPower` — the classic slider.
    pub fn ui_power(&self) -> f32 {
        self.ui_power
    }
    /// `gmCombatUI`'s element message 10 (`ui/panels.md` §6.11.5 item 6): `dwParam1 ×
    /// 0.001`, clamped to [0, 1]. No notice.
    pub fn set_ui_power_from_slider(&mut self, param: u32) {
        self.ui_power = (param as f32 * 0.001).clamp(0.0, 1.0);
    }
    /// PlayerOption `AdvancedCombatUI` (§3.9.3).
    pub fn set_advanced_ui(&mut self, on: bool) {
        self.advanced_ui = on;
    }
    pub fn request_in_progress(&self) -> bool {
        self.request_in_progress
    }

    /// The power keys (§3.9.3.1 item 3): `n = ftol((p + 1/12) × 6)`, then `p' = Clamp((n ∓
    /// 1) / 6, 0, 1)` — the `.rdata` floats, `_ftol2` truncating. Stores and returns `p'`
    /// (the `DesiredAttackPowerChanged` notice's value). No attack starts.
    pub fn power_step(&mut self, up: bool) -> f32 {
        let twelfth = f32::from_bits(0x3DAA_AAAB);
        let sixth = f32::from_bits(0x3E2A_AAAB);
        let n = ((f64::from(self.ui_power) + f64::from(twelfth)) * 6.0) as i32;
        let m = if up { n + 1 } else { n - 1 };
        self.ui_power = ((f64::from(m) * f64::from(sixth)) as f32).clamp(0.0, 1.0);
        self.ui_power
    }

    /// `SetRequestedAttackHeight(h)` (§3.9.3.1 item 4): store `h`, then `StartAttackRequest`
    /// unless `h` was already the height AND a request is in progress. `attackable` is the
    /// caller's classic-mode target test. Returns the power-bar notices of the build it
    /// started, or `None` for the no-target line.
    pub fn set_requested_attack_height(
        &mut self,
        h: AttackHeight,
        attackable: bool,
        ready: bool,
        now: f64,
    ) -> Option<Vec<PowerBarNotice>> {
        let same = self.is_same_request(h);
        self.requested_attack_height = h;
        if same {
            return Some(Vec::new());
        }
        self.start_attack_request(attackable, ready, now)
    }

    /// `SetRequestedAttackHeight`'s "already the height AND a request in progress" test —
    /// the one case that reaches no `StartAttackRequest`. Asked by the UI before the call:
    /// a request that STARTS stops the player (`MaybeStopCompletely`, `physics/movement.md`
    /// §3.9.1 (e) #5), which is the command interpreter's, not this model's.
    pub fn is_same_request(&self, h: AttackHeight) -> bool {
        h == self.requested_attack_height && self.request_in_progress
    }

    /// `StartAttackRequest` (§3.9.3.1 item 4): classic mode with no attackable target →
    /// the line; else in progress, power 1.0, `currentBuildIsAutomatic` cleared, and
    /// `AttemptStartBuildingAttack` — ready and nothing building → `PBM_COMBAT`, the meter
    /// at 0, the build clock started. (Of the two `cmdinterp` virtual calls, A·R323 names
    /// `MaybeStopCompletely` — the UI's, `physics/movement.md` §3.9.1 (e) #5; the other
    /// stays the spec's UNKNOWN.)
    fn start_attack_request(
        &mut self,
        attackable: bool,
        ready: bool,
        now: f64,
    ) -> Option<Vec<PowerBarNotice>> {
        if !self.advanced_ui && !attackable {
            return None;
        }
        self.request_in_progress = true;
        self.requested_attack_power = 1.0;
        self.awaiting_auto_release = false;
        let mut out = Vec::new();
        if ready && self.build_start.is_none() {
            self.begin_combat_build(now, &mut out);
        }
        Some(out)
    }

    /// `ExecuteAttack(h, true)`: the ready test, the target, the send at
    /// `requestedAttackPower` — `attackServerResponsePending` set, not tested.
    fn execute_attack(&mut self, target: Option<ObjectId>, ready: bool) -> AttackRequest {
        if !ready {
            return AttackRequest::NotReady;
        }
        let Some(target) = target.filter(|t| t.raw() != 0) else {
            return AttackRequest::NoTarget;
        };
        let (h, p) = (self.requested_attack_height, self.requested_attack_power);
        AttackRequest::Send(self.arm_and_build(target, h, p))
    }

    /// The build ends at a send: the meter back to 0 (§6.11.5 item 8 step 3).
    /// `HidePowerBar`'s notice (§6.11.1): `FinishPowerbar(mode)`, except `PBM_COMBAT`, which
    /// sends `SetPowerbarLevel(PBM_COMBAT, 0.0)` instead — `FinishJump`'s rule (item RC5).
    fn end_combat_build(&mut self) -> PowerBarNotice {
        let mode = self.power_bar_mode;
        self.build_start = None;
        self.power_bar_mode = PowerBarMode::Undef;
        self.awaiting_auto_release = false;
        if mode == PowerBarMode::AdvancedCombat {
            PowerBarNotice::Finish(mode)
        } else {
            PowerBarNotice::SetLevel(PowerBarMode::Combat, 0.0)
        }
    }

    /// `EndAttackRequest(h, USE_POWER_BAR_LEVEL)` — the height key's release (§3.9.3.1
    /// items 5–6). A no-op unless a request is in progress. Classic: the power is
    /// max(L, U); advanced: L. A pending response defers it. Otherwise it sends only if
    /// advanced, or L ≥ U, or auto-repeat is running — and, classic, a power above U
    /// sends AGAIN at U. Released early: nothing now, `use_time_combat` fires at U.
    ///
    /// `power` is `EndAttackRequest`'s: [`USE_POWER_BAR_LEVEL`] reads the bar as above (what the
    /// input handler always passes); any other value is used as given (§3.9.3.1 item 5).
    pub fn release_attack_request(
        &mut self,
        target: Option<ObjectId>,
        power: f32,
        ready: bool,
        now: f64,
    ) -> (Vec<AttackRequest>, Vec<PowerBarNotice>) {
        if !self.request_in_progress {
            return (Vec::new(), Vec::new());
        }
        self.request_in_progress = false;
        let (l, u) = (self.power_bar_level(now), self.ui_power);
        self.requested_attack_power = if power.to_bits() != USE_POWER_BAR_LEVEL.to_bits() {
            power
        } else if self.advanced_ui {
            l
        } else {
            l.max(u)
        };
        if self.attack_server_response_pending {
            if let Some(t) = target.filter(|t| t.raw() != 0) {
                self.deferred =
                    Some((t, self.requested_attack_height, self.requested_attack_power));
                self.stats.attacks_deferred += 1;
            }
            return (vec![AttackRequest::Deferred], Vec::new());
        }
        if self.advanced_ui || l >= u || self.auto_repeat {
            let mut sends = vec![self.execute_attack(target, ready)];
            if !self.advanced_ui && self.requested_attack_power > u {
                self.requested_attack_power = u;
                sends.push(self.execute_attack(target, ready));
            }
            let notice = self.end_combat_build();
            return (sends, vec![notice]);
        }
        self.awaiting_auto_release = true;
        (Vec::new(), Vec::new())
    }

    /// `ClientCombatSystem::UseTime`'s `PBM_COMBAT` arm: the meter's level each tick of a
    /// build, and the early release's auto-send when the bar reaches the slider, at
    /// min(requestedAttackPower, L) = U (§3.9.3.1 item 5).
    pub fn use_time_combat(
        &mut self,
        target: Option<ObjectId>,
        ready: bool,
        now: f64,
    ) -> (Option<AttackRequest>, Vec<PowerBarNotice>) {
        // `UseTime`'s `PBM_COMBAT` / `PBM_ADVANCED_COMBAT` arm (`physics/movement.md` §3.7.3).
        let mode = self.power_bar_mode;
        if !is_combat_bar(mode) || self.build_start.is_none() {
            return (None, Vec::new());
        }
        let l = self.power_bar_level(now);
        // §6.11.6.7 item 6: leaving the ready position mid-build, option on → a direct
        // `CancelAttack` and `repeatAttacking` = 0.
        if !ready && self.repeat_option {
            self.auto_repeat = false;
            self.deferred = None;
            self.build_is_automatic = false;
            let notice = self.end_combat_build();
            return (Some(AttackRequest::Cancel), vec![notice]);
        }
        // §6.11.6.7 item 4(d): an automatic build reaching the requested power stops
        // WITHOUT sending — the server swings on its own.
        if self.build_is_automatic {
            if l >= self.requested_attack_power {
                self.build_is_automatic = false;
                let notice = self.end_combat_build();
                return (None, vec![PowerBarNotice::SetLevel(mode, l), notice]);
            }
            return (None, vec![PowerBarNotice::SetLevel(mode, l)]);
        }
        if self.awaiting_auto_release && l >= self.ui_power {
            self.requested_attack_power = self.requested_attack_power.min(l);
            let sent = self.execute_attack(target, ready);
            let notice = self.end_combat_build();
            return (Some(sent), vec![PowerBarNotice::SetLevel(mode, l), notice]);
        }
        (None, vec![PowerBarNotice::SetLevel(mode, l)])
    }

    /// `SetCombatMode(mode, notify)` / `ToggleCombatMode` — the sheathe/draw gesture,
    /// and the magic stance too (§3.9.4).
    pub fn set_combat_mode(&mut self, mode: CombatMode, notify: bool, ready: bool) -> ModeRequest {
        if mode == self.combat_mode {
            return ModeRequest::NoOp; // a redundant toggle sends nothing
        }
        if !ready {
            self.pending_combat_mode = Some(mode);
            return ModeRequest::Deferred;
        }
        self.combat_mode = mode;
        self.pending_combat_mode = None;
        if notify {
            ModeRequest::Send(CombatAction::ChangeCombatMode {
                combat_mode: mode.to_wire(),
            })
        } else {
            ModeRequest::AppliedWithoutSending
        }
    }

    /// `pendingCombatMode` — the stance a not-ready `SetCombatMode` stored (§3.9.4).
    pub fn pending_combat_mode(&self) -> Option<CombatMode> {
        self.pending_combat_mode
    }

    /// The `UseTime` tick: send the stance change the client deferred, once the player
    /// is ready (§3.9.4).
    pub fn use_time(&mut self, ready: bool) -> Option<CombatAction> {
        let mode = self.pending_combat_mode?;
        if !ready {
            return None;
        }
        match self.set_combat_mode(mode, true, true) {
            ModeRequest::Send(a) => Some(a),
            _ => None,
        }
    }

    /// `AbortAutomaticAttack` — the first of §3.9.5's four `CancelAttack` sites. Fires
    /// when *anything* is outstanding.
    ///
    /// §6.11.6.7 item 6: if pending, a request in progress, `attackInProgress` or
    /// repeating → `0x01B7`, `repeatAttacking` = 0, and a building combat meter hidden
    /// (the notice is queued for [`CombatModel::take_notices`]).
    pub fn abort_automatic_attack(&mut self) -> Option<CombatAction> {
        let outstanding = self.attack_server_response_pending
            || self.request_in_progress
            || self.attack_in_progress
            || self.auto_repeat
            || self.deferred.is_some();
        self.auto_repeat = false;
        self.deferred = None;
        if outstanding && is_combat_bar(self.power_bar_mode) && self.build_start.is_some() {
            let n = self.end_combat_build();
            self.build_is_automatic = false;
            self.notices.push(n);
        }
        outstanding.then_some(CombatAction::CancelAttack)
    }

    /// `CommenceJump` and `UseTime`'s leave-the-ready-position branch — the other two
    /// movement-driven `CancelAttack` sites. **Movement cancels attacks**, which is
    /// most of why `0x01B7` is roughly one per two attacks on the wire.
    ///
    /// `physics/movement.md` §3.7 (A·R279) / `ui/panels.md` §6.11.6.10 (b): when the charge
    /// is accepted, `CommenceJump` with `AutoRepeatAttack` ON sends `0x01B7` and clears
    /// `repeatAttacking` — attack or no attack (item AR1).
    pub fn on_movement_interrupt(&mut self) -> Option<CombatAction> {
        self.repeat_option.then(|| {
            self.auto_repeat = false;
            CombatAction::CancelAttack
        })
    }

    /// `ClientCombatSystem::RecvNotice_SelectionChanged`: the selection moved, and if
    /// auto-repeat was on the attack is cancelled (§3.9.5).
    ///
    /// **It sends no `QueryHealth`** (item D3): `ui/panels.md` §6.1.2 gives
    /// `Event_QueryHealth` exactly two callers, both in `gmToolbarUI::
    /// HandleSelectionChanged` — the attackable/player/pet arm and the unsubscribe of
    /// a VISIBLE health meter — and that choice is `acre::panels::well`, which
    /// calls [`CombatModel::query_health`] for each. [CORRECTED D3 — this sent
    /// `QueryHealth(new)` for every selection, an item included, and `QueryHealth(0)`
    /// on every change.]
    ///
    /// The returned actions are in send order.
    ///
    /// §6.11.6.7 item 6: the cancel is direct (no Abort) — the option on, the combat meter
    /// up or an attack in flight, and anything pending / requested / attacking /
    /// repeating → `0x01B7` and `repeatAttacking` = 0.
    pub fn on_selection_changed(&mut self, new: Option<ObjectId>) -> Vec<CombatAction> {
        let mut out = Vec::new();
        if self.repeat_option
            && (self.combat_meter_showing() || self.attack_in_progress)
            && (self.attack_server_response_pending
                || self.request_in_progress
                || self.attack_in_progress
                || self.auto_repeat)
        {
            self.auto_repeat = false;
            self.deferred = None;
            out.push(CombatAction::CancelAttack);
        }
        self.selected = new;
        self.retarget_requested = false;
        out
    }

    /// `0x01BF QueryHealth` — a **subscription**. `None` is the unsubscribe, sent as
    /// object id 0, and it is a quarter of all captured `QueryHealth`s (§3.9.6).
    pub fn query_health(&mut self, object: Option<ObjectId>) -> CombatAction {
        self.health_subscription = object;
        if object.is_none() {
            self.target_health = None;
        }
        CombatAction::QueryHealth {
            object: object.unwrap_or(ObjectId(0)),
        }
    }

    // --- reflecting the server (inbound §3.9) --------------------------------------

    /// Apply one inbound combat event.
    ///
    /// **Nothing here computes damage and nothing here writes health.** Both
    /// notification handlers only build a chat line: the player's own health arrives
    /// as an M5 `Attribute_2nd` vital update (`types/updates.md`) and a *target's* only
    /// as `0x01C0`'s fraction. The one number this model moves is the subscribed
    /// target's bar, because that is the one the spec says moves here.
    pub fn apply(&mut self, m: &CombatEventMessage) -> Reflection {
        match &m.event {
            CombatEvent::CombatCommenceAttack => {
                self.stats.commence += 1;
                if self.attack_in_progress {
                    self.stats.commence_while_armed += 1;
                }
                self.attack_server_response_pending = true;
                self.attack_in_progress = true;
                self.ui_busy += 1;
                Reflection::SwingArmed
            }
            CombatEvent::AttackDone { error } => {
                self.stats.done += 1;
                if self.attack_server_response_pending {
                    self.stats.cycles_closed += 1;
                } else {
                    self.stats.done_without_arm += 1;
                }
                // 1: the UI busy counter, only if the flag was actually set.
                if self.attack_in_progress {
                    self.ui_busy = self.ui_busy.saturating_sub(1);
                }
                // 2 + 3: both flags, which is what releases the inventory interlock.
                self.attack_in_progress = false;
                self.attack_server_response_pending = false;
                // 4: a non-zero error aborts auto-repeat, and aborting *sends*.
                let mut cancel = None;
                if *error != 0 {
                    self.stats.done_with_error += 1;
                    if self.auto_repeat {
                        cancel = self.abort_automatic_attack();
                    }
                }
                // 5: replay the one deferred attack.
                let replay = self.deferred.take().map(|(t, h, p)| {
                    self.stats.attacks_replayed += 1;
                    self.arm_and_build(t, h, p)
                });
                Reflection::SwingDone {
                    error: *error,
                    replay,
                    cancel,
                }
            }
            CombatEvent::AttackerNotification {
                defender,
                damage_type,
                percent,
                damage,
                critical,
                conditions,
            } => {
                self.stats.hits_dealt += 1;
                // §3.9.5: 54.0 % of these are followed by a `0x01C0` — but only for a
                // subscribed target, which is why it is not gated as a rule.
                self.awaiting_target_health = true;
                Reflection::YouHit(Box::new(HitReport {
                    other: defender.clone(),
                    damage_type: DamageType(*damage_type),
                    percent: *percent,
                    damage: *damage,
                    body_part: None,
                    critical: *critical != 0,
                    conditions: AttackConditions(*conditions),
                    severity: severity(*percent),
                }))
            }
            CombatEvent::DefenderNotification {
                attacker,
                damage_type,
                percent,
                damage,
                body_part,
                critical,
                conditions,
            } => {
                self.stats.hits_taken += 1;
                // §3.9.5: the combat event is the sentence, the property update is the
                // number — 97.0 % of these are followed by a vital update.
                self.awaiting_vital_update = true;
                // `ui/chat.md` §3.13.2 item 4: the defender-side pair BOTH retarget,
                // on the same three tests as `0x01B4` (item CB1).
                self.retarget_requested |= self.combat_mode.is_attacking_stance()
                    && self.auto_target
                    && self.selected.is_none();
                Reflection::YouWereHit(Box::new(HitReport {
                    other: attacker.clone(),
                    damage_type: DamageType(*damage_type),
                    percent: *percent,
                    damage: *damage,
                    body_part: Some(BodyPart(*body_part)),
                    critical: *critical != 0,
                    conditions: AttackConditions(*conditions),
                    severity: severity(*percent),
                }))
            }
            CombatEvent::EvasionAttackerNotification { defender } => {
                self.stats.misses += 1;
                Reflection::YouMissed {
                    defender: defender.clone(),
                }
            }
            CombatEvent::EvasionDefenderNotification { attacker } => {
                self.stats.evasions += 1;
                // The side effect no other notification has (§3.9.5).
                let retarget = self.combat_mode.is_attacking_stance()
                    && self.auto_target
                    && self.selected.is_none();
                self.retarget_requested |= retarget;
                Reflection::YouEvaded {
                    attacker: attacker.clone(),
                    retarget,
                }
            }
            CombatEvent::KillerNotification { message } => {
                self.stats.kills += 1;
                Reflection::YouKilled {
                    message: message.clone(),
                }
            }
            CombatEvent::VictimNotification { message } => {
                self.stats.deaths += 1;
                // The local player is the one this is about — that is what §3.9.6
                // settles from the wire. Marked, not removed.
                if let Some(p) = self.player {
                    self.dead.insert(p);
                }
                Reflection::YouDied {
                    message: message.clone(),
                }
            }
            CombatEvent::PlayerKilled { victim, killer, .. } => {
                self.stats.player_deaths += 1;
                let victim = ObjectId(*victim);
                let killer = (*killer != 0).then_some(ObjectId(*killer));
                self.dead.insert(victim);
                let suppress_chat = self
                    .player
                    .is_some_and(|p| p == victim || Some(p) == killer);
                Reflection::PlayerDeath {
                    victim,
                    killer,
                    suppress_chat,
                }
            }
            CombatEvent::UpdateHealth { object, health } => {
                self.stats.health_updates += 1;
                if self.awaiting_target_health {
                    self.stats.attacked_then_health += 1;
                    self.awaiting_target_health = false;
                }
                let object = ObjectId(*object);
                let subscribed = self.health_subscription == Some(object);
                self.target_health = Some((object, *health));
                Reflection::TargetHealth {
                    object,
                    health: *health,
                    subscribed,
                }
            }
        }
    }

    /// `HandleAttackDoneEvent` items (c)–(d) (§6.11.6.7 item 4), after [`CombatModel::apply`]
    /// ran (a), (b) and the replay: classic UI, no key held, the option on and still
    /// repeating, and the slider moved by more than 0.01 → `requestedAttackPower` = the
    /// slider and `ExecuteAttack(height, false)` — a fresh `0x0008` that does NOT arm the
    /// gate. Then, option on and still repeating with no key held → the automatic build
    /// (the meter refills from 0); otherwise `repeatAttacking` = 0 and the meter finished.
    pub fn after_attack_done(
        &mut self,
        target: Option<ObjectId>,
        ready: bool,
        now: f64,
    ) -> (Option<CombatAction>, Vec<PowerBarNotice>) {
        let mut resend = None;
        let mut notices = Vec::new();
        if !self.advanced_ui
            && !self.request_in_progress
            && self.repeat_option
            && self.auto_repeat
            && (self.requested_attack_power - self.ui_power).abs() > 0.01
        {
            self.requested_attack_power = self.ui_power;
            if let (true, Some(t)) = (ready, target.filter(|t| t.raw() != 0)) {
                let h = self.requested_attack_height;
                self.stats.attacks_sent += 1;
                resend = Some(CombatAction::attack(
                    self.combat_mode == CombatMode::Missile,
                    t,
                    h.to_wire(),
                    self.requested_attack_power,
                ));
            }
        }
        // 4 (e): a held key restarts its own build (the deferred attack's replay is
        // `CombatEvent::AttackDone`'s, already run) — item RC5.
        if self.request_in_progress {
            self.build_is_automatic = false;
            self.begin_combat_build(now, &mut notices);
            return (resend, notices);
        }
        if self.repeat_option && self.auto_repeat {
            self.build_is_automatic = true;
            self.begin_combat_build(now, &mut notices);
        } else {
            self.auto_repeat = false;
            if is_combat_bar(self.power_bar_mode) {
                self.build_is_automatic = false;
                notices.push(self.end_combat_build());
            }
        }
        (resend, notices)
    }

    /// `HandleCommenceAttackEvent`'s meter (§6.11.6.7 item 3, read from a decompile there): with no key
    /// held the meter is shown frozen at `requestedAttackPower` and no build runs.
    pub fn commence_meter(&mut self) -> Option<PowerBarNotice> {
        if self.request_in_progress {
            return None;
        }
        self.build_start = None;
        self.build_is_automatic = false;
        self.power_bar_mode = PowerBarMode::Combat;
        Some(PowerBarNotice::SetLevel(
            PowerBarMode::Combat,
            self.requested_attack_power,
        ))
    }

    /// Tell the model an M5 `Attribute_2nd` vital update arrived (`types/updates.md`).
    ///
    /// The model does **not** hold vitals — `ac-object` does — but §3.9.5's claim is
    /// about the *pairing*, so the pairing is counted where the combat event is. This
    /// is the only place the two halves of "the sentence and the number" meet.
    pub fn note_vital_update(&mut self) {
        if self.awaiting_vital_update {
            self.stats.defended_then_vital += 1;
            self.awaiting_vital_update = false;
        }
    }
}

/// `PBM_COMBAT` or `PBM_ADVANCED_COMBAT` — a combat build's bar (item RC5).
fn is_combat_bar(mode: PowerBarMode) -> bool {
    matches!(mode, PowerBarMode::Combat | PowerBarMode::AdvancedCombat)
}

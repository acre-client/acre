//! Combat — the attack the client asks for, and the outcome the server dictates.
//!
//! Implemented strictly from `../specs/net/messages-outbound.md` §3.9 (the five
//! `CM_Combat` GameActions, roadmap 7.1), `../specs/net/messages-inbound.md` §3.9 (the
//! ten combat outcome events, roadmap 7.2) and `../specs/types/enums.md` §6 (the combat
//! vocabulary, roadmap 7.3). The wire layouts live in `ac-proto::{combat,
//! combatevents}`; this crate is the **state machine** over them and the vocabulary
//! they speak.
//!
//! ## The one thing to understand first
//!
//! **The server decides everything and the client only reflects it.** Nothing in this
//! crate computes damage, rolls an evade, or decides whether a blow lands. Every
//! number — damage, percent, the health fraction, who died — is consumed from the
//! wire and never recomputed. That is not a simplification: §3.9.5 is explicit that
//! both notification handlers do nothing but build a chat line.
//!
//! ## What the specs make non-obvious, and this crate therefore makes explicit
//!
//! - **Drive the loop off `0x01A7 AttackDone`, never off `0x01B8 CommenceAttack`.**
//!   `0x01B8` has a zero-byte payload and arrives *after* `AttackDone`, announcing the
//!   **next** auto-repeat swing. A client that waits for it stalls one swing behind
//!   forever. The client's own send arms the gate; the swing the player asked for
//!   needs no server permission.
//! - **The attack gate defers where the inventory gate refuses.** A second attack
//!   while one is outstanding is *queued* and replayed by `AttackDone`
//!   ([`AttackRequest::Deferred`]). Dropping it loses the player's input.
//! - **Two inbound combat events gate every inventory action.**
//!   `ACCWeenieObject::attackInProgress` has exactly three references in the whole
//!   image: `0x01B8` stores 1, `0x01A7` stores 0, and the inventory send gate reads
//!   it. [`CombatModel::may_send_inventory_action`] is that read — a client that
//!   ignores `AttackDone` wedges its inventory as well as its combat.
//! - **A miss is a different opcode, not a flag.** `0x01B1` vs `0x01B3` for your
//!   swing, `0x01B2` vs `0x01B4` for the incoming one — and a swing that neither hits
//!   nor is evaded produces no notification at all; it just ends with `0x01A7`.
//! - **The damage numbers reflect nowhere.** The player's health arrives as M5's
//!   `Attribute_2nd` vital updates and a *target's* only as `0x01C0`'s fraction, for a
//!   target the client subscribed to with `QueryHealth`. This crate moves the target
//!   bar and nothing else; [`CombatModel::note_vital_update`] is where the other half
//!   is merely *counted*.
//! - **A death notice marks, it does not delete.** Removing the object is `0xF747` /
//!   `0x0024` — `ac-inventory`'s job. [`CombatModel::is_dead`] is the mark.
//! - **`USE_POWER_BAR_LEVEL` (`-1.0f`) must never reach the wire.** It is the input
//!   handler's "read the bar" sentinel and is resolved inside
//!   [`CombatModel::end_attack_request`].
//! - **`attackConditions` is 8 bytes on the wire and 4 in the client**, and
//!   `Overpower` (`0x8`) is a 2015-build addition the 2013 client renders silently
//!   without its prefix.
//! - **`body_part`'s space is bigger than any hit-location list** — retail sends
//!   TORSO/ARM/LEG/CLAW beyond ACE's `DamageLocation`, so [`BodyPart`] accepts more
//!   than it names.
//! - **`DAMAGE_TYPE` needs two validators, not one** — it is a singleton on a combat
//!   notification and a **mask** on a weapon's appraisal — and `BASE` is `0x10000000`,
//!   so a bound at `NETHER` looks right against the notification census and is wrong
//!   about the enum (`types/enums.md` §6.4).
//! - **`PlayerInReadyPosition` is now readable rather than DERIVED**: `enums.md` §6.3
//!   pins all three branches and the missile stance set, including the pair the 2015
//!   build **renumbered in the code and the portal DAT together** — see
//!   [`player_in_ready_position`].
//!
//! ## Verified by
//!
//! `cargo xtask parity cbt-action cbt-event` — every combat action and every combat
//! outcome event in the corpus' retail partition decoded to exact consumption,
//! re-encoded byte-exact, and (for the events) **applied**, with §6G `[C]`'s attack
//! loop, interlock and reflection measured through this model rather than a bespoke
//! simulator.

pub mod enums;
pub mod model;
pub mod text;

#[cfg(test)]
mod tests;

pub use enums::{
    combat_mode_is_legal, combat_mode_name, missile_ready, player_in_ready_position,
    power_bar_level, severity, AttackConditions, AttackHeight, AttackType, BodyPart, CombatMode,
    DamageType, PowerBarMode, PowerBarNotice, Severity, ATTACK_POWERUP_TIME, COMBAT_COMBAT_MODE,
    DEFAULT_FORWARD_COMMAND, DUAL_WIELD_COMBAT_STYLE, DUAL_WIELD_POWERUP_TIME,
    MISSILE_READY_STANCES, MISSILE_READY_STANCES_11_4186, NUM_ATTACK_HEIGHTS,
    PROPERTY_INT_COMBAT_MODE, SEVERITY_THRESHOLDS, UI_REQUESTED_POWER_STEP, UNDEF_ATTACK_HEIGHT,
    UNDEF_COMBAT_MODE, VALID_COMBAT_MODES,
};
pub use model::{AttackRequest, CombatModel, HitReport, LoopStats, ModeRequest, Reflection};

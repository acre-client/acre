//! Unit tests for the combat model — one per claim in `messages-outbound.md` §3.9 and
//! `messages-inbound.md` §3.9 that a corpus re-encode cannot reach.
//!
//! The corpus proves the *bytes*; these prove the *state machine*, which is the half
//! that decides whether a client can attack twice.

use ac_proto::combat::{opcode as cop, CombatAction, USE_POWER_BAR_LEVEL};
use ac_proto::combatevents::{CombatEvent, CombatEventMessage};
use ac_proto::wire::PString;
use ac_types::ObjectId;

use crate::enums::{AttackConditions, AttackHeight, BodyPart, CombatMode, DamageType, Severity};
use crate::model::{AttackRequest, CombatModel, ModeRequest, Reflection};

const PLAYER: ObjectId = ObjectId(0x5000_0001);
const MOB: ObjectId = ObjectId(0x8000_1234);
const OTHER_MOB: ObjectId = ObjectId(0x8000_5678);

fn wrapped(e: CombatEvent) -> CombatEventMessage {
    CombatEventMessage {
        header: Some((1, 2)),
        event: e,
    }
}

fn bare(e: CombatEvent) -> CombatEventMessage {
    CombatEventMessage {
        header: None,
        event: e,
    }
}

fn armed_model() -> CombatModel {
    let mut m = CombatModel::new(Some(PLAYER));
    assert_eq!(
        m.set_combat_mode(CombatMode::Melee, true, true),
        ModeRequest::Send(CombatAction::ChangeCombatMode { combat_mode: 2 })
    );
    m
}

fn attacker_notification(damage: u32, percent: f64) -> CombatEvent {
    CombatEvent::AttackerNotification {
        defender: PString::new("Drudge Slave"),
        damage_type: DamageType::SLASH.0,
        percent,
        damage,
        critical: 0,
        conditions: 0,
    }
}

fn defender_notification(damage: u32, body_part: u32) -> CombatEvent {
    CombatEvent::DefenderNotification {
        attacker: PString::new("Drudge Slave"),
        damage_type: DamageType::SLASH.0,
        percent: 0.3,
        damage,
        body_part,
        critical: 1,
        conditions: AttackConditions::OVERPOWER,
    }
}

// --- the send side (outbound §3.9) ----------------------------------------------------

#[test]
fn an_attack_arms_the_gate_and_the_stance_picks_the_opcode() {
    // §3.9.2: melee and missile are one struct; `ExecuteAttack` picks the opcode
    // purely on stance. And §3.9.7: the client's own send arms the gate.
    let mut m = armed_model();
    assert!(!m.attack_pending());
    let AttackRequest::Send(a) = m.end_attack_request(Some(MOB), 0.5, 0.0, true) else {
        panic!("the first attack must go out");
    };
    assert_eq!(a.opcode(), cop::TARGETED_MELEE_ATTACK);
    // §3.9.3.1 item 5 (A·R268): `ClientCombatSystem::Begin` seeds
    // `requestedAttackHeight` = 2 (MEDIUM), so an attack before any height key
    // carries MEDIUM; the missile leg below sets one, and the last set wins.
    assert_eq!(
        a.as_attack(),
        Some((MOB, AttackHeight::Medium.to_wire(), 0.5)),
        "with no height set yet, the attack carries Begin's seed, MEDIUM"
    );
    assert!(m.attack_pending());

    let mut m = armed_model();
    m.set_combat_mode(CombatMode::Missile, true, true);
    m.set_attack_height(AttackHeight::High);
    let AttackRequest::Send(a) = m.end_attack_request(Some(MOB), 1.0, 0.0, true) else {
        panic!()
    };
    assert_eq!(a.opcode(), cop::TARGETED_MISSILE_ATTACK);
    assert_eq!(a.as_attack().unwrap().1, AttackHeight::High.to_wire());
}

#[test]
fn the_gate_defers_the_second_attack_and_attack_done_replays_exactly_it() {
    // §3.9.7: unlike §3.8.10's inventory gate, this one *remembers*. And it keeps
    // exactly one — a third request overwrites the second.
    let mut m = armed_model();
    m.end_attack_request(Some(MOB), 0.5, 0.0, true);
    assert_eq!(
        m.end_attack_request(Some(MOB), 0.25, 0.0, true),
        AttackRequest::Deferred
    );
    assert_eq!(
        m.end_attack_request(Some(OTHER_MOB), 1.0, 0.0, true),
        AttackRequest::Deferred
    );
    assert_eq!(m.stats().attacks_deferred, 2);

    let Reflection::SwingDone { replay, cancel, .. } =
        m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }))
    else {
        panic!("AttackDone must report a swing done");
    };
    assert_eq!(cancel, None, "error 0 leaves auto-repeat alone");
    let replay = replay.expect("the deferred attack is replayed");
    assert_eq!(
        replay.as_attack(),
        // The height is `Begin`'s seed, MEDIUM (§3.9.3.1 item 5): none was set.
        Some((OTHER_MOB, AttackHeight::Medium.to_wire(), 1.0)),
        "the *last* deferred request is the one kept"
    );
    assert!(m.attack_pending(), "the replay re-arms the gate");
    assert_eq!(m.stats().attacks_replayed, 1);

    // And nothing is left over: a second AttackDone replays nothing.
    let Reflection::SwingDone { replay, .. } =
        m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }))
    else {
        panic!()
    };
    assert_eq!(replay, None);
}

#[test]
fn the_sentinel_is_resolved_from_the_bar_and_never_reaches_the_wire() {
    // §3.9.3: the input handler always passes -1.0f meaning "read the bar".
    let mut m = armed_model();
    m.start_power_build(100.0);
    let AttackRequest::Send(a) = m.end_attack_request(Some(MOB), USE_POWER_BAR_LEVEL, 100.4, true)
    else {
        panic!()
    };
    assert_eq!(a.as_attack().unwrap().2, 0.4);
    assert!(a.power_is_legal(), "the sentinel must not survive");

    // Dual wield fills in 0.8 s, so the same 0.4 s is half the bar.
    let mut m = armed_model();
    m.set_dual_wield(true);
    m.start_power_build(100.0);
    let AttackRequest::Send(a) = m.end_attack_request(Some(MOB), USE_POWER_BAR_LEVEL, 100.4, true)
    else {
        panic!()
    };
    assert_eq!(a.as_attack().unwrap().2, 0.5);

    // The classic UI takes the larger of the bar and its sixths slider.
    let mut m = armed_model();
    m.set_ui_requested_power(Some(0.5));
    m.start_power_build(100.0);
    let AttackRequest::Send(a) = m.end_attack_request(Some(MOB), USE_POWER_BAR_LEVEL, 100.1, true)
    else {
        panic!()
    };
    assert_eq!(a.as_attack().unwrap().2, 0.5, "the slider wins here");
}

#[test]
fn no_target_and_no_ready_position_send_nothing() {
    // §3.9.2/§3.9.7: both branches print and send nothing — which is why `target` is
    // never 0 in 1,509,383 captured attacks.
    let mut m = armed_model();
    assert_eq!(
        m.end_attack_request(Some(MOB), 0.5, 0.0, false),
        AttackRequest::NotReady
    );
    assert_eq!(
        m.end_attack_request(None, 0.5, 0.0, true),
        AttackRequest::NoTarget
    );
    assert_eq!(
        m.end_attack_request(Some(ObjectId(0)), 0.5, 0.0, true),
        AttackRequest::NoTarget
    );
    assert!(!m.attack_pending(), "nothing armed the gate");
    assert_eq!(m.stats().attacks_sent, 0);
}

#[test]
fn a_redundant_stance_toggle_sends_nothing_and_an_unready_one_defers() {
    // §3.9.4's four load-bearing behaviours.
    let mut m = CombatModel::new(Some(PLAYER));
    assert_eq!(
        m.set_combat_mode(CombatMode::NonCombat, true, true),
        ModeRequest::NoOp,
        "the client starts sheathed; asking again sends nothing"
    );
    assert_eq!(
        m.set_combat_mode(CombatMode::Melee, true, false),
        ModeRequest::Deferred
    );
    assert_eq!(m.combat_mode(), CombatMode::NonCombat, "not applied yet");
    assert_eq!(m.use_time(false), None, "still not ready");
    assert_eq!(
        m.use_time(true),
        Some(CombatAction::ChangeCombatMode { combat_mode: 2 })
    );
    assert_eq!(m.combat_mode(), CombatMode::Melee);
    assert_eq!(m.use_time(true), None, "nothing left pending");

    // `notify == false` is the path for a mode the *server* dictated: state moves,
    // nothing goes on the wire.
    assert_eq!(
        m.set_combat_mode(CombatMode::Magic, false, true),
        ModeRequest::AppliedWithoutSending
    );
    assert_eq!(m.combat_mode(), CombatMode::Magic);
}

#[test]
fn selection_changes_cancel_the_attack_and_send_no_query() {
    // §3.9.5: `ClientCombatSystem::RecvNotice_SelectionChanged` cancels auto-repeat.
    // The `QueryHealth` subscription is the toolbar's (`ui/panels.md` §6.1.2, item
    // D3) and goes through `query_health`, never through the selection itself.
    //
    // `ui/panels.md` §6.11.6.7 (A·R272) states the cancel's whole condition, item 6:
    // "with the option on, the combat meter up or an attack in flight, and anything
    // pending / requested / attacking / repeating, any selection change cancels" —
    // and item 2: `repeatAttacking` is set in exactly one place, `ExecuteAttack`,
    // right after a send, when the option is on.
    let mut m = armed_model();
    m.set_auto_repeat(true);
    assert_eq!(
        m.on_selection_changed(Some(OTHER_MOB)),
        vec![],
        "the option alone cancels nothing: no meter, no attack in flight"
    );
    assert!(!m.auto_repeat(), "the option is not the loop");

    // The send arms the loop (item 2); `0x01B8` puts the attack in flight (item 3).
    assert!(matches!(
        m.end_attack_request(Some(OTHER_MOB), 1.0, 0.0, true),
        AttackRequest::Send(_)
    ));
    assert!(
        m.auto_repeat(),
        "ExecuteAttack sets repeatAttacking after the send"
    );
    m.apply(&wrapped(CombatEvent::CombatCommenceAttack));
    assert!(m.attack_in_progress());

    let sent = m.on_selection_changed(Some(MOB));
    assert_eq!(sent, vec![CombatAction::CancelAttack]);
    assert_eq!(m.health_subscription(), None);
    assert!(!m.auto_repeat(), "movement/selection cancels the attack");
    // `0x01A7` clears both flags (item 4a); with nothing outstanding a further
    // selection change sends nothing.
    m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }));
    assert_eq!(m.on_selection_changed(None), vec![]);

    // The toolbar's subscribe and unsubscribe — object id 0, and legal.
    assert_eq!(
        m.query_health(Some(MOB)),
        CombatAction::QueryHealth { object: MOB }
    );
    assert_eq!(m.health_subscription(), Some(MOB));
    assert_eq!(
        m.query_health(None),
        CombatAction::QueryHealth {
            object: ObjectId(0)
        }
    );
    assert_eq!(m.health_subscription(), None);
}

// --- the reflect side (inbound §3.9) --------------------------------------------------

#[test]
fn commence_attack_arms_and_attack_done_releases_the_inventory_interlock() {
    // Inbound §3.9.4: `attackInProgress` is stored 1 by `0x01B8`, stored 0 by `0x01A7`,
    // and read by the inventory send gate. Nothing else in the image touches it.
    let mut m = armed_model();
    assert!(m.may_send_inventory_action());

    assert_eq!(
        m.apply(&wrapped(CombatEvent::CombatCommenceAttack)),
        Reflection::SwingArmed
    );
    assert!(m.attack_in_progress());
    assert_eq!(m.ui_busy(), 1);
    assert!(
        !m.may_send_inventory_action(),
        "an outstanding attack blocks every item action"
    );

    m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }));
    assert!(!m.attack_in_progress());
    assert!(!m.attack_pending());
    assert_eq!(m.ui_busy(), 0);
    assert!(m.may_send_inventory_action(), "AttackDone unwedges both");
}

#[test]
fn commence_attack_after_attack_done_is_the_normal_order() {
    // Inbound §3.9.2, the order that surprises: a real melee run reads
    // `>attack → <AttackerNotification → <AttackDone → <CommenceAttack → …`.
    // Driving off `0x01B8` would stall a swing behind, so what is asserted here is
    // that the *sent* attack alone arms the cycle and `AttackDone` closes it.
    let mut m = armed_model();
    m.end_attack_request(Some(MOB), 1.0, 0.0, true);
    m.apply(&wrapped(attacker_notification(12, 0.2)));
    m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }));
    m.apply(&wrapped(CombatEvent::CombatCommenceAttack));
    m.apply(&wrapped(attacker_notification(9, 0.15)));
    m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }));

    let s = m.stats();
    assert_eq!(s.done, 2);
    assert_eq!(s.cycles_closed, 2, "both closed a cycle something armed");
    assert_eq!(s.done_without_arm, 0);
    assert_eq!(s.commence_while_armed, 0);
    assert_eq!(s.hits_dealt, 2);
}

#[test]
fn an_attack_done_error_aborts_auto_repeat_and_sends_a_cancel() {
    // Inbound §3.9.3 point 4. A zero error leaves auto-repeat running.
    let mut m = armed_model();
    m.set_auto_repeat(true);
    m.end_attack_request(Some(MOB), 1.0, 0.0, true);
    let Reflection::SwingDone { cancel, .. } =
        m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }))
    else {
        panic!()
    };
    assert_eq!(cancel, None);
    assert!(m.auto_repeat());

    m.end_attack_request(Some(MOB), 1.0, 0.0, true);
    let Reflection::SwingDone { cancel, error, .. } =
        m.apply(&wrapped(CombatEvent::AttackDone { error: 54 }))
    else {
        panic!()
    };
    assert_eq!(error, 54, "the code is stored, not interpreted");
    assert_eq!(cancel, Some(CombatAction::CancelAttack));
    assert!(!m.auto_repeat());
    assert_eq!(m.stats().done_with_error, 1);
}

#[test]
fn a_done_that_found_nothing_armed_is_counted_not_dropped() {
    // §6G [C]: 21,127 of 1,172,381 — a capture that starts mid-fight. It still
    // clears the flags.
    let mut m = armed_model();
    m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }));
    assert_eq!(m.stats().done_without_arm, 1);
    assert_eq!(m.stats().cycles_closed, 0);
    assert!(m.may_send_inventory_action());
}

#[test]
fn a_hit_reports_its_numbers_and_moves_no_health() {
    // Inbound §3.9.5: both notification handlers only build a chat line. The player's
    // health arrives as an M5 vital update; the model must not invent one.
    let mut m = armed_model();
    let Reflection::YouWereHit(r) = m.apply(&wrapped(defender_notification(37, 16))) else {
        panic!()
    };
    assert_eq!(r.damage, 37);
    assert_eq!(r.body_part, Some(BodyPart(16)));
    assert_eq!(r.body_part.unwrap().name(), Some("TORSO"));
    assert!(r.critical);
    assert!(r.conditions.has(AttackConditions::OVERPOWER));
    assert_eq!(r.severity, Some(Severity::Heavy));
    assert_eq!(
        m.target_health(),
        None,
        "a damage notification moves no health anywhere"
    );

    // §3.9.7: damage can be zero on a hit — 33,970 captured. Not a miss.
    let Reflection::YouHit(r) = m.apply(&wrapped(attacker_notification(0, 0.0))) else {
        panic!()
    };
    assert_eq!(r.damage, 0);
    assert_eq!(r.body_part, None, "the attacker's notice has no body part");
    assert_eq!(m.stats().misses, 0, "a zero-damage hit is not a miss");
}

#[test]
fn a_miss_is_a_different_opcode_not_a_flag() {
    // Inbound §3.9.2: `0x01B1` vs `0x01B3`, `0x01B2` vs `0x01B4`.
    let mut m = armed_model();
    let r = m.apply(&wrapped(CombatEvent::EvasionAttackerNotification {
        defender: PString::new("Drudge Slave"),
    }));
    assert_eq!(
        r,
        Reflection::YouMissed {
            defender: PString::new("Drudge Slave")
        }
    );
    assert_eq!(m.stats().misses, 1);
    assert_eq!(m.stats().hits_dealt, 0);
}

#[test]
fn evading_can_silently_retarget() {
    // Inbound §3.9.5: `0x01B4`'s handler calls `AutoTarget` when in an attacking
    // stance with auto-target on and **nothing selected** — so a dodge changes what
    // the next `0x0008` hits. The model has no world, so it raises the flag.
    let evade = || {
        wrapped(CombatEvent::EvasionDefenderNotification {
            attacker: PString::new("Drudge Slave"),
        })
    };

    let mut m = armed_model(); // melee, auto-target on, nothing selected
    let Reflection::YouEvaded { retarget, .. } = m.apply(&evade()) else {
        panic!()
    };
    assert!(retarget);
    assert!(m.retarget_requested());

    // With something already selected, no retarget.
    let mut m = armed_model();
    m.on_selection_changed(Some(MOB));
    let Reflection::YouEvaded { retarget, .. } = m.apply(&evade()) else {
        panic!()
    };
    assert!(!retarget);

    // Out of an attacking stance, no retarget either.
    let mut m = CombatModel::new(Some(PLAYER));
    let Reflection::YouEvaded { retarget, .. } = m.apply(&evade()) else {
        panic!()
    };
    assert!(!retarget);
}

#[test]
fn a_death_marks_exactly_that_object_and_deletes_nothing() {
    // Inbound §3.9.6. `0x019E` names the victim; `0x01AC` is the local player's own
    // death. Neither removes anything — that is `0xF747` / `0x0024`.
    let mut m = armed_model();
    let r = m.apply(&bare(CombatEvent::PlayerKilled {
        message: PString::new("Bob has been slain by a Drudge!"),
        victim: 0x5000_0009,
        killer: MOB.raw(),
    }));
    assert_eq!(
        r,
        Reflection::PlayerDeath {
            victim: ObjectId(0x5000_0009),
            killer: Some(MOB),
            suppress_chat: false,
        }
    );
    assert!(m.is_dead(ObjectId(0x5000_0009)));
    assert!(!m.is_dead(MOB), "the killer is not the one who died");
    assert!(!m.is_dead(PLAYER));
    assert_eq!(m.dead().count(), 1, "exactly one object is marked");

    // An environmental death carries killer 0 — 155 of 4,061.
    let r = m.apply(&bare(CombatEvent::PlayerKilled {
        message: PString::new("Ann was killed by a falling rock."),
        victim: PLAYER.raw(),
        killer: 0,
    }));
    assert_eq!(
        r,
        Reflection::PlayerDeath {
            victim: PLAYER,
            killer: None,
            // The local player already had the second-person form.
            suppress_chat: true,
        }
    );
    assert!(m.is_dead(PLAYER));
}

#[test]
fn the_folded_pair_is_disambiguated_by_the_wire_not_the_binary() {
    // Inbound §3.9.6: `0x01AC` and `0x01AD` are one function with two PDB names, so
    // only the corpus says which is which. `0x01AC` = you died, `0x01AD` = you killed.
    let mut m = armed_model();
    let r = m.apply(&wrapped(CombatEvent::KillerNotification {
        message: PString::new("You cleave a Drudge in twain!"),
    }));
    assert!(matches!(r, Reflection::YouKilled { .. }));
    assert!(!m.is_dead(PLAYER), "killing something does not kill you");
    assert_eq!(m.stats().kills, 1);

    let r = m.apply(&wrapped(CombatEvent::VictimNotification {
        message: PString::new("Your body is shattered by a Drudge!"),
    }));
    assert!(matches!(r, Reflection::YouDied { .. }));
    assert!(m.is_dead(PLAYER), "the victim notice is about *you*");
    assert_eq!(m.stats().deaths, 1);
}

#[test]
fn update_health_lowers_exactly_that_target_and_only_a_subscribed_one_is_ours() {
    // Inbound §3.9.5: `0x01C0` is the *only* health this crate moves, it is a
    // **fraction** in [0,1], and it answers a `QueryHealth` subscription — which is
    // why it keeps arriving with no attack in flight.
    let mut m = armed_model();
    m.on_selection_changed(Some(MOB));
    m.query_health(Some(MOB));

    let r = m.apply(&wrapped(CombatEvent::UpdateHealth {
        object: MOB.raw(),
        health: 0.75,
    }));
    assert_eq!(
        r,
        Reflection::TargetHealth {
            object: MOB,
            health: 0.75,
            subscribed: true,
        }
    );
    assert_eq!(m.target_health(), Some((MOB, 0.75)));

    // A second one lowers exactly that object's bar and nothing else.
    m.apply(&wrapped(CombatEvent::UpdateHealth {
        object: MOB.raw(),
        health: 0.25,
    }));
    assert_eq!(m.target_health(), Some((MOB, 0.25)));

    // An unsubscribed object still decodes and is still reported — the client just
    // knows it is not the bar it asked for.
    let r = m.apply(&wrapped(CombatEvent::UpdateHealth {
        object: OTHER_MOB.raw(),
        health: 0.0,
    }));
    assert_eq!(
        r,
        Reflection::TargetHealth {
            object: OTHER_MOB,
            health: 0.0,
            subscribed: false,
        }
    );
    assert_eq!(m.stats().health_updates, 3);
}

#[test]
fn the_two_reflection_pairings_are_counted_where_the_combat_event_is() {
    // Inbound §3.9.5: 97.0 % of `0x01B2` are followed by a vital update, 54.0 % of
    // `0x01B1` by a `0x01C0`. The model holds no vitals — it counts the pairing.
    let mut m = armed_model();
    m.apply(&wrapped(defender_notification(10, 0)));
    m.note_vital_update();
    m.apply(&wrapped(defender_notification(10, 0))); // this one is not followed
    assert_eq!(m.stats().defended_then_vital, 1);
    m.note_vital_update();
    assert_eq!(m.stats().defended_then_vital, 2);
    m.note_vital_update();
    assert_eq!(
        m.stats().defended_then_vital,
        2,
        "a second vital update with nothing pending counts nothing"
    );

    m.apply(&wrapped(attacker_notification(10, 0.1)));
    m.apply(&wrapped(CombatEvent::UpdateHealth {
        object: MOB.raw(),
        health: 0.9,
    }));
    assert_eq!(m.stats().attacked_then_health, 1);
}

#[test]
fn aborting_an_automatic_attack_only_sends_when_something_is_outstanding() {
    // §3.9.5: `AbortAutomaticAttack` fires when a request is in progress, a response
    // is pending, an attack is in progress, or auto-repeat is on.
    let mut m = armed_model();
    assert_eq!(m.abort_automatic_attack(), None, "nothing outstanding");

    m.end_attack_request(Some(MOB), 1.0, 0.0, true);
    assert_eq!(
        m.abort_automatic_attack(),
        Some(CombatAction::CancelAttack),
        "a pending response is outstanding"
    );

    // Repeat-attacking is the fourth outstanding thing, and it is NOT the option:
    // `ui/panels.md` §6.11.6.7 item 2 — `repeatAttacking` is "set in exactly one
    // place: `ExecuteAttack`, right after it puts a `0x0008` / `0x000A` on the wire,
    // when the option is on".
    let mut m = armed_model();
    m.set_auto_repeat(true);
    assert!(!m.auto_repeat(), "the option alone does not arm the loop");
    assert_eq!(
        m.abort_automatic_attack(),
        None,
        "the option on with nothing sent is not outstanding"
    );

    // A send arms it; `AttackDone(0)` then clears pending and attackInProgress
    // (item 4a) and leaves the loop running, so repeating is all that is left.
    m.end_attack_request(Some(MOB), 1.0, 0.0, true);
    assert!(m.auto_repeat());
    m.apply(&wrapped(CombatEvent::AttackDone { error: 0 }));
    assert!(!m.attack_pending() && !m.attack_in_progress());
    assert!(m.auto_repeat(), "error 0 leaves auto-repeat alone");
    assert_eq!(m.abort_automatic_attack(), Some(CombatAction::CancelAttack));
    assert!(!m.auto_repeat());
}

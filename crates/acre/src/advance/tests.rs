//! Unit tests for the C9.4 bookkeeping.
//!
//! Every one of these is about a rule the live run *reports* rather than computes,
//! so the arithmetic that turns a server's messages into a verdict is proved here
//! and the live run is left to be a measurement.

use super::*;

use ac_object::qualities::{Attribute, SecondaryAttribute, Skill};
use ac_object::store::{PropertyStore, PropertyValue};
use ac_object::update::{opcode, QualityUpdate, QualityValue, UpdateAction};
use ac_proto::train::opcode as trop;

fn quality(op: u32, property: u32) -> QualityUpdate {
    QualityUpdate {
        opcode: op,
        sequence: 0,
        object: None,
        property,
        value: UpdateAction::Update(QualityValue::Int(0)),
    }
}

/// [`answers_event`] is the same law as [`ac_character::answers`], asked of the two
/// fields a `Session` surfaces instead of of the decoded message. A second reading
/// of the join would be exactly the quiet divergence the project fails by, so the
/// two are compared over the whole cross product of the four senders and the four
/// answering opcodes.
#[test]
fn answers_event_agrees_with_the_crate() {
    let actions = [
        TrainAction::RaiseVital {
            vital: 1,
            amount: 10,
        },
        TrainAction::RaiseAttribute {
            attribute: 3,
            amount: 10,
        },
        TrainAction::RaiseSkill {
            skill: 22,
            amount: 10,
        },
        TrainAction::TrainSkill {
            skill: 22,
            credits: 4,
        },
    ];
    let opcodes = [
        opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND,
        opcode::PRIVATE_UPDATE_ATTRIBUTE,
        opcode::PRIVATE_UPDATE_SKILL,
        opcode::UPDATE_SKILL_AC,
        // …and one that answers nothing, to prove the join is not "anything nearby".
        opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL,
    ];
    let mut agreed = 0;
    for a in actions {
        for op in opcodes {
            for property in [1u32, 3, 22, 99] {
                let m = quality(op, property);
                assert_eq!(
                    answers_event(&a, op, property),
                    ac_character::answers(&a, &m),
                    "{a:?} vs {op:#06x}/{property}"
                );
                agreed += 1;
            }
        }
    }
    assert_eq!(agreed, 4 * 5 * 4);
}

/// §3.12.4's odd row: a train is answered by the **public** `0x02E2`, and nothing
/// else in the band is public.
#[test]
fn a_train_is_answered_by_the_public_form() {
    let train = TrainAction::TrainSkill {
        skill: 22,
        credits: 4,
    };
    assert!(answers_event(&train, opcode::UPDATE_SKILL_AC, 22));
    assert!(
        !answers_event(&train, opcode::PRIVATE_UPDATE_SKILL_AC, 22),
        "the private SkillAC form does not answer a train"
    );
    assert!(!answers_event(&train, opcode::PRIVATE_UPDATE_SKILL, 22));
}

fn skill(ranks: u16, spent: u32, sac: u32) -> Skill {
    Skill {
        ranks,
        version: 1,
        training: ac_object::enums::SkillAdvancementClass::from_u32(sac).expect("0..=3"),
        xp_spent: spent,
        init_level: 5,
        resistance_of_last_check: 0,
        last_used_time_wire: 0.0,
        last_used_time: 0.0,
    }
}

fn wallet(available: i64, total: i64, credits: i32) -> Wallet {
    Wallet {
        total_xp: total,
        available_xp: available,
        credits,
        level: 16,
    }
}

/// A raise the server accepted, end to end: the answer arrives on §3.12.4's opcode,
/// the rank moves by the span, the record books exactly the amount that was sent,
/// `AvailableExperience` falls by it and `TotalExperience` does not move.
fn accepted_skill_raise() -> Ask {
    let mut ask = Ask::new(AskKind::RaiseSkill, "Jump".into(), 22);
    ask.span = 1;
    ask.action = Some(TrainAction::RaiseSkill {
        skill: 22,
        amount: 526,
    });
    ask.sent = true;
    ask.armed = true;
    ask.before = Row::of_skill(&skill(5, 526, 2));
    ask.before_wallet = wallet(10_000, 50_000, 12);
    ask.after = Some(Row::of_skill(&skill(6, 1052, 2)));
    ask.after_wallet = Some(wallet(9_474, 50_000, 12));
    let a = Answer {
        at: 1.0,
        opcode: opcode::PRIVATE_UPDATE_SKILL,
        property: 22,
        field: Some(SheetField::Skill(22)),
        cleared_gate: true,
    };
    ask.updates.push(a);
    ask.answered = Some(a);
    ask.gate_cleared_by = Some(a);
    ask
}

#[test]
fn an_accepted_raise_passes_every_check() {
    let checks = reconcile(&accepted_skill_raise());
    assert!(
        checks.iter().all(|c| c.ran && c.pass),
        "{:#?}",
        checks.iter().filter(|c| !c.pass).collect::<Vec<_>>()
    );
    assert_eq!(checks.len(), 7);
}

/// §3.12's headline from the client's side: a refusal is **silence**, so the only
/// thing that can fail is the absence of the answer — not an error code, because
/// there is none to read.
#[test]
fn a_refused_raise_fails_only_by_silence() {
    let mut ask = accepted_skill_raise();
    ask.answered = None;
    ask.updates.clear();
    ask.after = Some(ask.before);
    ask.after_wallet = Some(ask.before_wallet);
    let checks = reconcile(&ask);
    let failed: Vec<&str> = checks.iter().filter(|c| !c.pass).map(|c| c.what).collect();
    assert!(failed.contains(&"ACE answered the action"));
    // The wallet checks fail too — nothing was spent — and that is the point: the
    // client learns of the refusal from the *properties*, never from a message.
    assert!(failed.contains(&"AvailableExperience fell by the amount"));
    assert!(
        checks
            .iter()
            .any(|c| c.what == "TotalExperience did not move" && c.pass),
        "a refused raise still did not un-earn anything"
    );
}

/// `types/character.md` §3.3's trap, which is the one this run exists to make
/// visible: the row is the **even** id and the message must carry the **odd** one.
#[test]
fn a_vital_raise_must_name_the_maximum() {
    let mut ask = Ask::new(AskKind::RaiseVital, "Health".into(), 2);
    ask.action = Some(TrainAction::RaiseVital {
        vital: 1,
        amount: 100,
    });
    ask.before = Row::of_vital(&SecondaryAttribute {
        base: Attribute {
            ranks: 4,
            init_level: 10,
            xp_spent: 400,
        },
        current: 60,
    });
    ask.after = Some(Row::of_vital(&SecondaryAttribute {
        base: Attribute {
            ranks: 5,
            init_level: 10,
            xp_spent: 500,
        },
        current: 60,
    }));
    ask.before_wallet = wallet(1_000, 5_000, 0);
    ask.after_wallet = Some(wallet(900, 5_000, 0));
    ask.armed = true;
    let a = Answer {
        at: 1.0,
        opcode: opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND,
        property: 1,
        field: Some(SheetField::Vital(0)),
        cleared_gate: true,
    };
    ask.updates.push(a);
    ask.answered = Some(a);
    ask.gate_cleared_by = Some(a);
    let named = |c: &Check| c.what == "the vital raise named the maximum";
    assert!(reconcile(&ask).iter().filter(|c| named(c)).all(|c| c.pass));

    // The failure mode a client that passes the row's id through would produce.
    ask.action = Some(TrainAction::RaiseVital {
        vital: 2,
        amount: 100,
    });
    let checks = reconcile(&ask);
    assert!(checks.iter().filter(|c| named(c)).all(|c| !c.pass));
}

/// §6I `[A7]`: `0x0047` is outside the send gate, and a run that armed on it would
/// be reproducing a gate retail does not have.
#[test]
fn the_train_walks_past_the_send_gate() {
    let mut ask = Ask::new(AskKind::TrainSkill, "Healing".into(), 21);
    ask.action = Some(TrainAction::TrainSkill {
        skill: 21,
        credits: 6,
    });
    ask.before = Row::of_skill(&skill(0, 0, 1));
    ask.after = Some(Row::of_skill(&skill(0, 0, 2)));
    ask.before_wallet = wallet(1_000, 5_000, 12);
    ask.after_wallet = Some(wallet(1_000, 5_000, 6));
    let a = Answer {
        at: 1.0,
        opcode: opcode::UPDATE_SKILL_AC,
        property: 21,
        field: Some(SheetField::SkillAc(21)),
        cleared_gate: true,
    };
    ask.updates.push(a);
    ask.answered = Some(a);
    ask.gate_cleared_by = Some(a);
    let checks = reconcile(&ask);
    assert!(
        checks.iter().all(|c| c.ran && c.pass),
        "{:#?}",
        checks.iter().filter(|c| !c.pass).collect::<Vec<_>>()
    );
    assert!(checks
        .iter()
        .any(|c| c.what == "0x0047 walks past the raise gate" && c.pass));

    // Arming on it is a failure, not a nicety.
    ask.armed = true;
    assert!(reconcile(&ask)
        .iter()
        .any(|c| c.what == "0x0047 walks past the raise gate" && !c.pass));
}

/// The specialize step is a probe, not parity: it must not be able to fail the run.
#[test]
fn the_specialize_probe_is_not_gated() {
    assert!(!AskKind::SpecializeSkill.is_gated());
    for k in [
        AskKind::RaiseSkill,
        AskKind::RaiseAttribute,
        AskKind::RaiseVital,
        AskKind::TrainSkill,
    ] {
        assert!(k.is_gated());
    }
    let mut run = Run::default();
    let mut probe = Ask::new(AskKind::SpecializeSkill, "Healing".into(), 21);
    probe.failed = Some("the server ignored it".into());
    run.asks.push(probe);
    // …but a run made only of probes is not a pass either.
    assert!(!run.passed());
}

/// `enums.md` §8.6 finding 2: vitae is a **value**, and 1.0 is "no penalty" whether
/// the record is there or not. A run that read presence would call a fully recovered
/// character penalised.
#[test]
fn vitae_is_a_value_not_a_presence() {
    let mut v = Vitae {
        before: 1.0,
        died: true,
        death_at: Some(10.0),
        death_by: "a guard".into(),
        wallet_at_death: wallet(0, 100, 0),
        ..Vitae::default()
    };
    v.samples.push(VitaeSample {
        at: 11.0,
        key: 0x4000_0001,
        value: 0.95,
    });
    v.appeared = v.samples.last().copied();
    v.pool.push((11.0, 0));
    v.pool.push((30.0, 1200));
    v.cleared_at = Some(40.0);
    v.cleared_by_message = true;
    v.wallet_at_clear = Some(wallet(2_100, 2_200, 0));
    v.kills = 2;
    let checks = reconcile_vitae(&v);
    assert!(
        checks.iter().all(|c| c.ran && c.pass),
        "{:#?}",
        checks.iter().filter(|c| !c.pass).collect::<Vec<_>>()
    );
    assert_eq!(v.recovery_experience(), Some(2_100));

    // A record that reads exactly 1.0 is not a penalty.
    let mut neutral = v.clone();
    neutral.appeared = Some(VitaeSample {
        at: 11.0,
        key: 1,
        value: 1.0,
    });
    assert!(reconcile_vitae(&neutral)
        .iter()
        .any(|c| c.what == "the penalty is a value, not a presence" && !c.pass));
}

/// §3.11.7 from the other side: the entry has to leave by a **message**. A slot that
/// simply stopped being there is what a client expiring on its own clock looks like.
#[test]
fn the_vitae_must_leave_by_a_message() {
    let mut v = Vitae {
        died: true,
        death_at: Some(1.0),
        ..Vitae::default()
    };
    v.samples.push(VitaeSample {
        at: 2.0,
        key: 7,
        value: 0.95,
    });
    v.appeared = v.samples.last().copied();
    v.pool.push((2.0, 0));
    v.pool.push((3.0, 500));
    v.cleared_at = Some(4.0);
    v.cleared_by_message = false;
    assert!(reconcile_vitae(&v)
        .iter()
        .any(|c| c.what == "a message took the vitae out" && !c.pass));
}

#[test]
fn the_wallet_is_read_out_of_ordinary_properties() {
    let mut p = PropertyStore::new();
    p.set(TOTAL_EXPERIENCE, PropertyValue::Int64(531_643));
    p.set(AVAILABLE_EXPERIENCE, PropertyValue::Int64(531_513));
    p.set(AVAILABLE_SKILL_CREDITS, PropertyValue::Int(12));
    p.set(LEVEL, PropertyValue::Int(16));
    let w = Wallet::read(&p);
    assert_eq!(w.total_xp, 531_643);
    assert_eq!(w.available_xp, 531_513);
    assert_eq!(w.credits, 12);
    assert_eq!(w.level, 16);
    // An absent property is 0, not a panic: a character can be missing `Level`.
    assert_eq!(Wallet::read(&PropertyStore::new()), Wallet::default());
}

/// The relogin comparison covers the advancement-bearing fields and deliberately not
/// the volatile ones — a vital's `current` regenerates between the two readings.
#[test]
fn the_relogin_comparison_ignores_what_regenerates() {
    let mut before = Snapshot {
        wallet: wallet(9_474, 50_000, 6),
        titles: vec![1, 2, 3],
        display_title: 2,
        vitae: 1.0,
        ..Snapshot::default()
    };
    before.attributes[0] = Some(Row::of_attribute(&Attribute {
        ranks: 10,
        init_level: 30,
        xp_spent: 4_000,
    }));
    before.vitals[0] = Some(Row::of_vital(&SecondaryAttribute {
        base: Attribute {
            ranks: 5,
            init_level: 10,
            xp_spent: 500,
        },
        current: 60,
    }));
    before.skills.insert(22, Row::of_skill(&skill(6, 1052, 2)));

    // The same character, its health regenerated and the skill used since.
    let mut after = before.clone();
    let cmp = compare(&before, &after);
    assert!(cmp.differences.is_empty(), "{:?}", cmp.differences);
    assert!(cmp.compared >= 16, "{} fields", cmp.compared);

    // …but a rank that did not survive is a real difference.
    after.skills.insert(22, Row::of_skill(&skill(5, 526, 2)));
    assert_eq!(compare(&before, &after).differences.len(), 1);

    // …and so is a lost title or a wallet that moved.
    after = before.clone();
    after.wallet.available_xp += 1;
    after.titles.pop();
    assert_eq!(compare(&before, &after).differences.len(), 2);
}

/// A run with no relogin is not a pass — the check is *skipped*, and a skipped check
/// never passes the gate.
#[test]
fn a_run_without_its_relogin_does_not_pass() {
    let mut run = Run::default();
    run.asks.push(accepted_skill_raise());
    run.vitae = Vitae {
        died: false,
        death_by: "not attempted".into(),
        ..Vitae::default()
    };
    assert!(!run.passed());
    assert!(run
        .run_checks()
        .iter()
        .any(|c| c.what == "the whole sheet matches across a relogin" && !c.ran));
}

/// The one check that reports rather than gates: an unexplained message on the band
/// is recorded and passes, because §3.12's claim is about `CM_Train` opcodes and not
/// about the server being silent in general.
#[test]
fn an_unexplained_message_is_recorded_not_failed() {
    let mut run = Run::default();
    run.unexplained.insert(0x01B2, 3);
    let c = run
        .run_checks()
        .into_iter()
        .find(|c| c.what == "no inbound advancement message exists")
        .expect("the check exists");
    assert!(c.pass && c.ran);
    assert!(c.detail.contains("0x01b2"), "{}", c.detail);
}

/// The four `CM_Train` opcodes, so a future edit that renames one cannot quietly
/// change which answer this run joins on.
#[test]
fn the_opcodes_are_the_four_the_spec_names() {
    assert_eq!(trop::RAISE_VITAL, 0x0044);
    assert_eq!(trop::RAISE_ATTRIBUTE, 0x0045);
    assert_eq!(trop::RAISE_SKILL, 0x0046);
    assert_eq!(trop::TRAIN_SKILL, 0x0047);
}

/// The **live** acceptance join (`names_the_stat`) is about which field of the sheet
/// moved, not which opcode carried it — because §3.12.4's table is a measurement of
/// retail and the live oracle is allowed to differ. It still has to be exact about
/// *which* stat, and it must never accept a vital's `current`, which regenerates.
#[test]
fn the_live_join_is_on_the_field_not_the_opcode() {
    let raise = TrainAction::RaiseSkill {
        skill: 18,
        amount: 58,
    };
    assert!(names_the_stat(&raise, SheetField::Skill(18)));
    assert!(names_the_stat(&raise, SheetField::SkillInit(18)));
    assert!(names_the_stat(&raise, SheetField::SkillAc(18)));
    assert!(!names_the_stat(&raise, SheetField::Skill(19)));
    assert!(!names_the_stat(&raise, SheetField::Attribute(0)));

    let attr = TrainAction::RaiseAttribute {
        attribute: 1,
        amount: 167,
    };
    assert!(names_the_stat(&attr, SheetField::Attribute(0)));
    assert!(names_the_stat(&attr, SheetField::AttributeInit(0)));
    assert!(!names_the_stat(&attr, SheetField::Attribute(1)));

    // The vital raise names the maximum, which is slot 0 — and the *current* half of
    // that same slot must not answer it: `0x02E9` property 2 arrives several times a
    // second on any live character.
    let vital = TrainAction::RaiseVital {
        vital: 1,
        amount: 110,
    };
    assert!(names_the_stat(&vital, SheetField::Vital(0)));
    assert!(names_the_stat(&vital, SheetField::VitalInit(0)));
    assert!(
        !names_the_stat(&vital, SheetField::VitalCurrent(0)),
        "a regeneration tick is not an answer"
    );
    assert!(!names_the_stat(&vital, SheetField::Vital(1)));

    // A train names its skill whatever form carries it — which is what let the live
    // run see ACE's `0x02DD` answer a `0x0047` that retail answers with `0x02E2`.
    let train = TrainAction::TrainSkill {
        skill: 19,
        credits: 2,
    };
    assert!(names_the_stat(&train, SheetField::SkillAc(19)));
    assert!(names_the_stat(&train, SheetField::Skill(19)));
    assert!(!names_the_stat(&train, SheetField::Skill(18)));
}

//! `advance`'s unit tests. Every one of them is a §3.11 / §3.12 claim, and the two
//! the roadmap item names explicitly — *a raise response bumps exactly that stat* and
//! *the XP total follows the property, never a local calculation* — are
//! [`a_raise_answer_bumps_exactly_the_stat_it_names`] and
//! [`the_xp_total_follows_the_property_and_never_a_local_subtraction`].

use super::*;

use ac_dat::charsheet::{SkillBase, SkillFormula};
use ac_object::qualities::{Attribute, SecondaryAttribute, Skill, StatMod};
use ac_object::store::{PropertyStore, PropertyValue};
use ac_object::update::{QualityValue, UpdateAction};

use crate::xp::{AVAILABLE_EXPERIENCE, TOTAL_EXPERIENCE};

/// A four-rank curve per kind is enough to exercise every branch, and small numbers
/// make the arithmetic readable: the attribute curve costs 10 per rank, the vital
/// curve 20, trained 30/90 and specialized 15/45.
fn table() -> ExperienceTable {
    ExperienceTable {
        max_attribute: 2,
        max_attribute_2nd: 2,
        max_trained: 2,
        max_specialized: 2,
        max_level: 3,
        attribute: vec![0, 10, 25],
        attribute_2nd: vec![0, 20, 50],
        trained: vec![0, 30, 90],
        specialized: vec![0, 15, 45],
        level: vec![0, 100, 300, 700],
        credit: vec![0, 1, 0, 1],
    }
}

fn attribute(ranks: u32, xp_spent: u32) -> Attribute {
    Attribute {
        ranks,
        init_level: 10,
        xp_spent,
    }
}

fn skill(id_ranks: u16, xp_spent: u32, training: SkillAdvancementClass) -> Skill {
    Skill {
        ranks: id_ranks,
        version: 1,
        training,
        xp_spent,
        init_level: 5,
        resistance_of_last_check: 0,
        last_used_time_wire: 0.0,
        last_used_time: 0.0,
    }
}

/// A sheet with one attribute, one vital and two skills — one trained, one untrained.
fn sheet() -> CharacterSheet {
    let mut s = CharacterSheet::new();
    s.attributes[1] = Some(attribute(1, 10)); // id 2 Endurance, rank 1
    s.vitals[0] = Some(SecondaryAttribute {
        base: attribute(1, 20),
        current: 40,
    });
    s.skills
        .insert(45, skill(1, 30, SkillAdvancementClass::Trained));
    s.skills
        .insert(40, skill(0, 0, SkillAdvancementClass::Untrained));
    s
}

fn update(opcode: u32, property: u32, value: QualityValue) -> QualityUpdate {
    QualityUpdate {
        opcode,
        sequence: 1,
        object: None,
        property,
        value: UpdateAction::Update(value),
    }
}

// --- §3.11.3: the price of the next rank ---------------------------------------------

/// §3.11.3: `amount` is the **experience** the next rank costs, not a rank count —
/// `curve[rank + span] - spent`, and the ×10 button is one message with a ten-rank
/// amount rather than ten messages.
#[test]
fn the_amount_is_a_curve_difference_not_a_rank_count() {
    let t = table();
    // Rank 1, 10 spent, one more rank: the curve asks 25 and 10 is already in.
    assert_eq!(raise_cost(&t, Curve::Attribute, 1, 10, RAISE_ONE), Some(15));
    // The vital curve is a different table, not a scaled one.
    assert_eq!(raise_cost(&t, Curve::Vital, 1, 20, RAISE_ONE), Some(30));
    // And so are the two skill curves, chosen by the skill's own `_sac`.
    assert_eq!(
        raise_cost(&t, Curve::TrainedSkill, 1, 30, RAISE_ONE),
        Some(60)
    );
    assert_eq!(
        raise_cost(&t, Curve::SpecializedSkill, 1, 15, RAISE_ONE),
        Some(30)
    );
}

/// §3.11.3: the jump is **clamped** so it never crosses the curve's own maximum, and
/// at the cap every cost getter returns 0 — which is why the *button* is disabled
/// and no zero amount is ever seen on the wire.
#[test]
fn the_span_is_clamped_at_the_curves_maximum_and_the_cap_prices_at_zero() {
    let t = table();
    // A ten-rank jump off rank 0 on a two-rank curve lands on rank 2, not rank 10.
    assert_eq!(raise_cost(&t, Curve::Attribute, 0, 0, RAISE_TEN), Some(25));
    // At the cap the target *is* the current rank: cost 0.
    assert_eq!(raise_cost(&t, Curve::Attribute, 2, 25, RAISE_ONE), Some(0));
    // §3.11.6.5: the send path does not re-check that. The paint does.
    assert!(
        !raise_button_enabled(0, u64::MAX),
        "a cap disables the button"
    );
    assert!(!raise_button_enabled(15, 14), "and so does an empty wallet");
    assert!(raise_button_enabled(15, 15));
}

/// §3.11.6's finding: **affordability gates the button, not the send.** Building a
/// raise the player cannot pay for is protocol-correct — the server adjudicates — and
/// the constructors must not consult a wallet to prove it.
#[test]
fn an_unaffordable_raise_is_still_a_legal_message() {
    let t = table();
    let a = raise_attribute(&sheet(), &t, 2, RAISE_ONE).expect("a record exists");
    assert_eq!(
        a,
        TrainAction::RaiseAttribute {
            attribute: 2,
            amount: 15
        }
    );
    assert!(a.is_legal());
    // The wallet says no; the message is built anyway.
    assert!(!raise_button_enabled(a.amount(), 0));
}

// --- the four senders ------------------------------------------------------------------

/// §3.11.2's finding, as the module's most valuable line: **a vital raise names the
/// MAXIMUM**. The panel row is keyed by the current (even) id, so the constructor must
/// normalise — 2,061 of 2,061 captured `0x0044`s carry an odd id, and an even one asks
/// to buy ranks of a quantity that has none.
#[test]
fn a_vital_raise_always_names_the_odd_maximum_id() {
    let t = table();
    let s = sheet();
    let from_current = raise_vital(&s, &t, 2, RAISE_ONE).expect("health exists");
    let from_maximum = raise_vital(&s, &t, 1, RAISE_ONE).expect("same record");
    assert_eq!(from_current, from_maximum);
    assert_eq!(
        from_current,
        TrainAction::RaiseVital {
            vital: 1,
            amount: 30
        }
    );
    assert!(from_current.is_legal(), "an odd id is the legal one");
}

/// §3.11.6.3 + `enums.md` §8.2: **an untrained skill is not raised, it is trained.**
/// Pressing Raise on one emits no `0x0046` at all — it opens the train dialog, whose
/// OK button emits `0x0047`. And only `Trained` / `Specialized` have a curve.
#[test]
fn an_untrained_skill_has_no_raise_only_a_train() {
    let t = table();
    let s = sheet();
    assert_eq!(
        raise_skill(&s, &t, 45, RAISE_ONE),
        Some(TrainAction::RaiseSkill {
            skill: 45,
            amount: 60
        })
    );
    assert_eq!(
        raise_skill(&s, &t, 40, RAISE_ONE),
        None,
        "skill 40 is Untrained: no curve, no cost, no 0x0046"
    );
    assert_eq!(Curve::for_skill(SkillAdvancementClass::Untrained), None);
    assert_eq!(Curve::for_skill(SkillAdvancementClass::Undef), None);

    // …and the train that replaces it pays SKILL CREDITS out of the DAT, not XP.
    let skills = skill_table();
    assert_eq!(
        train_skill(&skills, 40),
        Some(TrainAction::TrainSkill {
            skill: 40,
            credits: 6
        })
    );
    assert_eq!(train_skill(&skills, 999), None, "the DAT names 38 skills");
}

fn skill_table() -> SkillTable {
    let base = |trained_cost: u32| SkillBase {
        description: b"d".to_vec(),
        name: b"n".to_vec(),
        icon: 0,
        trained_cost,
        specialized_cost: 999,
        category: 1,
        chargen_use: 0,
        min_level: 1,
        formula: SkillFormula {
            w: 0,
            x: 1,
            y: 0,
            z: 2,
            attr1: 1,
            attr2: 0,
        },
        upper_bound: 0.0,
        lower_bound: 0.0,
        learn_mod: 0.0,
    };
    SkillTable {
        table_size: 2,
        skills: vec![(40, base(6)), (45, base(4))],
    }
}

// --- §3.11.7 + §3.12.6: the send gate --------------------------------------------------

/// §3.11.7: the gate covers the three raises and **`0x0047` sits outside it**. A
/// re-implementation with one gate for the whole band will be wrong about the train.
#[test]
fn the_train_walks_past_the_gate_the_raises_wait_at() {
    let mut g = RaiseGate::retail();
    assert!(g.can_send(0.0));
    assert!(g.arm(
        &TrainAction::RaiseSkill {
            skill: 45,
            amount: 60
        },
        0.0
    ));
    assert!(!g.can_send(0.0), "a second raise is DROPPED, not queued");
    // The train is ungated -- it neither arms nor is blocked.
    let train = TrainAction::TrainSkill {
        skill: 40,
        credits: 6,
    };
    let mut fresh = RaiseGate::retail();
    assert!(!fresh.arm(&train, 0.0));
    assert!(fresh.can_send(0.0));
}

/// §3.12.6: **the clear is indiscriminate.** There is no comparison of the arriving
/// `(StatType, id)` against the raise that armed the gate, so any registered row's
/// quality change unblocks the buttons — on a live character usually a stamina tick.
#[test]
fn any_registered_rows_change_clears_the_gate_including_the_wrong_one() {
    let mut g = RaiseGate::retail();
    g.arm(
        &TrainAction::RaiseSkill {
            skill: 45,
            amount: 60,
        },
        0.0,
    );
    // A vital regenerating is not the answer to a skill raise, and it clears anyway.
    assert!(g.clear_on_quality_change(StatType::Attribute2nd));
    assert!(g.can_send(0.0));

    // A stat type no panel row registers cannot reach the flag at all.
    let mut g = RaiseGate::retail();
    g.arm(
        &TrainAction::RaiseVital {
            vital: 1,
            amount: 30,
        },
        0.0,
    );
    assert!(!g.clear_on_quality_change(StatType::Int));
    assert!(!g.can_send(0.0));
    assert_eq!(REGISTERED_STAT_TYPES.len(), 3);
}

/// §3.12.5: a raise is **refused by silence**, so a client that gates on a positive
/// answer waits forever. Retail's gate does exactly that; the deadline is this
/// crate's, and it is the shape the spec recommends.
#[test]
fn retails_gate_waits_forever_and_a_deadline_is_the_cure() {
    let raise = TrainAction::RaiseAttribute {
        attribute: 2,
        amount: 15,
    };
    let mut retail = RaiseGate::retail();
    retail.arm(&raise, 0.0);
    assert!(
        !retail.can_send(1_000_000.0),
        "no answer ever comes for a refusal"
    );

    let mut timed = RaiseGate::with_deadline(5.0);
    timed.arm(&raise, 100.0);
    assert!(!timed.can_send(104.9));
    assert!(timed.can_send(105.0));
}

// --- §3.12.4: what answers a raise -----------------------------------------------------

/// §3.12.4's table, including the trap: `0x0047`'s answer is the **public**
/// `0x02E2 UpdateSkillAC`, the only public sheet update retail ever sends. A client
/// subscribed only to the private forms never sees a train land.
#[test]
fn the_train_is_answered_by_the_one_public_sheet_update() {
    assert_eq!(
        answering_opcode(trop::RAISE_VITAL),
        Some(opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND)
    );
    assert_eq!(
        answering_opcode(trop::RAISE_ATTRIBUTE),
        Some(opcode::PRIVATE_UPDATE_ATTRIBUTE)
    );
    assert_eq!(
        answering_opcode(trop::RAISE_SKILL),
        Some(opcode::PRIVATE_UPDATE_SKILL)
    );
    assert_eq!(
        answering_opcode(trop::TRAIN_SKILL),
        Some(opcode::UPDATE_SKILL_AC),
        "0x02E2 is PUBLIC and carries an extra object id"
    );
    assert_ne!(
        answering_opcode(trop::TRAIN_SKILL),
        Some(opcode::PRIVATE_UPDATE_SKILL_AC),
        "0x02E1 exists and is NOT what answers a train"
    );
    assert_eq!(answering_opcode(0xF7B1), None);

    let raise = TrainAction::RaiseSkill {
        skill: 45,
        amount: 60,
    };
    let right = update(
        opcode::PRIVATE_UPDATE_SKILL,
        45,
        QualityValue::Skill(skill(2, 90, SkillAdvancementClass::Trained)),
    );
    let other_skill = update(
        opcode::PRIVATE_UPDATE_SKILL,
        44,
        QualityValue::Skill(skill(2, 90, SkillAdvancementClass::Trained)),
    );
    assert!(answers(&raise, &right));
    assert!(!answers(&raise, &other_skill));
}

// --- the reflect, which is the whole point --------------------------------------------

/// **A raise answer bumps exactly the stat it names, and nothing else.** The new rank
/// is not computed from the cost that was sent: it arrives inside the record, and the
/// sheet re-derives it off `XP_TABLE` (§3.5). Every other row is untouched.
#[test]
fn a_raise_answer_bumps_exactly_the_stat_it_names() {
    let t = table();
    let mut s = sheet();
    let mut adv = Advancement::new();

    let before = s.clone();
    let raise = adv.sending(raise_skill(&s, &t, 45, RAISE_ONE).expect("trained"), 0.0);
    // §6.2.3 "Whose latch" (A·R508, item RAISE3): a skill raise sets `gmSkillUI`'s own
    // `m_bAwaitingRaise` and leaves `gmAttributeUI`'s alone.
    assert!(adv.gate(StatPanel::Skill).is_armed());
    assert!(!adv.gate(StatPanel::Attribute).is_armed());
    // Sending changed NOTHING about the character.
    assert_eq!(s, before, "the send predicts no state");

    // The server's answer carries the WHOLE record -- the new rank and the new total
    // spent, both of them the server's numbers.
    let answer = update(
        opcode::PRIVATE_UPDATE_SKILL,
        45,
        QualityValue::Skill(skill(2, 90, SkillAdvancementClass::Trained)),
    );
    assert!(answers(&raise, &answer));
    let effect = adv.apply_update(&answer, &mut s, &t);

    assert_eq!(effect.field, Some(SheetField::Skill(45)));
    assert_eq!(effect.cleared_gate, Some(StatPanel::Skill));
    assert!(!adv.gate(StatPanel::Skill).is_armed());
    // The rank landed as sent -- and §3.5's derived-field law says the curve agrees,
    // which is what the parity check gates over 396,162 records. Neither number was
    // computed from the 60 XP the raise asked to spend.
    assert_eq!(s.skills[&45].xp_spent, 90);
    assert_eq!(s.skills[&45].ranks, 2);
    assert_eq!(
        u32::from(s.skills[&45].ranks),
        crate::skill_rank(&t, 2, s.skills[&45].xp_spent),
        "rank is a function of XP_TABLE and the spent XP"
    );
    // Exactly one row moved.
    assert_eq!(s.skills[&40], before.skills[&40]);
    assert_eq!(s.attributes, before.attributes);
    assert_eq!(s.vitals, before.vitals);
}

/// The same for an attribute, and with the vital left alone — the two share an
/// `AttributeCache` and a decoder that indexed either by the raw id would smear one
/// into the other.
#[test]
fn an_attribute_answer_leaves_the_vitals_alone() {
    let t = table();
    let mut s = sheet();
    let mut adv = Advancement::new();
    let before = s.clone();

    adv.sending(raise_attribute(&s, &t, 2, RAISE_ONE).expect("exists"), 0.0);
    let answer = update(
        opcode::PRIVATE_UPDATE_ATTRIBUTE,
        2,
        QualityValue::Attribute(attribute(2, 25)),
    );
    let effect = adv.apply_update(&answer, &mut s, &t);
    assert_eq!(effect.field, Some(SheetField::Attribute(1)));
    assert_eq!(s.attributes[1].unwrap().ranks, 2);
    assert_eq!(s.attributes[0], before.attributes[0]);
    assert_eq!(
        s.vitals, before.vitals,
        "vital slot 0 is not attribute id 2"
    );
}

/// **The XP total follows the property, never a local calculation.** The wallet does
/// not move when a raise is sent, and it does not move when the *sheet* answer lands:
/// it moves when a `0x02CF PrivateUpdateInt64` says so, applied by `ac-object` to the
/// object's own store, which [`Advancement`] cannot even reach.
#[test]
fn the_xp_total_follows_the_property_and_never_a_local_subtraction() {
    let t = table();
    let mut s = sheet();
    let mut adv = Advancement::new();
    let mut props = PropertyStore::new();
    props.set(TOTAL_EXPERIENCE, PropertyValue::Int64(500));
    props.set(AVAILABLE_EXPERIENCE, PropertyValue::Int64(500));

    let raise = adv.sending(raise_attribute(&s, &t, 2, RAISE_ONE).expect("exists"), 0.0);
    assert_eq!(raise.amount(), 15);
    let wallet = |p: &PropertyStore| p.int64s.get(&AVAILABLE_EXPERIENCE).copied().unwrap_or(0);
    assert_eq!(wallet(&props), 500, "sending spends nothing locally");

    // The sheet answer arrives. Still nothing: the two are separate messages, and
    // nothing orders them against each other.
    adv.apply_update(
        &update(
            opcode::PRIVATE_UPDATE_ATTRIBUTE,
            2,
            QualityValue::Attribute(attribute(2, 25)),
        ),
        &mut s,
        &t,
    );
    assert_eq!(wallet(&props), 500, "the sheet update is not the wallet");

    // Only the server's own `PrivateUpdateInt64` moves it, and it is the caller's
    // property store that changes -- 485, which is 500 - 15 only because the SERVER
    // said 485.
    props.set(AVAILABLE_EXPERIENCE, PropertyValue::Int64(485));
    assert_eq!(wallet(&props), 485);
    let block = crate::XpBlock::read(&props, &t, true);
    assert_eq!(block.total, 500, "TotalExperience is a different property");
    assert_eq!(block.level_from_experience, 2);
}

// --- §3.12.2 / §3.12.3: the title table -------------------------------------------------

/// `0x0029` **replaces** and `0x002B` **adds unconditionally** — two different verbs,
/// and the flag on the second gates only the wear.
#[test]
fn the_table_replaces_and_the_grant_adds_regardless_of_the_flag() {
    let mut t = TitleTable::new();
    assert_eq!(
        t.apply(&TitleEvent::CharacterTitleTable {
            version: 1,
            display_title: 42,
            titles: vec![7, 42, 99],
        }),
        TitleChange::Replaced(3)
    );
    assert_eq!(t.display(), 42);
    assert_eq!(t.titles(), &[7, 42, 99]);

    // The 232-of-249 case: flag 0, and the title is added anyway.
    assert_eq!(
        t.apply(&TitleEvent::AddOrSetCharacterTitle {
            title: 210,
            set_as_display: 0,
        }),
        TitleChange::Added {
            title: 210,
            worn: false
        }
    );
    assert!(t.contains(210));
    assert_eq!(t.display(), 42, "the flag gates the WEAR only");

    // A repeated grant is a no-op, not a second row.
    assert_eq!(
        t.apply(&TitleEvent::AddOrSetCharacterTitle {
            title: 210,
            set_as_display: 1,
        }),
        TitleChange::AlreadyHeld {
            title: 210,
            worn: true
        }
    );
    assert_eq!(t.titles(), &[7, 42, 99, 210]);
    assert_eq!(t.display(), 210);

    // …and a second `0x0029` REPLACES: a list only shrinks this way.
    assert_eq!(
        t.apply(&TitleEvent::CharacterTitleTable {
            version: 1,
            display_title: 7,
            titles: vec![7],
        }),
        TitleChange::Replaced(1)
    );
    assert_eq!(t.titles(), &[7]);
}

/// §3.12.2: retail's display title is always in its own list, but the client inserts
/// an unlisted one rather than rejecting it. Reproduced so an unusual server does not
/// produce a worn title the panel says the character does not own.
#[test]
fn an_unlisted_display_title_is_inserted_not_rejected() {
    let mut t = TitleTable::new();
    t.apply(&TitleEvent::CharacterTitleTable {
        version: 1,
        display_title: 500,
        titles: vec![7],
    });
    assert_eq!(t.display(), 500);
    assert!(t.contains(500));
    // …and 0 is "none", not a title to insert.
    let mut t = TitleTable::new();
    t.apply(&TitleEvent::CharacterTitleTable {
        version: 1,
        display_title: 0,
        titles: vec![7],
    });
    assert_eq!(t.titles(), &[7]);
}

/// §3.12.3: asking to wear a title changes nothing locally. The server answers with a
/// `0x002B` carrying `set_as_display = 1`, and those are the only 1s retail sends.
#[test]
fn requesting_a_display_title_predicts_nothing() {
    let mut adv = Advancement::new();
    adv.apply_title(&TitleEvent::CharacterTitleTable {
        version: 1,
        display_title: 7,
        titles: vec![7, 42],
    });
    let action = adv.titles.request_display(42);
    assert_eq!(action, TitleAction::SetDisplayCharacterTitle { title: 42 });
    assert_eq!(adv.titles.display(), 7, "reflect, do not predict");

    adv.apply_title(&TitleEvent::AddOrSetCharacterTitle {
        title: 42,
        set_as_display: 1,
    });
    assert_eq!(adv.titles.display(), 42);
}

// --- §3.12.7: vitae ---------------------------------------------------------------------

fn vitae_record(value: f32) -> Enchantment {
    Enchantment {
        id: 0x0000_029A,
        category: 0,
        version: 1,
        power_level: 1,
        start_time_wire: 0.0,
        duration: -1.0,
        caster: 0,
        degrade_modifier: 0.0,
        degrade_limit: 0.0,
        last_time_degraded_wire: 0.0,
        start_time: 0.0,
        last_time_degraded: 0.0,
        stat_mod: StatMod {
            kind: 0x00A0_6012,
            key: 0,
            value,
        },
        spell_set_id: Some(0),
    }
}

/// §3.12.7 / `enums.md` §8.6: **the neutral value is 1.0 and it is on the wire.** A
/// client that initialises the slot to 0 applies a 100 % penalty to every skill, and
/// one that reads "a record exists" as "there is a penalty" shows a 0 % penalty as a
/// penalty — vitae 1.00 is sent 419 times in the corpus.
#[test]
fn an_empty_vitae_slot_is_one_point_zero_and_so_is_a_present_one() {
    assert_eq!(vitae::value(None), 1.0);
    assert!(!vitae::is_penalty(None));

    let neutral = vitae_record(1.0);
    assert_eq!(vitae::value(Some(&neutral)), 1.0);
    assert!(
        !vitae::is_penalty(Some(&neutral)),
        "test the value, not the presence"
    );

    let real = vitae_record(0.95);
    assert!(vitae::is_penalty(Some(&real)));
    assert!((vitae::value(Some(&real)) - 0.95).abs() < 1e-6);
}

/// `GetVitaeModifier` is **enchanted − raw**, so it is negative, and it is returned
/// only while the value is strictly under 1.0.
#[test]
fn the_modifier_is_negative_and_only_below_one() {
    let real = vitae_record(0.9);
    let m = vitae::modifier(Some(&real), 200);
    assert!(m < 0.0);
    assert!((m + 20.0).abs() < 1e-3, "200 × 0.9 − 200 = −20");
    assert_eq!(vitae::modifier(Some(&vitae_record(1.0)), 200), 0.0);
    assert_eq!(vitae::modifier(None, 200), 0.0);
}

/// §3.12.7's rounding, pinned by A·R80: `trunc(f32(raw × vitae) + 0.5) − raw`.
/// It rounds the PRODUCT half-up and then subtracts — two steps that each used
/// to be wrong here, in the same direction.
///
/// **The spec's own number is the anchor: raw 200 under vitae `0.9f` is −20.**
/// The two corrections are independent and this test pins them separately,
/// because each fixes a case the other cannot:
///
/// - **the WIDTH** is what the anchor exercises. `0.9f32` is 0.899999976…, so an
///   `f64` product is 179.999995… and truncates to 179 → −21, which is what this
///   printed before. The **f32** product rounds to exactly 180.0, so the anchor
///   comes out −20 under either rounding rule once the width is right.
/// - **the `+0.5`** needs a product with a real fraction to show at all. 100 ×
///   `0.995f` is exactly 99.5: truncation says −1, round-half-up says 0.
#[test]
fn the_printed_modifier_rounds_the_f32_product_half_up() {
    // The width. (Round-half-up and truncation agree here — the f32 product is
    // 180.0 on the nose; it is the f64 product that was one short.)
    assert_eq!(vitae::modifier_rounded(0.9, 200), -20);

    // The rounding, where the two rules disagree: the f32 product is 99.5, so
    // `+0.5` reaches 100.0 and the modifier is 0. Truncating says −1.
    assert_eq!(vitae::modifier_rounded(0.995, 100), 0);
    // …and one on the other side of the same step as a control: 100 × `0.99f`
    // is exactly 99.0, so nothing rounds and both rules say −1.
    assert_eq!(vitae::modifier_rounded(0.99, 100), -1);

    // The PRODUCT is rounded, then subtracted — not the difference. 197 × 0.95
    // is 187.1499…, so the modifier is −10; a client that rounded the −9.85
    // difference instead would print −9 on most values a real character carries.
    assert_eq!(vitae::modifier_rounded(0.95, 197), -10);
    assert_eq!(vitae::modifier(Some(&vitae_record(0.95)), 197) as i64, -9);

    // §3.12.7's guard: nothing at or above 1.0, which is also the empty slot.
    assert_eq!(vitae::modifier_rounded(1.0, 197), 0);
    assert_eq!(vitae::modifier_rounded(vitae::NEUTRAL, 197), 0);
}

/// §3.12.7's threshold, with all five constants: `(level^2.5 × 2.5 + 20) × vitae^5 +
/// 0.5`. The pool it is measured against is `PropertyInt 129`, which only the server
/// moves.
#[test]
fn the_recovery_threshold_is_the_specced_curve() {
    // At vitae 1.0 the vitae term is 1, so the threshold is the level term alone.
    let at_10 = vitae::pool_threshold(1.0, 10);
    assert!((at_10 - (10f64.powf(2.5) * 2.5 + 20.0 + 0.5)).abs() < 1e-6);
    // A penalty scales it by the fifth power, which is what makes a deep vitae cheap
    // to work off and a shallow one expensive.
    let at_095 = vitae::pool_threshold(0.95, 10);
    assert!(at_095 < at_10);

    assert_eq!(vitae::CP_POOL, 129);
    assert_eq!(vitae::DEATH_LEVEL, 139);
    // The bar draws what is still owed, and never goes negative.
    let owed = vitae::experience_owed(0.95, 10, 0);
    assert!((owed - at_095).abs() < 1e-6);
    assert_eq!(vitae::experience_owed(0.95, 10, 1_000_000), 0.0);
}

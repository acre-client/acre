//! The sheet itself — `character.md` §3.2 to §3.9.

use std::collections::BTreeMap;

use ac_dat::charsheet::{Attribute2ndTable, ExperienceTable, SkillTable};
use ac_object::enums::SkillAdvancementClass;
use ac_object::qualities::{AcQualities, Attribute, AttributeCache, SecondaryAttribute, Skill};
use ac_object::store::PropertyStore;
use ac_object::update::{opcode, QualityUpdate, QualityValue, UpdateAction};

use crate::xp::{skill_rank, ENLIGHTENMENT, MAX_HEALTH_BONUS};

/// The three DAT tables the sheet reads (§3.9), bundled because no part of the
/// sheet is computable without at least one of them.
#[derive(Debug, Clone, PartialEq)]
pub struct Tables {
    pub vitals: Attribute2ndTable,
    pub skills: SkillTable,
    pub xp: ExperienceTable,
}

/// §3.7: the attribute panel's nine rows are **not** in id order — Coordination
/// (4) is built before Quickness (3).
pub const ATTRIBUTE_ROW_ORDER: [u32; 6] = [1, 2, 4, 3, 5, 6];

/// §3.7: a vital row is keyed by the **current** (even) id and derives its maximum
/// as `id - 1`; the label comes from the current id and `InfoRegion::GetStat`
/// returns the maximum one.
pub const VITAL_ROW_IDS: [u32; 3] = [2, 4, 6];

/// The `AttributeCache` slot a primary attribute id names (§3.2). Ids are 1-based
/// and 0 `Undef` names nothing.
pub fn attribute_slot(id: u32) -> Option<usize> {
    (1..=6).contains(&id).then(|| id as usize - 1)
}

/// The `AttributeCache` **vital** slot an `Attribute_2nd` id names (§3.2): two ids
/// per slot, because both halves of one vital live in one `SecondaryAttribute`.
pub fn vital_slot(id: u32) -> Option<usize> {
    (1..=6).contains(&id).then(|| (id as usize - 1) / 2)
}

/// §3.2: **the odd id is the maximum half, the even id the current half.** This
/// one predicate is what the whole item turned on, and it is what
/// [`CharacterSheet::apply`] routes `UpdateAttribute2ndLevel` on.
pub fn vital_is_maximum(id: u32) -> bool {
    id % 2 == 1
}

/// §3.7: the maximum id a vital row derives from the current id it was built with.
pub fn vital_maximum_id(current_id: u32) -> u32 {
    current_id.saturating_sub(1)
}

/// Which field of the sheet an [`CharacterSheet::apply`] wrote. The point of
/// naming it is that the caller can read back *exactly* what the message claimed
/// to set — through the id map rather than around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SheetField {
    /// The whole `Attribute` record in slot `0..6`.
    Attribute(usize),
    /// `Attribute::_init_level` of slot `0..6`.
    AttributeInit(usize),
    /// The whole `SecondaryAttribute` record in vital slot `0..3`.
    Vital(usize),
    /// `SecondaryAttribute::_init_level` — the **odd** id's half.
    VitalInit(usize),
    /// `SecondaryAttribute::_current_level` — the **even** id's half.
    VitalCurrent(usize),
    /// The whole `Skill` record.
    Skill(u32),
    /// `Skill::_init_level`.
    SkillInit(u32),
    /// `Skill::_sac`, **and** the rank it forced a recomputation of.
    SkillAc(u32),
}

/// The local player's character sheet: six attributes, three vitals and the skill
/// table, over `ac-object`'s own record types.
///
/// The XP block is deliberately **not** a field: `TotalExperience`, `Level` and the
/// two luminance totals are ordinary properties of the same object, and copying
/// them here would be the second source of truth `qualities.md` warns about. Read
/// them with [`crate::XpBlock::read`] against the object's own [`PropertyStore`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CharacterSheet {
    /// Strength, Endurance, Quickness, Coordination, Focus, Self — ids 1..=6.
    pub attributes: [Option<Attribute>; 6],
    /// Health, Stamina, Mana — each holding **both** halves of its vital.
    pub vitals: [Option<SecondaryAttribute>; 3],
    /// Keyed by skill id. The wire carries ids the DAT does not name, so this is
    /// not a dense table over `SKILL_TABLE`.
    pub skills: BTreeMap<u32, Skill>,
}

/// §3.4 / `updates.md` §3.1: the fourteen opcodes that carry a sheet value.
const SHEET_OPCODES: [u32; 14] = [
    opcode::PRIVATE_UPDATE_SKILL,
    opcode::UPDATE_SKILL,
    opcode::PRIVATE_UPDATE_SKILL_LEVEL,
    opcode::UPDATE_SKILL_LEVEL,
    opcode::PRIVATE_UPDATE_SKILL_AC,
    opcode::UPDATE_SKILL_AC,
    opcode::PRIVATE_UPDATE_ATTRIBUTE,
    opcode::UPDATE_ATTRIBUTE,
    opcode::PRIVATE_UPDATE_ATTRIBUTE_LEVEL,
    opcode::UPDATE_ATTRIBUTE_LEVEL,
    opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND,
    opcode::UPDATE_ATTRIBUTE_2ND,
    opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL,
    opcode::UPDATE_ATTRIBUTE_2ND_LEVEL,
];

impl CharacterSheet {
    /// Is this one of the fourteen opcodes the sheet consumes?
    pub fn is_sheet_opcode(opcode: u32) -> bool {
        SHEET_OPCODES.contains(&opcode)
    }

    pub fn new() -> CharacterSheet {
        CharacterSheet::default()
    }

    /// Seed from a whole `CACQualities` blob — the login `0x0013` (§1: an accepted
    /// update re-runs the page against the *current* qualities, so the blob is the
    /// sheet's starting state and not a separate one).
    pub fn seed(q: &AcQualities) -> CharacterSheet {
        CharacterSheet {
            attributes: q.attributes.map_or([None; 6], |c| c.attributes),
            vitals: q.attributes.map_or([None; 3], |c| c.vitals),
            skills: q.skills.clone().unwrap_or_default(),
        }
    }

    /// Resolve a **store** that `ac_object::ObjectRegistry` has been driving: seed
    /// from the records, then fold the four id-keyed maps that registry fills for
    /// the `*Level` / `*AC` forms it refuses to interpret.
    ///
    /// **Prefer [`CharacterSheet::apply`].** Those maps are last-write-wins per id
    /// and carry no ordering against the full-record forms, so a `SetSkillLevel`
    /// that arrived *before* a whole-`Skill` update is indistinguishable here from
    /// one that arrived after, and this snapshot reading would apply it anyway. The
    /// streaming path has the real order and is what the parity check runs.
    pub fn from_qualities(q: &AcQualities, xp: &ExperienceTable) -> CharacterSheet {
        let mut s = CharacterSheet::seed(q);
        for (id, v) in &q.attribute_levels {
            if let Some(i) = attribute_slot(*id) {
                s.attributes[i]
                    .get_or_insert_with(zero_attribute)
                    .init_level = *v;
            }
        }
        for (id, v) in &q.vital_levels {
            if let Some(i) = vital_slot(*id) {
                let rec = s.vitals[i].get_or_insert_with(zero_vital);
                if vital_is_maximum(*id) {
                    rec.base.init_level = *v;
                } else {
                    rec.current = *v;
                }
            }
        }
        for (id, v) in &q.skill_levels {
            s.skills.entry(*id).or_insert_with(fresh_skill).init_level = *v as u32;
        }
        for (id, v) in &q.skill_advancement {
            if let Some(sac) = SkillAdvancementClass::from_u32(*v) {
                let sk = s.skills.entry(*id).or_insert_with(fresh_skill);
                sk.training = sac;
                sk.ranks = skill_rank(xp, *v, sk.xp_spent) as u16;
            }
        }
        s
    }

    /// Apply one accepted quality update (§3.4). The caller has already run
    /// `updates.md` §3.5.1's object resolution and §3.5.2's sequence stamp — this
    /// is step 3 and nothing else.
    ///
    /// `None` means the message is not one the sheet consumes. Every one of the
    /// fourteen sheet opcodes with an id in range returns the field it wrote.
    pub fn apply(&mut self, m: &QualityUpdate, xp: &ExperienceTable) -> Option<SheetField> {
        // The sheet's stat types have no remove opcode (`updates.md` §4.8): the
        // eight typed tables are the only ones a remove can name.
        let UpdateAction::Update(v) = &m.value else {
            return None;
        };
        match v {
            QualityValue::Attribute(a) => {
                let i = attribute_slot(m.property)?;
                self.attributes[i] = Some(*a);
                Some(SheetField::Attribute(i))
            }
            QualityValue::AttributeLevel(l) => {
                let i = attribute_slot(m.property)?;
                // §4.4: the setter *creates* the missing record rather than
                // dropping the message.
                self.attributes[i]
                    .get_or_insert_with(zero_attribute)
                    .init_level = *l;
                Some(SheetField::AttributeInit(i))
            }
            QualityValue::Attribute2nd(sa) => {
                let i = vital_slot(m.property)?;
                self.vitals[i] = Some(*sa);
                Some(SheetField::Vital(i))
            }
            QualityValue::Attribute2ndLevel(l) => {
                // §3.4's trap: the same 13-byte message means different things for
                // an odd and an even id, and it is 96 % of the sheet's traffic.
                let i = vital_slot(m.property)?;
                let rec = self.vitals[i].get_or_insert_with(zero_vital);
                if vital_is_maximum(m.property) {
                    rec.base.init_level = *l;
                    Some(SheetField::VitalInit(i))
                } else {
                    rec.current = *l;
                    Some(SheetField::VitalCurrent(i))
                }
            }
            QualityValue::Skill(s) => {
                self.skills.insert(m.property, *s);
                Some(SheetField::Skill(m.property))
            }
            QualityValue::SkillLevel(l) => {
                self.skills
                    .entry(m.property)
                    .or_insert_with(fresh_skill)
                    .init_level = *l as u32;
                Some(SheetField::SkillInit(m.property))
            }
            QualityValue::SkillAc(a) => {
                let sac = SkillAdvancementClass::from_u32(*a)?;
                let sk = self.skills.entry(m.property).or_insert_with(fresh_skill);
                sk.training = sac;
                // §3.5: `Skill::SetSkillAdvancementClass` writes `_sac` **and
                // recomputes** the rank. A client that only stores the class here
                // is one `SkillAC` message away from a wrong rank.
                sk.ranks = skill_rank(xp, *a, sk.xp_spent) as u16;
                Some(SheetField::SkillAc(m.property))
            }
            _ => None,
        }
    }

    /// Does the sheet now hold what the message carried, in the slot and half the
    /// id names? The parity harness reads every accepted update back through this,
    /// which is what makes §3.2's pairing a gate rather than a comment.
    pub fn reads_back(&self, field: SheetField, m: &QualityUpdate) -> bool {
        let UpdateAction::Update(v) = &m.value else {
            return false;
        };
        match (field, v) {
            (SheetField::Attribute(i), QualityValue::Attribute(a)) => {
                self.attributes[i] == Some(*a)
            }
            (SheetField::AttributeInit(i), QualityValue::AttributeLevel(l)) => {
                self.attributes[i].map(|a| a.init_level) == Some(*l)
            }
            (SheetField::Vital(i), QualityValue::Attribute2nd(sa)) => self.vitals[i] == Some(*sa),
            (SheetField::VitalInit(i), QualityValue::Attribute2ndLevel(l)) => {
                self.vitals[i].map(|v| v.base.init_level) == Some(*l)
            }
            (SheetField::VitalCurrent(i), QualityValue::Attribute2ndLevel(l)) => {
                self.vitals[i].map(|v| v.current) == Some(*l)
            }
            (SheetField::Skill(id), QualityValue::Skill(s)) => self.skills.get(&id) == Some(s),
            (SheetField::SkillInit(id), QualityValue::SkillLevel(l)) => {
                self.skills.get(&id).map(|s| s.init_level) == Some(*l as u32)
            }
            (SheetField::SkillAc(id), QualityValue::SkillAc(a)) => {
                self.skills.get(&id).map(|s| s.training.to_u32()) == Some(*a)
            }
            _ => false,
        }
    }

    /// `AttributeCache::InqAttribute` (§3.2): `_level_from_cp + _init_level`.
    /// `None` when the slot is empty — every `Inq*` answers 0/false for an absent
    /// record and the panel renders `???` (§4.4), so the absence is modelled rather
    /// than flattened to a zero.
    pub fn attribute(&self, id: u32) -> Option<u32> {
        let a = self.attributes[attribute_slot(id)?]?;
        Some(a.ranks + a.init_level)
    }

    /// A vital's **current** value — the even id's half (§3.2). Note that the
    /// caller may pass either id of the pair: the record is one, and the *half* is
    /// what this method names.
    pub fn vital_current(&self, id: u32) -> Option<u32> {
        Some(self.vitals[vital_slot(id)?]?.current)
    }

    /// §3.3: **a vital's maximum is computed, not sent.**
    ///
    /// ```text
    /// max = SkillFormula(ATTRIBUTE_2ND_TABLE[slot]).Calculate(attr1, attr2)
    ///     + record._level_from_cp + record._init_level
    ///     + PropertyInt 379          (health only)
    ///     + 2 × PropertyInt 390      (health only, when positive — 11.6096, §3.3.2)
    /// ```
    ///
    /// Enchantments are the caller's to add (`EnchantAttribute2nd`, §3.3.2 — the
    /// registry is `ac-magic`'s, so `acre::inq` composes the two): this is the
    /// **raw** maximum, the one `InqAttribute2nd(id, raw = 1)` answers. `None` when
    /// the slot is empty or the formula's `_z` is zero (§4.5 — a failure, not a zero).
    pub fn vital_maximum(&self, id: u32, t: &Tables, props: &PropertyStore) -> Option<i64> {
        self.vital_maximum_over(id, t, props, &|a| self.attribute(a))
    }

    /// The same sum over a caller-supplied attribute reader — `InqAttribute(n, raw)` with the
    /// caller's flag (§3.3, A·R538): the HUD's `raw = 0` maximum reads the ENCHANTED attributes,
    /// which `acre::inq` supplies (the registry is `ac-magic`'s); `raw = 1` is [`Self::vital_maximum`].
    /// A missing attribute contributes 0.
    pub fn vital_maximum_over(
        &self,
        id: u32,
        t: &Tables,
        props: &PropertyStore,
        attribute: &dyn Fn(u32) -> Option<u32>,
    ) -> Option<i64> {
        let slot = vital_slot(id)?;
        let rec = self.vitals[slot]?;
        let f = t.vitals.slot_formula(slot)?;
        let base = f.calculate(
            attribute(f.attr1).unwrap_or(0),
            attribute(f.attr2).unwrap_or(0),
        )?;
        let bonus = if slot == 0 {
            let enlightenment = props.ints.get(&ENLIGHTENMENT).copied().unwrap_or(0);
            i64::from(props.ints.get(&MAX_HEALTH_BONUS).copied().unwrap_or(0))
                + if enlightenment > 0 {
                    2 * i64::from(enlightenment)
                } else {
                    0
                }
        } else {
            0
        };
        Some(i64::from(base) + i64::from(rec.base.ranks) + i64::from(rec.base.init_level) + bonus)
    }
}

/// `CACQualities::InqSkillLevel` (§3.8) — "your skill is N", which is
/// `_level_from_pp + _init_level` and nothing else.
pub fn skill_level(sheet: &CharacterSheet, id: u32) -> Option<u32> {
    let s = sheet.skills.get(&id)?;
    Some(u32::from(s.ranks) + s.init_level)
}

/// `CACQualities::InqSkillBaseLevel` (§3.8) — the `SkillBase` formula over the
/// attributes alone, which is the first of the three numbers a skill row renders.
/// `None` when the DAT does not name the skill, or the formula's `_z` is zero.
pub fn skill_base_level(sheet: &CharacterSheet, id: u32, t: &Tables) -> Option<i32> {
    let f = &t.skills.get(id)?.formula;
    f.calculate(
        sheet.attribute(f.attr1).unwrap_or(0),
        sheet.attribute(f.attr2).unwrap_or(0),
    )
}

/// §3.8: which of the skill page's four sections a skill falls in.
///
/// `0` specialized · `1` trained · `2` untrained · `3` everything else — a skill
/// the character has no record for, and an untrained skill the DAT says needs at
/// least `TRAINED` to be usable at all.
pub fn skill_section(sac: u32, min_level: u32) -> usize {
    match sac {
        3 => 0,
        2 => 1,
        1 if min_level <= 1 => 2,
        _ => 3,
    }
}

/// §3.8: the whole skill page — every `SkillBase` in the DAT (not every skill the
/// character has), routed into the four sections and sorted by name inside each.
///
/// The sort is `wcscmp` on the DAT's own name, i.e. by code unit, which for the
/// ASCII skill names is a plain byte order.
pub fn skill_page(sheet: &CharacterSheet, skills: &SkillTable) -> [Vec<u32>; 4] {
    let mut page: [Vec<(Vec<u8>, u32)>; 4] = Default::default();
    for (id, base) in &skills.skills {
        let sac = sheet.skills.get(id).map_or(0, |s| s.training.to_u32());
        page[skill_section(sac, base.min_level)].push((base.name.clone(), *id));
    }
    let mut out: [Vec<u32>; 4] = Default::default();
    for (section, sorted) in page.iter_mut().zip(out.iter_mut()) {
        section.sort();
        sorted.extend(section.iter().map(|(_, id)| *id));
    }
    out
}

/// The six ways the three DAT vital formulas could be assigned to the three
/// `AttributeCache` vital slots. `assignment[slot]` is the formula index —
/// `0` max health (Endurance/2), `1` max stamina (Endurance), `2` max mana (Self).
///
/// [`SPEC_ASSIGNMENT`] is §3.2's. The others exist so the pairing can be
/// **falsified** rather than asserted: see [`vital_assignment_violations`].
pub const VITAL_ASSIGNMENTS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

/// The index of §3.2's assignment in [`VITAL_ASSIGNMENTS`] — the identity.
pub const SPEC_ASSIGNMENT: usize = 0;

/// §6 `[C]`'s discrimination: for each of the six assignments, how many of this
/// character's three vitals hold a **current above their computed maximum**.
///
/// Only meaningful on a character with no enchantment at all, since an enchanted
/// maximum is legitimately above the raw one (§4.8) — which is exactly why §6
/// restricts the population rather than the rule. §3.2's assignment must score
/// zero and the other five must not; that is what makes the pairing read rather
/// than assumed.
pub fn vital_assignment_violations(
    cache: &AttributeCache,
    vitals: &Attribute2ndTable,
    health_bonus: i32,
) -> [u32; 6] {
    let attr = |id: u32| -> u32 {
        attribute_slot(id)
            .and_then(|i| cache.attributes[i])
            .map_or(0, |a| a.ranks + a.init_level)
    };
    let mut out = [0u32; 6];
    for (n, assignment) in VITAL_ASSIGNMENTS.iter().enumerate() {
        for (slot, rec) in cache.vitals.iter().enumerate() {
            let Some(rec) = rec else { continue };
            let formula = assignment[slot];
            let Some(f) = vitals.slot_formula(formula) else {
                continue;
            };
            let Some(base) = f.calculate(attr(f.attr1), attr(f.attr2)) else {
                continue;
            };
            // `PropertyInt 379` is health's term, so it travels with the health
            // identity rather than with the positional slot.
            let bonus = if formula == 0 {
                i64::from(health_bonus)
            } else {
                0
            };
            let max = i64::from(base)
                + i64::from(rec.base.ranks)
                + i64::from(rec.base.init_level)
                + bonus;
            if i64::from(rec.current) > max {
                out[n] += 1;
            }
        }
    }
    out
}

fn zero_attribute() -> Attribute {
    Attribute {
        ranks: 0,
        init_level: 0,
        xp_spent: 0,
    }
}

fn zero_vital() -> SecondaryAttribute {
    SecondaryAttribute {
        base: zero_attribute(),
        current: 0,
    }
}

/// §3.4: `SetSkillLevel` / `SetSkillAC` on a skill the character does not have
/// insert a fresh `Skill` whose every other field is zero — **including
/// `_sac = 0 Undef`**, which is not a legal `SKILL_ADVANCEMENT_CLASS` and which
/// `Skill::SanityCheck` will later rewrite to `1 Untrained`.
///
/// `version` is the one exception, and it is not a field: it is the high half of
/// the wire's first word (`qualities.md` §3.6.2), so a record this client creates
/// carries the current form rather than marking itself pre-revamp.
fn fresh_skill() -> Skill {
    Skill {
        ranks: 0,
        version: 1,
        training: SkillAdvancementClass::Undef,
        xp_spent: 0,
        init_level: 0,
        resistance_of_last_check: 0,
        last_used_time_wire: 0.0,
        last_used_time: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::charsheet::{SkillBase, SkillFormula};
    use ac_object::store::PropertyValue;

    fn tables() -> Tables {
        Tables {
            vitals: Attribute2ndTable {
                formulas: [
                    // 1 Maximum Health = Endurance / 2
                    SkillFormula {
                        w: 0,
                        x: 1,
                        y: 0,
                        z: 2,
                        attr1: 2,
                        attr2: 0,
                    },
                    // 3 Maximum Stamina = Endurance
                    SkillFormula {
                        w: 0,
                        x: 1,
                        y: 0,
                        z: 1,
                        attr1: 2,
                        attr2: 0,
                    },
                    // 5 Maximum Mana = Self
                    SkillFormula {
                        w: 0,
                        x: 1,
                        y: 0,
                        z: 1,
                        attr1: 6,
                        attr2: 0,
                    },
                ],
            },
            skills: SkillTable {
                table_size: 0x40,
                skills: vec![
                    (6, skill_base("Melee Defense", 1, [0, 1, 1, 3, 4, 1])),
                    (14, skill_base("Alchemy", 2, [0, 1, 1, 3, 5, 6])),
                    (45, skill_base("Void Magic", 2, [0, 1, 1, 3, 5, 6])),
                ],
            },
            xp: ExperienceTable {
                max_attribute: 2,
                max_attribute_2nd: 2,
                max_trained: 2,
                max_specialized: 2,
                max_level: 2,
                attribute: vec![0, 10, 40],
                attribute_2nd: vec![0, 20, 80],
                trained: vec![0, 30, 90],
                specialized: vec![0, 15, 25],
                level: vec![0, 100, 300],
                credit: vec![0, 1, 2],
            },
        }
    }

    fn skill_base(name: &str, min_level: u32, f: [u32; 6]) -> SkillBase {
        SkillBase {
            description: b"d".to_vec(),
            name: name.as_bytes().to_vec(),
            icon: 0,
            trained_cost: 4,
            specialized_cost: 8,
            category: 1,
            chargen_use: 1,
            min_level,
            formula: SkillFormula {
                w: f[0],
                x: f[1],
                y: f[2],
                z: f[3],
                attr1: f[4],
                attr2: f[5],
            },
            upper_bound: 1.0,
            lower_bound: 0.0,
            learn_mod: 1.0,
        }
    }

    fn attr(ranks: u32, init: u32, xp: u32) -> Attribute {
        Attribute {
            ranks,
            init_level: init,
            xp_spent: xp,
        }
    }

    fn msg(opcode: u32, property: u32, v: QualityValue) -> QualityUpdate {
        QualityUpdate {
            opcode,
            sequence: 1,
            object: None,
            property,
            value: UpdateAction::Update(v),
        }
    }

    /// §3.2, the whole item in one test: an **odd** id writes the maximum half of
    /// its vital and an **even** id the current half, and the two ids land in the
    /// *same* record.
    #[test]
    fn the_odd_id_is_the_maximum_and_the_even_id_the_current() {
        let t = tables();
        let mut s = CharacterSheet::new();
        for (id, value) in [(3u32, 111u32), (4, 77)] {
            let m = msg(
                opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL,
                id,
                QualityValue::Attribute2ndLevel(value),
            );
            let f = s.apply(&m, &t.xp).expect("a sheet field");
            assert!(s.reads_back(f, &m), "id {id} did not read back");
        }
        let stamina = s.vitals[1].expect("one record holds both halves");
        assert_eq!(stamina.base.init_level, 111, "the ODD id is the maximum");
        assert_eq!(stamina.current, 77, "the EVEN id is the current");
        assert_eq!(s.vitals[0], None, "health was never touched");
        assert_eq!(s.vitals[2], None, "mana was never touched");
        assert_eq!(s.vital_current(4), Some(77));
        assert_eq!(s.vital_current(3), Some(77), "either id names the record");
    }

    /// The pairing, falsified: the sheet's own map must be the one that reads
    /// back. Swapping odd and even makes the 96 %-of-traffic current write land in
    /// `_init_level`, and the read-back is what notices.
    #[test]
    fn a_swapped_pairing_fails_the_read_back() {
        let t = tables();
        let mut s = CharacterSheet::new();
        let m = msg(
            opcode::PRIVATE_UPDATE_ATTRIBUTE_2ND_LEVEL,
            2,
            QualityValue::Attribute2ndLevel(42),
        );
        s.apply(&m, &t.xp).expect("a sheet field");
        assert!(s.reads_back(SheetField::VitalCurrent(0), &m));
        assert!(
            !s.reads_back(SheetField::VitalInit(0), &m),
            "the even id must NOT have written the maximum half"
        );
    }

    /// §3.4: the four `*Level` forms all write an `_init_level` and none of them
    /// writes a rank.
    #[test]
    fn the_level_forms_write_init_level() {
        let t = tables();
        let mut s = CharacterSheet::new();
        s.attributes[1] = Some(attr(7, 100, 40));
        let m = msg(
            opcode::PRIVATE_UPDATE_ATTRIBUTE_LEVEL,
            2,
            QualityValue::AttributeLevel(55),
        );
        let f = s.apply(&m, &t.xp).unwrap();
        assert!(s.reads_back(f, &m));
        let a = s.attributes[1].unwrap();
        assert_eq!(a.init_level, 55);
        assert_eq!(a.ranks, 7, "the rank field is untouched");
        assert_eq!(a.xp_spent, 40);
        assert_eq!(s.attribute(2), Some(62));
    }

    /// §3.4/§4.4: a `*Level` or `*AC` message for a record the character does not
    /// have **creates** it, zeroed, rather than dropping the message — and the
    /// fresh skill's `_sac` is `0 Undef`, which is not a legal class.
    #[test]
    fn a_missing_record_is_created_not_dropped() {
        let t = tables();
        let mut s = CharacterSheet::new();
        let m = msg(
            opcode::PRIVATE_UPDATE_SKILL_LEVEL,
            14,
            QualityValue::SkillLevel(5),
        );
        let f = s.apply(&m, &t.xp).unwrap();
        assert!(s.reads_back(f, &m));
        let sk = s.skills[&14];
        assert_eq!(sk.init_level, 5);
        assert_eq!(sk.training, SkillAdvancementClass::Undef);
        assert_eq!(sk.ranks, 0);
        assert_eq!(sk.xp_spent, 0);
    }

    /// §3.5: `SetSkillAC` writes the class **and recomputes the rank** off the XP
    /// curve. The two curves differ, so the same spent XP gives a different rank.
    #[test]
    fn setting_the_advancement_class_recomputes_the_rank() {
        let t = tables();
        let mut s = CharacterSheet::new();
        s.skills.insert(
            14,
            Skill {
                ranks: 0,
                version: 1,
                training: SkillAdvancementClass::Untrained,
                xp_spent: 30,
                init_level: 5,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        let trained = msg(
            opcode::PRIVATE_UPDATE_SKILL_AC,
            14,
            QualityValue::SkillAc(2),
        );
        let f = s.apply(&trained, &t.xp).unwrap();
        assert!(s.reads_back(f, &trained));
        assert_eq!(s.skills[&14].ranks, 1, "trained[30] is rank 1");

        let spec = msg(
            opcode::PRIVATE_UPDATE_SKILL_AC,
            14,
            QualityValue::SkillAc(3),
        );
        s.apply(&spec, &t.xp).unwrap();
        assert_eq!(s.skills[&14].ranks, 2, "specialized[30] is rank 2");

        let untrained = msg(
            opcode::PRIVATE_UPDATE_SKILL_AC,
            14,
            QualityValue::SkillAc(1),
        );
        s.apply(&untrained, &t.xp).unwrap();
        assert_eq!(s.skills[&14].ranks, 0, "an untrained skill has no curve");
        assert_eq!(skill_level(&s, 14), Some(5));
    }

    /// §3.3: the maximum is the formula plus the record's own ranks and init, plus
    /// `PropertyInt 379` — and **only** for health.
    #[test]
    fn a_vital_maximum_is_computed_from_the_attributes() {
        let t = tables();
        let mut s = CharacterSheet::new();
        s.attributes[1] = Some(attr(100, 100, 0)); // Endurance 200
        s.attributes[5] = Some(attr(50, 100, 0)); // Self 150
        for i in 0..3 {
            s.vitals[i] = Some(SecondaryAttribute {
                base: attr(10, 5, 0),
                current: 1,
            });
        }
        let mut props = PropertyStore::new();
        props.set(MAX_HEALTH_BONUS, PropertyValue::Int(20));

        // Endurance/2 = 100, + 10 ranks + 5 init + the 379 bonus.
        assert_eq!(s.vital_maximum(1, &t, &props), Some(135));
        // Endurance = 200, + 15, and NO bonus.
        assert_eq!(s.vital_maximum(3, &t, &props), Some(215));
        // Self = 150, + 15.
        assert_eq!(s.vital_maximum(5, &t, &props), Some(165));
        // Either id of a pair names the same record and the same maximum.
        assert_eq!(s.vital_maximum(2, &t, &props), Some(135));
    }

    /// §6 `[C]`'s discrimination, in miniature: a character whose three vitals are
    /// full satisfies the spec's assignment and violates the ones that hand a slot
    /// the wrong formula.
    #[test]
    fn the_wrong_slot_assignment_is_discriminated() {
        let t = tables();
        let cache = AttributeCache {
            mask: 0x1FF,
            attributes: [
                Some(attr(0, 100, 0)),
                Some(attr(0, 200, 0)), // Endurance 200
                Some(attr(0, 100, 0)),
                Some(attr(0, 100, 0)),
                Some(attr(0, 100, 0)),
                Some(attr(0, 150, 0)), // Self 150
            ],
            vitals: [
                // health: max = 200/2 = 100, full
                Some(SecondaryAttribute {
                    base: attr(0, 0, 0),
                    current: 100,
                }),
                // stamina: max = 200, full
                Some(SecondaryAttribute {
                    base: attr(0, 0, 0),
                    current: 200,
                }),
                // mana: max = 150, full
                Some(SecondaryAttribute {
                    base: attr(0, 0, 0),
                    current: 150,
                }),
            ],
        };
        let v = vital_assignment_violations(&cache, &t.vitals, 0);
        assert_eq!(v[SPEC_ASSIGNMENT], 0, "§3.2's assignment must fit");
        assert!(
            v.iter()
                .enumerate()
                .all(|(i, n)| i == SPEC_ASSIGNMENT || *n > 0),
            "every wrong assignment must violate: {v:?}"
        );
    }

    /// §3.8: the page is driven by the **DAT**, so a skill the character has no
    /// record for still gets a row — in the fourth section.
    #[test]
    fn the_skill_page_is_driven_by_the_dat() {
        let t = tables();
        let mut s = CharacterSheet::new();
        s.skills.insert(
            6,
            Skill {
                ranks: 1,
                version: 1,
                training: SkillAdvancementClass::Specialized,
                xp_spent: 30,
                init_level: 10,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        let page = skill_page(&s, &t.skills);
        assert_eq!(page[0], vec![6], "specialized");
        assert!(page[1].is_empty(), "trained");
        assert!(page[2].is_empty(), "untrained and usable");
        // Alchemy and Void Magic both need TRAINED and the character has neither
        // a record nor the class, so both fall through -- alphabetically.
        assert_eq!(page[3], vec![14, 45]);
        assert_eq!(skill_section(1, 2), 3, "untrained but unusable");
        assert_eq!(skill_section(1, 1), 2);
    }

    /// The `SkillBase` formula over the attributes alone (§3.8's first number),
    /// and the DAT's own absence for a skill it does not name.
    #[test]
    fn the_skill_base_level_uses_both_driving_attributes() {
        let t = tables();
        let mut s = CharacterSheet::new();
        s.attributes[3] = Some(attr(0, 100, 0)); // Coordination
        s.attributes[0] = Some(attr(0, 50, 0)); // Strength
                                                // Melee Defense: (Coordination + Strength) / 3 = 50
        assert_eq!(skill_base_level(&s, 6, &t), Some(50));
        assert_eq!(skill_base_level(&s, 9, &t), None, "not in the DAT");
    }

    /// Seeding from the login blob, and then resolving a store the registry drove.
    #[test]
    fn a_store_the_registry_drove_resolves_into_the_same_slots() {
        let t = tables();
        let mut q = AcQualities {
            attributes: Some(AttributeCache {
                mask: 0x1FF,
                attributes: [Some(attr(1, 2, 10)); 6],
                vitals: [Some(SecondaryAttribute {
                    base: attr(1, 2, 20),
                    current: 3,
                }); 3],
            }),
            ..AcQualities::default()
        };
        // What `ac_object::registry` records "exactly as sent" and refuses to
        // interpret: an odd and an even vital id, and an advancement class.
        q.vital_levels.insert(5, 99);
        q.vital_levels.insert(6, 4);
        q.skill_advancement.insert(14, 2);

        let s = CharacterSheet::from_qualities(&q, &t.xp);
        let mana = s.vitals[2].unwrap();
        assert_eq!(
            mana.base.init_level, 99,
            "the odd id resolved to the maximum"
        );
        assert_eq!(mana.current, 4, "the even id resolved to the current");
        assert_eq!(s.vitals[0].unwrap().current, 3, "health untouched");
        assert_eq!(s.skills[&14].training, SkillAdvancementClass::Trained);
    }

    /// The fourteen opcodes, and nothing else.
    #[test]
    fn the_sheet_opcodes_are_the_fourteen() {
        assert_eq!(SHEET_OPCODES.len(), 14);
        for op in SHEET_OPCODES {
            assert!(CharacterSheet::is_sheet_opcode(op));
        }
        for op in [0x02CD, 0x02D9, 0x02DC, 0x02EB, 0xF7B0] {
            assert!(!CharacterSheet::is_sheet_opcode(op), "{op:#06x}");
        }
    }
}

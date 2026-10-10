//! The spellbook — the two DAT tables of `specs/dat/spell.md` turned into the
//! layer the rest of the client asks questions of.
//!
//! [`SpellBook::new`] takes the parsed records from `ac-dat` and does the three
//! things a caller would otherwise have to remember to do: un-swap every stored
//! string (§3.8 step 1), derive each spell's own key and decrypt its eight slots
//! (§3.8 steps 2-3), and key both tables by id. Everything it exposes is
//! therefore already de-obfuscated; the raw records stay reachable as
//! [`Spell::base`] for anything that needs the bytes.
//!
//! No I/O: the caller decides which container to read and when, which is the
//! same split `ac-dat` keeps.

use crate::enums::{ComponentCategory, ComponentType, School, SpellType};
use crate::formula::{decrypt, formula_key, Formula};
use crate::text::text;
use ac_dat::spell::{SpellBase, SpellComponentBase, SpellComponentTable, SpellTable, GESTURE_NONE};
use ac_types::DataId;
use std::collections::BTreeMap;

/// One spell component ("Lead Scarab"), with its stored strings decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct Component {
    /// The SCID — the key of SPELLCOMPONENT_TABLE, and what a formula slot
    /// holds. **Not** the WCID of the object in your pack (`enums.md` §7.3).
    pub scid: u32,
    pub name: String,
    /// `None` for a value outside the dense 0..6 ordinal.
    pub category: Option<ComponentCategory>,
    /// `None` for a value outside the dense 0..7 ordinal.
    pub comp_type: Option<ComponentType>,
    pub icon: DataId,
    /// The motion-command id, or `None` for the `0x80000000` sentinel. 139 of
    /// the 163 retail components have none, and the 24 that do are exactly the
    /// 24 with a non-zero [`Component::time`].
    pub gesture: Option<u32>,
    /// Gesture duration in seconds. How it is played, and how it relates to the
    /// animation clock, is 8.2's — this layer only carries it.
    pub time: f32,
    /// The spoken spell word ("Malar"). Empty on all but 50 components.
    pub text: String,
    /// Component-destruction modifier.
    pub cdm: f32,
}

impl Component {
    fn new(scid: u32, raw: &SpellComponentBase) -> Component {
        Component {
            scid,
            name: text(&raw.name),
            category: ComponentCategory::from_raw(raw.category),
            comp_type: ComponentType::from_raw(raw.comp_type),
            icon: raw.icon_id,
            gesture: (raw.gesture != GESTURE_NONE).then_some(raw.gesture),
            time: raw.time,
            text: text(&raw.text),
            cdm: raw.cdm,
        }
    }
}

/// `GetAppropriateSpellFormula`'s school switch (`ui/augmentations.md` §2): the
/// Infused augmentation `PropertyInt` for `_school` — 1 War 297, 2 Life 296,
/// 3 Item 295, 4 Creature 294, 5 Void 328; `None` outside 1..5.
pub fn infused_augmentation(school: u32) -> Option<u32> {
    Some(match school {
        1 => 297,
        2 => 296,
        3 => 295,
        4 => 294,
        5 => 328,
        _ => return None,
    })
}

/// What `GetAppropriateSpellFormula` reads off the player (`dat/spell.md` §3.9), per
/// school by `_school` − 1 (1 War … 5 Void).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FormulaInputs {
    /// Arm 1: the player's weenie object exists.
    pub player_object: bool,
    /// Arm 2: the school's Infused augmentation `PropertyInt` ([`infused_augmentation`]),
    /// absent = 0.
    pub infused: [i32; 5],
    /// Arm 3: `MagicPackIsOwned(focus WCID)` — the school's focus (DAT `0x27000003`) is an
    /// object in the player's `_containersList` (the slots only, no recursion).
    pub focus_in_slot: [bool; 5],
    /// Arms 1 / 4: `compute_hash(account name)` over the plain name the session logged in with.
    pub account_hash: u32,
}

/// One spell, de-obfuscated. `base` is the record exactly as stored; every
/// other field is derived from it.
#[derive(Debug, Clone, PartialEq)]
pub struct Spell {
    /// The SPELL_TABLE key. The same id the network protocol uses — and, on
    /// every retail record, the id inside the `MetaSpell` too.
    pub id: u32,
    pub name: String,
    pub desc: String,
    /// §3.8: the per-spell key, derived from this record's own two strings.
    /// Exposed because a formula that fails to resolve is diagnosed here.
    pub key: u32,
    /// The decrypted component list.
    pub formula: Formula,
    /// The stored record, obfuscated fields and all.
    pub base: SpellBase,
}

impl Spell {
    fn new(id: u32, base: SpellBase) -> Spell {
        let key = formula_key(&base.name, &base.desc);
        Spell {
            id,
            name: text(&base.name),
            desc: text(&base.desc),
            key,
            formula: decrypt(&base.comps, key),
            base,
        }
    }

    /// `None` for a `_school` outside 1..5 — which no retail record has, and
    /// which the client itself would print as "None".
    pub fn school(&self) -> Option<School> {
        School::from_raw(self.base.school)
    }

    /// The `MetaSpell` tag. Always `Some` for a record that loaded at all:
    /// `ac-dat` rejects the tags `Spell::BuildSpell` has no case for.
    pub fn spell_type(&self) -> Option<SpellType> {
        SpellType::from_raw(self.base.meta_spell.spell_type)
    }

    /// `ClientMagicSystem::GetAppropriateSpellFormula` (`dat/spell.md` §3.9, A·R360) — the
    /// component list the spellbook and the cast check walk. The four arms in byte order:
    /// no player weenie object → the customized formula; the school's Infused augmentation
    /// `> 0` → [`Formula::scarab_only`]; the school's focus in one of the player's container
    /// slots → the same scarab-only formula; otherwise [`Formula::customized`] keyed on the
    /// ACCOUNT name. A `_school` outside 1..5 skips both scarab tests.
    pub fn appropriate_formula(&self, f: &FormulaInputs) -> Formula {
        let customized = self
            .formula
            .customized(self.base.formula_version, f.account_hash);
        if !f.player_object {
            return customized;
        }
        let school = self.base.school as usize;
        if (1..=5).contains(&school) && (f.infused[school - 1] > 0 || f.focus_in_slot[school - 1]) {
            return self.formula.scarab_only();
        }
        customized
    }

    /// The Skill a cast of this spell trains (`InqSkillForSpell`), 0 for a
    /// school the client does not name.
    pub fn skill_id(&self) -> u32 {
        self.school().map_or(0, School::skill_id)
    }

    /// §3.4: `range = _base_range_constant + _base_range_mod × level`, stated
    /// literally.
    pub fn range_at(&self, level: f32) -> f32 {
        self.base.base_range_constant + self.base.base_range_mod * level
    }

    /// `CSpellBase::InqTargetType` (`ui/panels.md` §6.4.2.2 (d), correcting §3.10's
    /// fallback): the formula's targeting type when it is `Complete`, else **0** —
    /// untargeted. `_non_component_target_type` is never read. Every retail spell is
    /// complete, so the difference is invisible on retail data.
    pub fn target_type(&self) -> u32 {
        if self.formula.complete() {
            self.formula.targeting_type()
        } else {
            0
        }
    }

    /// Whether a `SpellIndex` bit is set on this spell.
    pub fn has_flag(&self, bit: u32) -> bool {
        self.base.bitfield & bit != 0
    }
}

/// The two magic tables, keyed and de-obfuscated.
#[derive(Debug, Clone, PartialEq)]
pub struct SpellBook {
    spells: BTreeMap<u32, Spell>,
    components: BTreeMap<u32, Component>,
    /// Equipment sets: set id → tiers, carried through unchanged from §3.7.
    sets: BTreeMap<u32, ac_dat::spell::SpellSet>,
}

impl SpellBook {
    /// Builds the book from the two parsed records. Consumes them: every field
    /// is either moved in or derived, and keeping a second copy of a 1.4 MB
    /// record around is exactly the kind of thing that never gets noticed.
    pub fn new(spells: SpellTable, components: SpellComponentTable) -> SpellBook {
        SpellBook {
            spells: spells
                .spells
                .into_iter()
                .map(|(id, base)| (id, Spell::new(id, base)))
                .collect(),
            components: components
                .components
                .into_iter()
                .map(|(scid, raw)| (scid, Component::new(scid, &raw)))
                .collect(),
            sets: spells.sets.into_iter().collect(),
        }
    }

    pub fn spell(&self, id: u32) -> Option<&Spell> {
        self.spells.get(&id)
    }

    pub fn component(&self, scid: u32) -> Option<&Component> {
        self.components.get(&scid)
    }

    pub fn set(&self, id: u32) -> Option<&ac_dat::spell::SpellSet> {
        self.sets.get(&id)
    }

    pub fn spells(&self) -> impl Iterator<Item = &Spell> {
        self.spells.values()
    }

    pub fn components(&self) -> impl Iterator<Item = &Component> {
        self.components.values()
    }

    pub fn sets(&self) -> impl Iterator<Item = (u32, &ac_dat::spell::SpellSet)> {
        self.sets.iter().map(|(&k, v)| (k, v))
    }

    pub fn spell_count(&self) -> usize {
        self.spells.len()
    }

    pub fn component_count(&self) -> usize {
        self.components.len()
    }

    /// The components a spell actually needs, in cast order — the send path's
    /// question, and the only direction that has an answer (§4).
    ///
    /// `Err(scid)` names the first slot that does not resolve in this book. No
    /// retail spell produces one, and a `Some`-shaped API would let that pass
    /// silently.
    pub fn resolve(&self, formula: &Formula) -> Result<Vec<&Component>, u32> {
        formula
            .components()
            .iter()
            .map(|&scid| self.component(scid).ok_or(scid))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::spell::{MetaSpell, MetaSpellTail};

    fn swap(s: &str) -> Vec<u8> {
        s.bytes().map(|b| b.rotate_left(4)).collect()
    }

    fn component(name: &str, category: u32, comp_type: u32, gesture: u32) -> SpellComponentBase {
        SpellComponentBase {
            name: swap(name),
            category,
            icon_id: DataId(0x0600_0001),
            comp_type,
            gesture,
            time: 0.0,
            text: swap(""),
            cdm: 0.0,
        }
    }

    fn spell_1() -> SpellBase {
        SpellBase {
            name: swap("Strength Other I"),
            desc: swap("Increases the target's Strength by 10 points."),
            school: 4,
            icon_id: DataId(0x0600_0002),
            category: 152,
            bitfield: crate::enums::SPELL_INDEX_BENEFICIAL,
            base_mana: 30,
            base_range_constant: 12.0,
            base_range_mod: 2.0,
            power: 1,
            spell_economy_mod: 1.0,
            formula_version: 1,
            component_loss: 0.06,
            meta_spell: MetaSpell {
                spell_type: 1,
                spell_id: 1,
                tail: MetaSpellTail::Enchantment {
                    duration: 300.0,
                    degrade_modifier: 0.0,
                    degrade_limit: 0.0,
                },
            },
            comps: [
                0x1A75_BFF8,
                0x1A75_BFFE,
                0x1A75_C018,
                0x1A75_C023,
                0x1A75_C028,
                0,
                0,
                0,
            ],
            caster_effect: 0,
            target_effect: 0,
            fizzle_effect: 0,
            recovery_interval: 0.0,
            recovery_amount: 0.0,
            display_order: 1,
            non_component_target_type: 0,
            mana_mod: 2,
        }
    }

    fn book() -> SpellBook {
        let table = SpellTable {
            table_size: 0x2000,
            spells: vec![(1, spell_1())],
            set_bucket_size_index: 1,
            sets: vec![],
        };
        let comps = SpellComponentTable {
            table_size: 0x100,
            components: vec![
                (1, component("Lead Scarab", 0, 1, GESTURE_NONE)),
                (7, component("Hyssop", 1, 2, GESTURE_NONE)),
                (33, component("Powdered Moonstone", 2, 3, GESTURE_NONE)),
                (44, component("Realgar", 3, 4, GESTURE_NONE)),
                (49, component("Poplar Talisman", 4, 5, 0x4000_0001)),
            ],
        };
        SpellBook::new(table, comps)
    }

    /// The whole §3.8 pipeline through the public surface: stored bytes in,
    /// readable name and five named components out.
    #[test]
    fn the_book_de_obfuscates_a_spell_end_to_end() {
        let b = book();
        let s = b.spell(1).unwrap();
        assert_eq!(s.name, "Strength Other I");
        assert_eq!(s.desc, "Increases the target's Strength by 10 points.");
        assert_eq!(s.key, 0x1A75_BFF7);
        assert_eq!(s.formula.components(), &[1, 7, 33, 44, 49]);
        assert_eq!(s.school(), Some(School::Creature));
        assert_eq!(s.skill_id(), 0x1F);
        assert_eq!(s.spell_type(), Some(SpellType::Enchantment));
        assert_eq!(s.target_type(), crate::enums::TYPE_CREATURE);
        assert!(s.has_flag(crate::enums::SPELL_INDEX_BENEFICIAL));
        assert!(!s.has_flag(crate::enums::SPELL_INDEX_SELF_TARGETED));
        assert_eq!(s.range_at(1.0), 14.0);

        let names: Vec<&str> = b
            .resolve(&s.formula)
            .unwrap()
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "Lead Scarab",
                "Hyssop",
                "Powdered Moonstone",
                "Realgar",
                "Poplar Talisman"
            ]
        );
    }

    /// An unresolvable slot names itself instead of vanishing.
    #[test]
    fn resolve_reports_the_slot_that_failed() {
        let b = book();
        let f = Formula {
            comps: [1, 999, 0, 0, 0, 0, 0, 0],
        };
        assert_eq!(b.resolve(&f), Err(999));
    }

    /// The `0x80000000` sentinel is "no gesture", not a gesture id.
    #[test]
    fn the_gesture_sentinel_becomes_none() {
        let b = book();
        assert_eq!(b.component(1).unwrap().gesture, None);
        assert_eq!(b.component(49).unwrap().gesture, Some(0x4000_0001));
    }
}

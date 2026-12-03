//! `CACQualities::Inq*` over the live stores — the M9 sheet (`ac-character`), the
//! M8 enchantment registry (`ac-magic`) and the player's properties — composed
//! here because neither crate may read the other (client/CLAUDE.md's dependency
//! rule). Item RV1, A·R153:
//!
//! - `EnchantAttribute2nd` (`types/character.md` §3.3.2) — the vital pass: the
//!   Enchantable filter, vitae first, the maxima only;
//! - `EnchantSkill` (§3.8.1) — the skill pass: vitae first, a floor at zero;
//! - `InqLoad` (`world/inventory.md` §3.13) and `InqRunRate`
//!   (`physics/movement.md` §3.5).
//!
//! `EnchantAttribute` (a primary attribute, §3.3.1) takes NO vitae and is
//! [`crate::panels::enchanted_attribute`].

use ac_character::{vital_is_maximum, CharacterSheet, Tables, ENLIGHTENMENT};
use ac_magic::registry::EnchantmentRegistry;
use ac_magic::vocab::enchantment_type as t;
use ac_object::PropertyStore;
use ac_proto::magicevents::Enchantment;

use crate::panels::{burden_load, enchanted_attribute, encumbrance_capacity};

/// `SKILL` `0x18` Run — the skill `InqRunRate` sums (`movement.md` §3.5).
pub const RUN_SKILL: u32 = 0x18;
/// `Jump`, `types/enums.md`'s skill table row 22.
pub const JUMP_SKILL: u32 = 22;
/// `PropertyInt 365`: `InqSkill` adds it after the ranks, when positive (§3.8).
pub const SKILL_TERM_365: u32 = 365;
/// `PropertyInt 326`: `+5` after the pass, when positive (§3.8.1).
pub const SKILL_PLUS_FIVE_326: u32 = 326;
/// `PropertyInt 344`: `+ 2 ×` it after the pass, for a Specialized skill (§3.8.1).
pub const SKILL_SPECIALIZED_344: u32 = 344;
/// `PropertyInt 5 EncumbranceVal` — `InqLoad`'s burden (§3.13).
pub const ENCUMBRANCE_VAL: u32 = 5;
/// `PropertyInt 0xE6` (230) — `InqLoad`'s carrying-capacity augmentations (§3.13).
pub const CARRY_AUGS: u32 = 0xE6;
/// §3.13: `InqLoad` preloads Strength's out-slot with 10, the missing-attribute
/// fallback.
const INQ_LOAD_STRENGTH_FALLBACK: u32 = 10;

/// §3.3.2 step 1, the Enchantable filter: `QUALITY_FILTER` `0x0E010001`
/// ("Enchantable", DID map 3's enum `0x10000002`) admits Attribute_2nd ids 1, 3
/// and 5 only — the three maxima — in both DAT sets (`[D1]`, to exact
/// consumption). Every other id leaves the pass untouched.
pub const ENCHANTABLE_ATTRIBUTE_2ND: [u32; 3] = [1, 3, 5];

/// `InqSkill`'s augmentation switch (`types/enums.md` §8.4.1, A·R160): the
/// `PropertyInt` whose positive value gives skill `skill` a flat `+10` —
/// **300** melee (41, 44, 45, 46, 49), **301** missile (47), **302** magic (31,
/// 32, 33, 34, 43). The switch's domain is ids 31–49 and a skill is in at most
/// one group; every other id takes nothing.
pub fn augmentation_group(skill: u32) -> Option<u32> {
    match skill {
        41 | 44 | 45 | 46 | 49 => Some(300),
        47 => Some(301),
        31 | 32 | 33 | 34 | 43 => Some(302),
        _ => None,
    }
}

/// A sheet row's colour index (`types/character.md` §3.7.1, `ui/widgets.md`
/// §4.6): **1** (green) when `compared` is greater than `raw`, **2** (red) when
/// less, **0** when equal.
pub fn colour_index(raw: i64, compared: i64) -> u32 {
    match compared.cmp(&raw) {
        std::cmp::Ordering::Greater => 1,
        std::cmp::Ordering::Less => 2,
        std::cmp::Ordering::Equal => 0,
    }
}

/// A registry holding one vitae record of `value` — for tests that need a
/// penalty (`messages-inbound.md` §3.12.7's `0x029A` at layer 0).
#[cfg(test)]
pub(crate) fn vitae_registry(value: f32) -> EnchantmentRegistry {
    let mut reg = EnchantmentRegistry::new();
    reg.update(&Enchantment {
        id: 0x0000_029A,
        category: 204,
        version: 1,
        power_level: 1,
        start_time_wire: -1.0,
        duration: -1.0,
        caster: 0x5000_0001,
        degrade_modifier: 0.0,
        degrade_limit: 0.0,
        last_time_degraded_wire: 0.0,
        start_time: 0.0,
        last_time_degraded: 0.0,
        stat_mod: ac_proto::magicevents::StatMod {
            kind: t::VITAE | t::MULTIPLICATIVE | t::ADDITIVE_DEGRADE | t::SECOND_ATT | t::SKILL,
            key: 0,
            value,
        },
        spell_set_id: Some(0),
    });
    reg
}

/// `Enchantment::Enchant(float&)` (§3.3.1 step 3): type bit 15 `Additive` adds
/// `_smod.val`, else bit 14 `Multiplicative` multiplies by it; the result is
/// stored back as a float.
pub fn enchant(e: &Enchantment, v: f32) -> f32 {
    if e.stat_mod.kind & t::ADDITIVE != 0 {
        v + e.stat_mod.value
    } else if e.stat_mod.kind & t::MULTIPLICATIVE != 0 {
        v * e.stat_mod.value
    } else {
        v
    }
}

/// `CullEnchantmentsFromList` over `_mult_list` then `_add_list` (§3.3.1 step 2):
/// §3.8.1's match — `MultipleStat`, then the key, then the attack / defense
/// predicates (A·R376) — with the same-category duel against what is gathered
/// ([`EnchantmentRegistry::cull`], the one walk all three passes share).
pub(crate) fn survivors(reg: &EnchantmentRegistry, mask: u32, key: u32) -> Vec<Enchantment> {
    reg.cull(mask, key)
}

/// `CEnchantmentRegistry::EnchantAttribute2nd` (`types/character.md` §3.3.2): for
/// an Enchantable id (1/3/5), the raw sum as an f32 (unsigned), **vitae** (the
/// `_vitae` record applied directly), then the `SecondAtt` survivors, multipliers
/// then additives; floored at 1.0 (raw < 5) or 5.0; `+ 0.5` and truncated. Any
/// other id — the three currents — is returned untouched.
pub fn enchant_attribute_2nd(raw: u32, id: u32, reg: &EnchantmentRegistry) -> u32 {
    if !ENCHANTABLE_ATTRIBUTE_2ND.contains(&id) {
        return raw;
    }
    let mut v = raw as f32;
    if let Some(vitae) = reg.vitae() {
        v = enchant(vitae, v);
    }
    for e in survivors(reg, t::SECOND_ATT, id) {
        v = enchant(&e, v);
    }
    let floor = if raw < 5 { 1.0f32 } else { 5.0f32 };
    (v.max(floor) + 0.5) as u32
}

/// `CEnchantmentRegistry::EnchantSkill` (`types/character.md` §3.8.1): the level
/// as an f32 (signed), **vitae**, then the `Skill` survivors, multipliers then
/// additives — no quality filter; a result `≤ 0.5` becomes 0; `+ 0.5` and truncated.
pub fn enchant_skill(level: i32, id: u32, reg: &EnchantmentRegistry) -> i32 {
    let mut v = level as f32;
    if let Some(vitae) = reg.vitae() {
        v = enchant(vitae, v);
    }
    for e in survivors(reg, t::SKILL, id) {
        v = enchant(&e, v);
    }
    if v <= 0.5 {
        v = 0.0;
    }
    (v + 0.5) as i32
}

/// The player's `CACQualities`, as the four stores this client keeps it in.
pub struct Qualities<'a> {
    pub sheet: &'a CharacterSheet,
    pub tables: &'a Tables,
    pub props: &'a PropertyStore,
    pub reg: &'a EnchantmentRegistry,
}

impl Qualities<'_> {
    fn int(&self, id: u32) -> i32 {
        self.props.ints.get(&id).copied().unwrap_or(0)
    }

    /// `InqAttribute(id, raw = 0)` — the enchanted attribute (§3.3.1, no vitae).
    /// `None` for an absent record (§4.4).
    pub fn inq_attribute(&self, id: u32) -> Option<u32> {
        self.sheet
            .attribute(id)
            .map(|raw| enchanted_attribute(raw, self.reg, id))
    }

    /// `InqAttribute2nd(id, raw)` (§3.3 / §3.3.2): a maximum (odd id) is the
    /// computed sum — the formula over `InqAttribute(n, raw)` with THIS call's `raw`
    /// (A·R538: enchanted attributes on the HUD's `raw = 0` path), with 379 and
    /// 11.6096's `2 × 390` for health — and a current (even id) the received
    /// `_current_level`; unless `raw`, the sum goes through [`enchant_attribute_2nd`],
    /// which refuses the current ids.
    pub fn inq_attribute_2nd(&self, id: u32, raw: bool) -> Option<u32> {
        let sum = if vital_is_maximum(id) {
            // The 32-bit sum retail keeps; the pass lifts it unsigned.
            if raw {
                self.sheet.vital_maximum(id, self.tables, self.props)? as u32
            } else {
                self.sheet
                    .vital_maximum_over(id, self.tables, self.props, &|a| self.inq_attribute(a))?
                    as u32
            }
        } else {
            self.sheet.vital_current(id)?
        };
        Some(if raw {
            sum
        } else {
            enchant_attribute_2nd(sum, id, self.reg)
        })
    }

    /// `CACQualities::InqLoad` (`world/inventory.md` §3.13):
    /// `Load(EncumbranceCapacity(InqAttribute(1, raw 0), InqInt(0xE6)), InqInt(5))`.
    pub fn inq_load(&self) -> f32 {
        let strength = self.inq_attribute(1).unwrap_or(INQ_LOAD_STRENGTH_FALLBACK);
        burden_load(
            encumbrance_capacity(strength, self.int(CARRY_AUGS)),
            self.int(ENCUMBRANCE_VAL),
        )
    }

    /// `CACQualities::InqSkill(id, raw)`, complete (`types/character.md` §3.8.2,
    /// A·R160). An integer sum, no clamp at any step:
    ///
    /// 0. `InqSkillBaseLevel(id, raw)` INITIALISES it — the `SkillBase` formula
    ///    over both attributes read with the SAME `raw` (enchanted when 0, raw
    ///    when 1; no vitae either way); the character's `_sac`, defaulting to
    ///    `1 Untrained` with no record, below `_min_level` writes a base of 0
    ///    and succeeds. A missing `SkillBase` or a `_z == 0` formula is the
    ///    failure: `None`;
    /// 1. the record's `_init_level + _level_from_pp` — no record adds nothing
    ///    and is not an error;
    /// 2. `PropertyInt 365` when `> 0`;
    /// 3. a flat `+10` when the skill's [`augmentation_group`] property is
    ///    `> 0` — never scaled by its value;
    /// 4. (11.6096) `PropertyInt 390` when `> 0` and a record whose `_sac` is not
    ///    Untrained;
    ///
    /// and `raw` returns there. Otherwise [`enchant_skill`] (vitae first), `+5`
    /// for `326 > 0`, `+ 2 × 344` when `344 > 0` and the record is Specialized.
    /// Every property is a signed `> 0` test on the stored value — the int
    /// enchantment pass `InqInt` runs is a no-op, the Enchantable filter
    /// admitting none of them.
    pub fn inq_skill(&self, id: u32, raw: bool) -> Option<i32> {
        let rec = self.sheet.skills.get(&id);
        let base_rec = self.tables.skills.get(id)?;
        let sac = rec.map_or(1, |r| r.training.to_u32());
        let attr = |n: u32| {
            if raw {
                self.sheet.attribute(n)
            } else {
                self.inq_attribute(n)
            }
            .unwrap_or(0)
        };
        let mut sum = if sac < base_rec.min_level {
            0
        } else {
            let f = &base_rec.formula;
            f.calculate(attr(f.attr1), attr(f.attr2))?
        };
        if let Some(r) = rec {
            sum = sum
                .wrapping_add(r.init_level as i32)
                .wrapping_add(i32::from(r.ranks));
        }
        let term = self.int(SKILL_TERM_365);
        if term > 0 {
            sum = sum.wrapping_add(term);
        }
        if augmentation_group(id).is_some_and(|p| self.int(p) > 0) {
            sum = sum.wrapping_add(10);
        }
        let enlightenment = self.int(ENLIGHTENMENT);
        if enlightenment > 0 && rec.is_some_and(|r| r.training.to_u32() != 1) {
            sum = sum.wrapping_add(enlightenment);
        }
        if raw {
            return Some(sum);
        }
        let mut skill = enchant_skill(sum, id, self.reg);
        if self.int(SKILL_PLUS_FIVE_326) > 0 {
            skill = skill.wrapping_add(5);
        }
        let spec = self.int(SKILL_SPECIALIZED_344);
        if spec > 0 && rec.is_some_and(|r| r.training.to_u32() == 3) {
            skill = skill.wrapping_add(spec.wrapping_mul(2));
        }
        Some(skill)
    }

    /// `InqSkill(Run, raw = 0)` as `InqRunRate` writes it out (`movement.md` §3.5
    /// step 3) — [`Self::inq_skill`] for Run, which is outside the augmentation
    /// switch's domain.
    pub fn inq_run_skill(&self) -> Option<i32> {
        self.inq_skill(RUN_SKILL, false)
    }

    /// The Jump skill as `InqJumpVelocity` reads it — `types/character.md`
    /// §5: *"`InqJumpVelocity` inlines the same skill buildup for Jump as
    /// `InqRunRate` does for Run"* — enchanted, no vitae.
    pub fn inq_jump_skill(&self) -> Option<i32> {
        self.inq_skill(JUMP_SKILL, false)
    }

    /// The two inputs `CACQualities::InqJumpVelocity` hands
    /// `GetJumpHeight(load, jumpSkill, extent, 1.0)` (`movement.md` §3.7): the
    /// load through §3.13's `InqLoad`, and the Jump skill through the same
    /// buildup `InqRunRate` uses for Run — including its current-stamina step,
    /// *"zero stamina makes the skill 0"* (§3.5), inherited here by that
    /// sentence and not by a separate reading of `InqJumpVelocity` (item JH1;
    /// the stamina-at-zero RE read on §3.7 confirms or corrects it). `None` is
    /// the failure the run rate also has: no stamina record, or no SkillBase.
    pub fn inq_jump_inputs(&self) -> Option<(f32, f32)> {
        let load = self.inq_load();
        let stamina = self.inq_attribute_2nd(4, false)?;
        let mut skill = self.inq_jump_skill()?;
        if stamina == 0 {
            skill = 0;
        }
        Some((load, skill as f32))
    }

    /// `GetVitaeModifier` (`types/character.md` §3.7.1, `messages-inbound.md`
    /// §3.12.7) over a row's own `raw = 1` read: `round-half-up(f32(raw) ×
    /// vitae) − raw`, a double `0.5` and `__ftol2`, no floor; 0 unless the
    /// `_vitae` value is under 1.0. Negative under vitae.
    pub fn vitae_modifier(&self, raw: i64) -> i64 {
        use ac_character::advance::vitae;
        vitae::modifier_rounded(vitae::value(self.reg.vitae()), raw)
    }

    /// `CACQualities::InqRunRate` (`movement.md` §3.5): the load, the CURRENT
    /// stamina (refused by the Enchantable filter, so as received — no stamina
    /// record and it fails), the Run skill; zero stamina makes the skill 0; then
    /// `GetRunRate(load, skill, 1.0)`. `None` is the failure the asker answers
    /// with the object's `my_run_rate`.
    pub fn inq_run_rate(&self) -> Option<f32> {
        let load = self.inq_load();
        let stamina = self.inq_attribute_2nd(4, false)?;
        let mut skill = self.inq_run_skill()?;
        if stamina == 0 {
            skill = 0;
        }
        Some(ac_physics::rates::run_rate(load, skill as f32, 1.0))
    }
}

#[cfg(test)]
mod tests {
    //! `types/character.md` §6.2's worked table (`[W1]`) and `movement.md` §3.5's
    //! rates, reproduced through the client's own functions.
    use super::*;
    use ac_dat::charsheet::{
        Attribute2ndTable, ExperienceTable, SkillBase, SkillFormula, SkillTable,
    };
    use ac_object::enums::SkillAdvancementClass;
    use ac_object::qualities::{Attribute, SecondaryAttribute, Skill};
    use ac_object::store::PropertyValue;
    use ac_proto::magicevents::StatMod;

    const VITAE_KIND: u32 =
        t::VITAE | t::MULTIPLICATIVE | t::ADDITIVE_DEGRADE | t::SECOND_ATT | t::SKILL;

    fn ench(id: u32, category: u16, kind: u32, key: u32, value: f32) -> Enchantment {
        Enchantment {
            id,
            category,
            version: 1,
            power_level: 1,
            start_time_wire: -1.0,
            duration: -1.0,
            caster: 0x5000_0001,
            degrade_modifier: 0.0,
            degrade_limit: 0.0,
            last_time_degraded_wire: 0.0,
            start_time: 0.0,
            last_time_degraded: 0.0,
            stat_mod: StatMod { kind, key, value },
            spell_set_id: Some(0),
        }
    }

    fn vitae(value: f32) -> EnchantmentRegistry {
        let mut reg = EnchantmentRegistry::new();
        reg.update(&ench(0x0000_029A, 204, VITAE_KIND, 0, value));
        assert!(reg.vitae().is_some(), "routed to the _vitae slot");
        reg
    }

    fn formula(x: u32, y: u32, z: u32, attr1: u32, attr2: u32) -> SkillFormula {
        SkillFormula {
            w: 0,
            x,
            y,
            z,
            attr1,
            attr2,
        }
    }

    fn tables() -> Tables {
        Tables {
            vitals: Attribute2ndTable {
                formulas: [
                    formula(1, 0, 2, 2, 0), // Maximum Health = Endurance / 2
                    formula(1, 0, 1, 2, 0), // Maximum Stamina = Endurance
                    formula(1, 0, 1, 6, 0), // Maximum Mana = Self
                ],
            },
            skills: SkillTable {
                table_size: 0x40,
                skills: vec![
                    (
                        RUN_SKILL,
                        SkillBase {
                            description: b"d".to_vec(),
                            name: b"Run".to_vec(),
                            icon: 0,
                            trained_cost: 4,
                            specialized_cost: 4,
                            category: 1,
                            chargen_use: 1,
                            min_level: 1,
                            // (Quickness + Coordination) / 3
                            formula: formula(1, 1, 3, 4, 3),
                            upper_bound: 1.0,
                            lower_bound: 0.0,
                            learn_mod: 1.0,
                        },
                    ),
                    (
                        HEAVY_WEAPONS,
                        SkillBase {
                            description: b"d".to_vec(),
                            name: b"Heavy Weapons".to_vec(),
                            icon: 0,
                            trained_cost: 6,
                            specialized_cost: 6,
                            category: 1,
                            chargen_use: 1,
                            min_level: 1,
                            // A zero formula: the level is the ranks + init alone.
                            formula: formula(0, 0, 1, 0, 0),
                            upper_bound: 1.0,
                            lower_bound: 0.0,
                            learn_mod: 1.0,
                        },
                    ),
                ],
            },
            xp: ExperienceTable {
                max_attribute: 0,
                max_attribute_2nd: 0,
                max_trained: 0,
                max_specialized: 0,
                max_level: 0,
                attribute: vec![0],
                attribute_2nd: vec![0],
                trained: vec![0],
                specialized: vec![0],
                level: vec![0],
                credit: vec![0],
            },
        }
    }

    fn attr(init: u32) -> Option<Attribute> {
        Some(Attribute {
            ranks: 0,
            init_level: init,
            xp_spent: 0,
        })
    }

    fn vital(init: u32, current: u32) -> Option<SecondaryAttribute> {
        Some(SecondaryAttribute {
            base: Attribute {
                ranks: 0,
                init_level: init,
                xp_spent: 0,
            },
            current,
        })
    }

    /// The reference character: raw maxima 309 / 384 / 352 (Endurance 200, Self 152),
    /// currents 294 / 365 / 334; Run = (150 + 150) / 3 + 100 ranks + 75 = 275.
    fn sheet() -> CharacterSheet {
        let mut s = CharacterSheet::new();
        s.attributes = [
            attr(100),
            attr(200),
            attr(150),
            attr(150),
            attr(100),
            attr(152),
        ];
        s.vitals = [vital(209, 294), vital(184, 365), vital(200, 334)];
        s.skills.insert(
            RUN_SKILL,
            Skill {
                ranks: 100,
                version: 1,
                training: SkillAdvancementClass::Trained,
                xp_spent: 0,
                init_level: 75,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        // The reference character's Heavy Weapons: raw 358 (§3.7.1's capture reads 340 at 0.95).
        s.skills.insert(
            HEAVY_WEAPONS,
            Skill {
                ranks: 200,
                version: 1,
                training: SkillAdvancementClass::Trained,
                xp_spent: 0,
                init_level: 158,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        s
    }

    const HEAVY_WEAPONS: u32 = 0x2C;

    use crate::panels::{
        PkStatus, SheetNames, SheetState, StatIcons, StatPage, StatPanelBindings, StatRow,
        StatSelection,
    };

    /// A §6.2 sheet binding over [`sheet`] / [`tables`] with `reg` and `props`.
    fn panel<R>(
        reg: &EnchantmentRegistry,
        props: &PropertyStore,
        page: StatPage,
        sel: Option<StatSelection>,
        f: impl FnOnce(&StatPanelBindings<'_>) -> R,
    ) -> R {
        panel_on(&sheet(), &tables(), reg, props, page, sel, f)
    }

    /// [`panel`] over a chosen sheet and tables.
    fn panel_on<R>(
        s: &CharacterSheet,
        t: &Tables,
        reg: &EnchantmentRegistry,
        props: &PropertyStore,
        page: StatPage,
        sel: Option<StatSelection>,
        f: impl FnOnce(&StatPanelBindings<'_>) -> R,
    ) -> R {
        let fmt = ac_dat::stringtable::NumberFormat::default();
        let b = StatPanelBindings::new(
            SheetState {
                sheet: s,
                tables: t,
                props,
                name: "T",
                throne_of_destiny: true,
                display_title: 0,
                names: SheetNames::NONE,
                icons: StatIcons::default(),
                fmt: &fmt,
                pk: PkStatus::default(),
                registry: reg,
            },
            page,
            sel,
        );
        f(&b)
    }

    /// A row's `(value, colour index)`.
    fn row(b: &StatPanelBindings<'_>, sel: StatSelection) -> (String, u32) {
        b.rows_cached()
            .iter()
            .find_map(|r| match r {
                StatRow::Stat {
                    value,
                    colour,
                    sel: s,
                    ..
                } if *s == sel => Some((value.clone(), *colour)),
                _ => None,
            })
            .expect("the row is on the page")
    }

    /// The selection footer's title spans, `(text, style)`.
    fn title(b: &StatPanelBindings<'_>) -> Vec<(String, u32)> {
        b.text_indexed(ac_ui::panels::statpanel::FOOTER_TITLE)
            .expect("a title")
            .into_iter()
            .map(|s| (s.text, s.color))
            .collect()
    }

    fn spans(v: &[(&str, u32)]) -> Vec<(String, u32)> {
        v.iter().map(|(s, c)| (s.to_string(), *c)).collect()
    }

    /// `types/character.md` §3.7.1, retail data (`ScreenShot00145/146`):
    /// under vitae 0.95 alone every row prints the ENCHANTED value, plain —
    /// `Health 294/294`, `Heavy Weapons 340` — and the selected row's foot line
    /// carries the modifier: `Health: 294/294 (-15)`, `Heavy Weapons: 340 (-18)`.
    #[test]
    fn under_vitae_alone_the_sheet_prints_reduced_values_plain() {
        let (reg, props) = (vitae(0.95), PropertyStore::new());
        panel(
            &reg,
            &props,
            StatPage::Attribute,
            Some(StatSelection::Vital(2)),
            |b| {
                assert_eq!(row(b, StatSelection::Vital(2)), ("294/294".into(), 0));
                assert_eq!(row(b, StatSelection::Vital(4)), ("365/365".into(), 0));
                assert_eq!(row(b, StatSelection::Vital(6)), ("334/334".into(), 0));
                assert_eq!(row(b, StatSelection::Attribute(1)), ("100".into(), 0));
                assert_eq!(title(b), spans(&[("Health: 294/294", 0), (" (-15)", 3)]));
            },
        );
        let hw = StatSelection::Skill(HEAVY_WEAPONS);
        panel(&reg, &props, StatPage::Skill, Some(hw), |b| {
            assert_eq!(row(b, hw), ("340".into(), 0));
            assert_eq!(title(b), spans(&[("Heavy Weapons: 340", 0), (" (-18)", 3)]));
        });
        // An attribute has no vitae override: its foot line never shows one.
        panel(
            &reg,
            &props,
            StatPage::Attribute,
            Some(StatSelection::Attribute(1)),
            |b| {
                assert_eq!(title(b), spans(&[("Strength: 100", 0)]));
            },
        );
    }

    /// §3.7.1's colour law and §6.2.2.1's part 3: an Additive +40 on Heavy
    /// Weapons under vitae 0.95 prints 380 GREEN (398 against a raw 358) and the
    /// foot line adds `(+40)` in style 1; a +20 Strength buff greens its row; a
    /// −20 debuff with no vitae reddens (style 2).
    #[test]
    fn a_buff_colours_green_and_a_debuff_red() {
        let hw = StatSelection::Skill(HEAVY_WEAPONS);
        let props = PropertyStore::new();
        let mut reg = vitae(0.95);
        reg.update(&ench(
            0x0001_0102,
            402,
            t::ADDITIVE | t::SKILL,
            HEAVY_WEAPONS,
            40.0,
        ));
        reg.update(&ench(0x0001_0103, 403, t::ADDITIVE | t::ATTRIBUTE, 1, 20.0));
        panel(&reg, &props, StatPage::Skill, Some(hw), |b| {
            assert_eq!(row(b, hw), ("380".into(), 1));
            assert_eq!(
                title(b),
                spans(&[("Heavy Weapons: 380", 0), (" (-18)", 3), (" (+40)", 1)])
            );
        });
        panel(
            &reg,
            &props,
            StatPage::Attribute,
            Some(StatSelection::Attribute(1)),
            |b| {
                assert_eq!(row(b, StatSelection::Attribute(1)), ("120".into(), 1));
                assert_eq!(title(b), spans(&[("Strength: 120", 0), (" (+20)", 1)]));
            },
        );
        let mut debuff = EnchantmentRegistry::new();
        debuff.update(&ench(
            0x0001_0104,
            404,
            t::ADDITIVE | t::SKILL,
            HEAVY_WEAPONS,
            -20.0,
        ));
        panel(&debuff, &props, StatPage::Skill, Some(hw), |b| {
            assert_eq!(row(b, hw), ("338".into(), 2));
            assert_eq!(title(b), spans(&[("Heavy Weapons: 338", 0), (" (-20)", 2)]));
        });
    }

    /// The augmentation-group STOP: with PropertyInt 300 positive, `InqSkill`'s
    /// +10 term needs group members no spec lists, so `inq_skill` answers None
    /// and the row keeps `InqSkillLevel`, uncoloured; Run (in no group) is
    /// unaffected.
    #[test]
    fn the_augmentation_switch_is_enums_8_4_1s_map() {
        let groups: Vec<(u32, Option<u32>)> =
            (0..=60).map(|id| (id, augmentation_group(id))).collect();
        for (id, g) in groups {
            let want = match id {
                41 | 44 | 45 | 46 | 49 => Some(300),
                47 => Some(301),
                31 | 32 | 33 | 34 | 43 => Some(302),
                _ => None,
            };
            assert_eq!(g, want, "skill {id}");
        }
        assert_eq!(augmentation_group(48), None, "Shield is in no group");
        assert_eq!(augmentation_group(RUN_SKILL), None);
    }

    /// `[G7]` (`types/character.md` §6.2, §3.8.2): Heavy Weapons in the melee
    /// group, `(Strength + Coordination) / 3`, ranks + init 120,
    /// `AugmentationSkilledMelee` 3, Specialized with 344 = 12, vitae 0.94, an
    /// Additive +40, and a +25 Strength buff (raw 235 → 260), Coordination 300.
    /// `raw = 1` is 178 + 120 + **10** = 308 (raw attributes); `raw = 0` is
    /// 187 + 120 + 10 = 317, then `f32(317 × 0.94) + 40 + 0.5` → 338, plus 24 =
    /// **362**. The row prints 362, GREEN (362 − (−18) is above 308). ACE's
    /// `3 × 10` law would give 381, and one attribute set for both reads would
    /// make `raw = 1` 317.
    #[test]
    fn g7_heavy_weapons_the_flat_ten_and_the_raw_flag_to_the_attributes() {
        let hw = StatSelection::Skill(HEAVY_WEAPONS);
        let (s, t) = g7_sheet_and_tables();
        let mut props = PropertyStore::new();
        props.set(300, PropertyValue::Int(3));
        props.set(SKILL_SPECIALIZED_344, PropertyValue::Int(12));
        let mut reg = vitae(0.94);
        reg.update(&ench(
            0x0001_0105,
            405,
            t::ADDITIVE | t::SKILL,
            HEAVY_WEAPONS,
            40.0,
        ));
        reg.update(&ench(0x0001_0106, 406, t::ADDITIVE | t::ATTRIBUTE, 1, 25.0));
        let q = Qualities {
            sheet: &s,
            tables: &t,
            props: &props,
            reg: &reg,
        };
        assert_eq!(q.inq_skill(HEAVY_WEAPONS, true), Some(308));
        assert_eq!(q.inq_skill(HEAVY_WEAPONS, false), Some(362));
        panel_on(&s, &t, &reg, &props, StatPage::Skill, Some(hw), |b| {
            assert_eq!(row(b, hw), ("362".into(), 1));
        });
    }

    /// The guide's check (§3.8.2): a Strength +20 buff moves the `raw = 0`
    /// number of a Strength-based skill through the base formula while the
    /// `raw = 1` number stays — so the row colours GREEN with no skill buff.
    #[test]
    fn a_strength_buff_greens_a_strength_based_skill_row() {
        let hw = StatSelection::Skill(HEAVY_WEAPONS);
        let (s, t) = g7_sheet_and_tables();
        let props = PropertyStore::new();
        let none = EnchantmentRegistry::new();
        let mut str_buff = EnchantmentRegistry::new();
        str_buff.update(&ench(0x0001_0107, 407, t::ADDITIVE | t::ATTRIBUTE, 1, 20.0));
        let raw_of = |reg: &EnchantmentRegistry| {
            Qualities {
                sheet: &s,
                tables: &t,
                props: &props,
                reg,
            }
            .inq_skill(HEAVY_WEAPONS, true)
        };
        // (235 + 300) / 3 = 178 + 120 = 298, buffed or not.
        assert_eq!(raw_of(&none), Some(298));
        assert_eq!(raw_of(&str_buff), Some(298), "the raw number stays");
        // (255 + 300) / 3 = 185 + 120 = 305.
        panel_on(&s, &t, &str_buff, &props, StatPage::Skill, Some(hw), |b| {
            assert_eq!(row(b, hw), ("305".into(), 1));
        });
        panel_on(&s, &t, &none, &props, StatPage::Skill, Some(hw), |b| {
            assert_eq!(row(b, hw), ("298".into(), 0));
        });
    }

    /// §3.8.2's finding: a base below `_min_level` is written 0 and the query
    /// SUCCEEDS — the terms still land on it — and no record is not an error
    /// (`_sac` defaults to Untrained). Life Magic (min level 2, the magic group),
    /// no record: 0 + 365's 5 + the flat 10 = 15. A negative group property
    /// subtracts nothing; 390 and 344 need a record.
    #[test]
    fn a_base_below_min_level_is_zero_and_the_query_succeeds() {
        let mut t = tables();
        t.skills.skills.push((
            33,
            SkillBase {
                description: b"d".to_vec(),
                name: b"Life Magic".to_vec(),
                icon: 0,
                trained_cost: 6,
                specialized_cost: 6,
                category: 1,
                chargen_use: 1,
                min_level: 2,
                formula: formula(1, 1, 4, 5, 6),
                upper_bound: 1.0,
                lower_bound: 0.0,
                learn_mod: 1.0,
            },
        ));
        let s = sheet();
        let reg = EnchantmentRegistry::new();
        // 365 = 5, the magic group's property `group`, and 390 / 344, which need
        // a record this skill does not have.
        let store = |group: i32| {
            let mut p = PropertyStore::new();
            p.set(SKILL_TERM_365, PropertyValue::Int(5));
            p.set(302, PropertyValue::Int(group));
            p.set(ENLIGHTENMENT, PropertyValue::Int(7));
            p.set(SKILL_SPECIALIZED_344, PropertyValue::Int(9));
            p
        };
        let (set, negative) = (store(1), store(-4));
        let q = Qualities {
            sheet: &s,
            tables: &t,
            props: &set,
            reg: &reg,
        };
        assert_eq!(q.inq_skill(33, true), Some(15));
        assert_eq!(q.inq_skill(33, false), Some(15));
        assert_eq!(
            q.inq_skill(40, false),
            None,
            "no SkillBase at all is the failure"
        );
        let q = Qualities {
            sheet: &s,
            tables: &t,
            props: &negative,
            reg: &reg,
        };
        assert_eq!(
            q.inq_skill(33, true),
            Some(5),
            "a negative group property adds nothing"
        );
    }

    /// `[G7]`'s character over [`tables`] with Heavy Weapons' formula made
    /// `(Strength + Coordination) / 3`: Strength 235, Coordination 300, ranks
    /// 100 + init 20, Specialized.
    fn g7_sheet_and_tables() -> (CharacterSheet, Tables) {
        let mut t = tables();
        for (id, b) in t.skills.skills.iter_mut() {
            if *id == HEAVY_WEAPONS {
                b.formula = formula(1, 1, 3, 1, 4);
            }
        }
        let mut s = sheet();
        s.attributes[0] = attr(235);
        s.attributes[3] = attr(300);
        s.skills.insert(
            HEAVY_WEAPONS,
            Skill {
                ranks: 100,
                version: 1,
                training: SkillAdvancementClass::Specialized,
                xp_spent: 0,
                init_level: 20,
                resistance_of_last_check: 0,
                last_used_time_wire: 0.0,
                last_used_time: 0.0,
            },
        );
        (s, t)
    }

    /// §6.2 rows 1–3 and the vitals bar (§3.3.2 *What the vitals bar reads*):
    /// under vitae 0.95 the bar reads current over the REDUCED maximum —
    /// 294/294, 365/365, 334/334 — where it read 294/309, 365/384, 334/352.
    #[test]
    fn the_three_pairs_the_bar_reads_the_vitae_reduced_maximum() {
        let (t, s, props, reg) = (tables(), sheet(), PropertyStore::new(), vitae(0.95));
        let q = Qualities {
            sheet: &s,
            tables: &t,
            props: &props,
            reg: &reg,
        };
        for (max_id, raw, reduced) in [(1, 309, 294), (3, 384, 365), (5, 352, 334)] {
            assert_eq!(q.inq_attribute_2nd(max_id, true), Some(raw));
            assert_eq!(q.inq_attribute_2nd(max_id, false), Some(reduced));
            // The current is never enchanted and never reduced by vitae.
            let cur = s.vital_current(max_id + 1).unwrap();
            assert_eq!(q.inq_attribute_2nd(max_id + 1, false), Some(cur));
        }
        let bar = crate::panels::VitalsBindings {
            sheet: &s,
            tables: &t,
            props: &props,
            registry: &reg,
        };
        use ac_ui::panels::vitals;
        assert_eq!(bar.label(vitals::HEALTH_LABEL).as_deref(), Some("294/294"));
        assert_eq!(bar.label(vitals::STAMINA_LABEL).as_deref(), Some("365/365"));
        assert_eq!(bar.label(vitals::MANA_LABEL).as_deref(), Some("334/334"));
    }

    /// §6.2 row 4: raw 384, vitae 0.94, one Additive +20 → 381 (vitae last would
    /// give 380, truncation 380). And the filter: a current id is untouched.
    #[test]
    fn a_vital_maximum_takes_vitae_before_the_additive() {
        let mut reg = vitae(0.94);
        reg.update(&ench(
            0x0001_0100,
            400,
            t::ADDITIVE | t::SECOND_ATT,
            3,
            20.0,
        ));
        assert_eq!(enchant_attribute_2nd(384, 3, &reg), 381);
        assert_eq!(enchant_attribute_2nd(384, 4, &reg), 384, "id 4 is refused");
        // The floor: 5.0 at raw ≥ 5, 1.0 below.
        assert_eq!(enchant_attribute_2nd(5, 1, &vitae(0.1)), 5);
        assert_eq!(enchant_attribute_2nd(4, 1, &vitae(0.1)), 1);
    }

    /// §6.2 row 5: Run 275, vitae 0.94, one Additive +40 → 299 (vitae last 296,
    /// truncation 298); a result ≤ 0.5 is 0; a primary attribute takes no vitae.
    #[test]
    fn a_skill_takes_vitae_first_and_floors_at_zero() {
        let mut reg = vitae(0.94);
        reg.update(&ench(
            0x0001_0101,
            401,
            t::ADDITIVE | t::SKILL,
            RUN_SKILL,
            40.0,
        ));
        assert_eq!(enchant_skill(275, RUN_SKILL, &reg), 299);
        assert_eq!(enchant_skill(0, RUN_SKILL, &vitae(0.94)), 0);
        assert_eq!(enchant_skill(-3, RUN_SKILL, &vitae(0.94)), 0);
        assert_eq!(
            enchanted_attribute(100, &vitae(0.5), 1),
            100,
            "EnchantAttribute has no vitae step"
        );
    }

    /// `movement.md` §3.5's worked rates, through `InqRunRate`: the Run 299 of row
    /// 5 at load < 1 → 2.647796; at load 1.5 → 1.823898; zero current stamina →
    /// 1.0; and `InqMaxRunRate`'s constant `GetRunRate(0, 9999, 1)` = 3.696073.
    #[test]
    fn the_run_rate_is_get_run_rate_over_the_buffed_run_skill_and_the_load() {
        let t = tables();
        let mut s = sheet();
        let mut props = PropertyStore::new();
        let mut reg = vitae(0.94);
        reg.update(&ench(
            0x0001_0101,
            401,
            t::ADDITIVE | t::SKILL,
            RUN_SKILL,
            40.0,
        ));
        let rate = |s: &CharacterSheet, props: &PropertyStore| {
            let q = Qualities {
                sheet: s,
                tables: &t,
                props,
                reg: &reg,
            };
            (q.inq_run_skill(), q.inq_run_rate().unwrap())
        };
        let (skill, r) = rate(&s, &props);
        assert_eq!(skill, Some(299));
        assert!((r - 2.647796).abs() < 1e-6, "{r}");
        // Strength 100 → capacity 15,000; burden 22,500 → load 1.5.
        props.set(ENCUMBRANCE_VAL, PropertyValue::Int(22_500));
        let (_, r) = rate(&s, &props);
        assert!((r - 1.823898).abs() < 1e-6, "{r}");
        props.set(ENCUMBRANCE_VAL, PropertyValue::Int(0));
        s.vitals[1].as_mut().unwrap().current = 0;
        let (_, r) = rate(&s, &props);
        assert_eq!(r, 1.0, "zero stamina: a skill-0 run, not a stop");
        let max = ac_physics::rates::run_rate(0.0, 9999.0, 1.0);
        assert!((max - 3.696073).abs() < 1e-6, "{max}");
        // No stamina record: InqRunRate fails and the asker uses my_run_rate.
        s.vitals[1] = None;
        let q = Qualities {
            sheet: &s,
            tables: &t,
            props: &props,
            reg: &reg,
        };
        assert_eq!(q.inq_run_rate(), None);
    }

    /// §3.8.1: `+5` (326) and `2 × 344` land AFTER the pass; 11.6096's
    /// Enlightenment lands before it — on a non-Untrained skill, and `2 ×` on
    /// Maximum Health.
    #[test]
    fn the_after_pass_bonuses_and_enlightenment() {
        let t = tables();
        let mut s = sheet();
        s.skills.get_mut(&RUN_SKILL).unwrap().training = SkillAdvancementClass::Specialized;
        let mut props = PropertyStore::new();
        props.set(SKILL_PLUS_FIVE_326, PropertyValue::Int(1));
        props.set(SKILL_SPECIALIZED_344, PropertyValue::Int(10));
        props.set(ENLIGHTENMENT, PropertyValue::Int(3));
        let reg = vitae(0.5);
        let q = Qualities {
            sheet: &s,
            tables: &t,
            props: &props,
            reg: &reg,
        };
        // (275 + 3) × 0.5 = 139, then + 5 + 20.
        assert_eq!(q.inq_run_skill(), Some(164));
        // (309 + 2 × 3) × 0.5 = 157.5 → 158.
        assert_eq!(q.inq_attribute_2nd(1, true), Some(315));
        assert_eq!(q.inq_attribute_2nd(1, false), Some(158));
    }
}

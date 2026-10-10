//! The magic vocabulary — `specs/types/enums.md` §7 (the schools, `SpellType`,
//! `SpellIndex`, the two component enums and the two SCID switches) and
//! `specs/dat/spell.md` §3.10 (the formula predicates that read them).
//!
//! ## What §7 makes non-obvious, and this module therefore makes explicit
//!
//! - **The school never crosses the wire.** `_school` is a DAT-only field; a
//!   cast is charged to a *skill*, and [`School::skill_id`] is the map that
//!   turns one into the other (`InqSkillForSpell`).
//! - **There are two component id spaces.** The **SCID** is the key of
//!   SPELLCOMPONENT_TABLE and is what a formula slot holds; the **WCID** is the
//!   weenie class of the object in your pack. They are joined by DAT-resident
//!   id maps the image does not contain (§7.3), so nothing here converts
//!   between them — a client that conflates them looks up the wrong object.
//! - **`Pea` is both a category and a type and the two do not line up** — 76
//!   category-`Pea` components against 61 type-`Pea`. The fifteen that differ
//!   are the `Target`-typed talisman peas.
//! - **Which talisman ends a formula is the whole of "is this spell targeted".**
//!   [`target_type_from_component_id`] maps fourteen of the fifteen talismans to
//!   an `ITEM_TYPE` mask; the fifteenth, **58 Elder Talisman**, falls through to
//!   `0` — and `0` is precisely what makes a spell untargeted.
//! - **`SpellIndex` carries a bit no PDB names** (`0x20000`, 11 spells in the
//!   2015 portal) while four *named* bits are set on no spell at all, so a
//!   client that switches on this word meets an unnamed bit long before it meets
//!   a named one. [`SPELL_INDEX_KNOWN`] is the union including the unnamed bit.

/// §7.1: `CSpellBase::_school`. Named by the client itself, in two independent
/// places; **never on the wire**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum School {
    War,
    Life,
    Item,
    Creature,
    Void,
}

impl School {
    /// `_school` is 1..5 on every record of both retail builds; 0 and >5 print
    /// "None" and charge skill 0, so they are not a school.
    pub fn from_raw(v: u32) -> Option<School> {
        Some(match v {
            1 => School::War,
            2 => School::Life,
            3 => School::Item,
            4 => School::Creature,
            5 => School::Void,
            _ => return None,
        })
    }

    pub fn raw(self) -> u32 {
        match self {
            School::War => 1,
            School::Life => 2,
            School::Item => 3,
            School::Creature => 4,
            School::Void => 5,
        }
    }

    /// `CSpellBase::InqSkillForSpell` (§3.10 / §7.1) — the Skill a cast of this
    /// school trains. The numbering is the client's own and is stated twice.
    pub fn skill_id(self) -> u32 {
        match self {
            School::War => 0x22,      // 34 WarMagic
            School::Life => 0x21,     // 33 LifeMagic
            School::Item => 0x20,     // 32 ItemEnchantment
            School::Creature => 0x1F, // 31 CreatureEnchantment
            School::Void => 0x2B,     // 43 VoidMagic
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            School::War => "War Magic",
            School::Life => "Life Magic",
            School::Item => "Item Enchantment",
            School::Creature => "Creature Enchantment",
            School::Void => "Void Magic",
        }
    }
}

/// §7.2: `SpellType`, `MetaSpell`'s tag. A dense ordinal 0..15 whose `0`
/// (`Undef`) has no `Spell::BuildSpell` case, so a record carrying it does not
/// load — which is why there is no `Undef` variant here.
///
/// `ac-dat` already rejects an unloadable tag while parsing; this is the name
/// for the ones that survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SpellType {
    Enchantment,
    Projectile,
    Boost,
    Transfer,
    PortalLink,
    PortalRecall,
    PortalSummon,
    PortalSending,
    Dispel,
    LifeProjectile,
    FellowBoost,
    FellowEnchantment,
    FellowPortalSending,
    FellowDispel,
    EnchantmentProjectile,
}

impl SpellType {
    pub fn from_raw(v: u32) -> Option<SpellType> {
        Some(match v {
            1 => SpellType::Enchantment,
            2 => SpellType::Projectile,
            3 => SpellType::Boost,
            4 => SpellType::Transfer,
            5 => SpellType::PortalLink,
            6 => SpellType::PortalRecall,
            7 => SpellType::PortalSummon,
            8 => SpellType::PortalSending,
            9 => SpellType::Dispel,
            10 => SpellType::LifeProjectile,
            11 => SpellType::FellowBoost,
            12 => SpellType::FellowEnchantment,
            13 => SpellType::FellowPortalSending,
            14 => SpellType::FellowDispel,
            15 => SpellType::EnchantmentProjectile,
            _ => return None,
        })
    }

    /// §7.2 finding 8: `SpellIndex::Projectile` is never set — **this** is what
    /// says a spell throws something.
    pub fn is_projectile(self) -> bool {
        matches!(
            self,
            SpellType::Projectile | SpellType::LifeProjectile | SpellType::EnchantmentProjectile
        )
    }
}

// --- SpellIndex (`types/enums.md` §7.2) ----------------------------------------------

pub const SPELL_INDEX_RESISTABLE: u32 = 0x00001;
pub const SPELL_INDEX_PK_SENSITIVE: u32 = 0x00002;
/// The **DAT** `Beneficial`. §7.5.1 notes there is a second, different
/// `Beneficial` flag on the wire; they are not the same bit.
pub const SPELL_INDEX_BENEFICIAL: u32 = 0x00004;
/// What routes a self-buff to `CastTargetedSpell 0x004A` (8.2 finding (c)).
pub const SPELL_INDEX_SELF_TARGETED: u32 = 0x00008;
pub const SPELL_INDEX_REVERSED: u32 = 0x00010;
pub const SPELL_INDEX_NOT_INDOOR: u32 = 0x00020;
/// Named by the PDB, set on **no** retail spell.
pub const SPELL_INDEX_NOT_OUTDOOR: u32 = 0x00040;
pub const SPELL_INDEX_NOT_RESEARCHABLE: u32 = 0x00080;
/// Named by the PDB, set on **no** retail spell — see [`SpellType::is_projectile`].
pub const SPELL_INDEX_PROJECTILE: u32 = 0x00100;
/// Named by the PDB, set on **no** retail spell.
pub const SPELL_INDEX_CREATURE_SPELL: u32 = 0x00200;
pub const SPELL_INDEX_EXCLUDED_FROM_ITEM_DESCRIPTIONS: u32 = 0x00400;
pub const SPELL_INDEX_IGNORES_MANA_CONVERSION: u32 = 0x00800;
pub const SPELL_INDEX_NON_TRACKING_PROJECTILE: u32 = 0x01000;
pub const SPELL_INDEX_FELLOWSHIP_SPELL: u32 = 0x02000;
pub const SPELL_INDEX_FAST_CAST: u32 = 0x04000;
/// Named by the PDB, set on **no** retail spell.
pub const SPELL_INDEX_INDOOR_LONG_RANGE: u32 = 0x08000;
pub const SPELL_INDEX_DAMAGE_OVER_TIME: u32 = 0x10000;
/// §7.2 finding 7 / `dat/spell.md` §4: **no name in the 2013 PDB**, carried by
/// 11 spells that exist only in the 2015 data. A real flag of unknown meaning,
/// not corruption.
pub const SPELL_INDEX_UNNAMED_2015: u32 = 0x20000;

/// The union of the seventeen named bits **and** the unnamed 2015 one. A
/// `_bitfield` outside this is unspecced.
pub const SPELL_INDEX_KNOWN: u32 = 0x3FFFF;

// --- the component enums (`types/enums.md` §7.3) --------------------------------------

/// `SpellComponentCategory` — a dense ordinal 0..6. Every value has a
/// client-written name and a plural, and two have aliases (`Powder`, `Potion`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ComponentCategory {
    Scarab,
    Herb,
    PowderedGem,
    AlchemicalSubstance,
    Talisman,
    Taper,
    Pea,
}

impl ComponentCategory {
    pub fn from_raw(v: u32) -> Option<ComponentCategory> {
        Some(match v {
            0 => ComponentCategory::Scarab,
            1 => ComponentCategory::Herb,
            2 => ComponentCategory::PowderedGem,
            3 => ComponentCategory::AlchemicalSubstance,
            4 => ComponentCategory::Talisman,
            5 => ComponentCategory::Taper,
            6 => ComponentCategory::Pea,
            _ => return None,
        })
    }
}

/// `SpellComponentType` — a dense ordinal 0..7. The client ships no name mapper
/// for it; these names are the PDB's. `Undef` is a real member here (unlike
/// `SpellType`'s) because nothing says a component may not carry it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ComponentType {
    Undef,
    Power,
    Action,
    ConceptPrefix,
    ConceptSuffix,
    Target,
    Accent,
    Pea,
}

impl ComponentType {
    pub fn from_raw(v: u32) -> Option<ComponentType> {
        Some(match v {
            0 => ComponentType::Undef,
            1 => ComponentType::Power,
            2 => ComponentType::Action,
            3 => ComponentType::ConceptPrefix,
            4 => ComponentType::ConceptSuffix,
            5 => ComponentType::Target,
            6 => ComponentType::Accent,
            7 => ComponentType::Pea,
            _ => return None,
        })
    }
}

// --- the two SCID switches (`dat/spell.md` §3.10, `types/enums.md` §7.3) --------------

/// `MagicSystem::GetLowestTaperID` — 63. The base of the twelve-entry
/// Taper/Accent block the per-caster randomizers write into (§3.9), and *not* a
/// category boundary: the thirteenth taper, Prismatic, is [`SCID_PRISMATIC_TAPER`].
pub const LOWEST_TAPER_ID: u32 = 0x3F;
/// Prismatic Taper — the taper outside the 63..74 block, appended by
/// `InqScarabOnlyFormula`.
pub const SCID_PRISMATIC_TAPER: u32 = 0xBC;

/// `ITEM_TYPE` masks a formula's terminating talisman can select (§5.1).
pub const TYPE_CREATURE: u32 = 0x0000_0010;
pub const TYPE_ITEM_ENCHANTABLE_TARGET: u32 = 0x0008_8B8F;
pub const TYPE_PORTAL_MAGIC_TARGET: u32 = 0x1001_0000;
/// `GetTargetTypeFromComponentID`'s fall-through, and what `IsUntargeted`
/// actually tests.
pub const TYPE_SELF: u32 = 0;
/// `TYPE_REDIRECTABLE_ITEM_ENCHANTMENT_TARGET` — the mask that exempts a spell from
/// `ObjectCompatibleWithSpellTargetType`'s self and type rows (`ui/panels.md` §6.4.2.1
/// rows 3 and 6).
pub const TYPE_REDIRECTABLE_ITEM_ENCHANTMENT_TARGET: u32 = 0x8107;

/// `SpellComponentTable::GetTargetTypeFromComponentID` (§3.10).
///
/// Fourteen of the fifteen talismans select a mask. The odd one out is **58
/// Elder Talisman** — `Target`-typed, inside the switch's domain, and mapped to
/// `0` — which is how a Target component becomes the self-cast marker.
pub fn target_type_from_component_id(scid: u32) -> u32 {
    match scid {
        0x31..=0x38 | 0x3C..=0x3E | 0xBE => TYPE_CREATURE,
        0x39 => TYPE_ITEM_ENCHANTABLE_TARGET, // Ashwood
        0x3B => TYPE_PORTAL_MAGIC_TARGET,     // Hazel
        _ => TYPE_SELF,
    }
}

/// `MagicSystem::DeterminePowerLevelOfComponent` (§3.10). Exactly ten SCIDs
/// carry a level, and all ten are `Power`-typed scarabs; everything else is 0.
///
/// Reproduce the behaviour, not the apparent intent: `InqScarabOnlyFormula`'s
/// whitelist keeps a contiguous `0x6E, 0x6F, 0x70` while this switch has no
/// case for `0x6F` (Chorizite, an AlchemicalSubstance), so a formula containing
/// it survives that filter and rates level 0 (§4).
pub fn power_level_of_component(scid: u32) -> u32 {
    match scid {
        1..=6 => scid,
        0x6E => 7,  // 110
        0x70 => 8,  // 112
        0xC0 => 9,  // 192
        0xC1 => 10, // 193
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schools_map_to_the_skills_a_cast_trains() {
        for (raw, skill) in [(1u32, 34u32), (2, 33), (3, 32), (4, 31), (5, 43)] {
            assert_eq!(School::from_raw(raw).unwrap().skill_id(), skill);
        }
        assert!(School::from_raw(0).is_none());
        assert!(School::from_raw(6).is_none());
    }

    /// §7.3 finding 9: the Elder Talisman is the reason 272 spells are
    /// untargeted, and it is the only talisman that falls through.
    #[test]
    fn fourteen_talismans_carry_a_target_type_and_the_elder_does_not() {
        let talismans: Vec<u32> = (49..=62).chain(std::iter::once(190)).collect();
        assert_eq!(talismans.len(), 15);
        let typed: Vec<u32> = talismans
            .iter()
            .copied()
            .filter(|&t| target_type_from_component_id(t) != TYPE_SELF)
            .collect();
        assert_eq!(typed.len(), 14);
        assert_eq!(target_type_from_component_id(58), TYPE_SELF);
        assert_eq!(
            target_type_from_component_id(57),
            TYPE_ITEM_ENCHANTABLE_TARGET
        );
        assert_eq!(target_type_from_component_id(59), TYPE_PORTAL_MAGIC_TARGET);
        assert_eq!(target_type_from_component_id(49), TYPE_CREATURE);
        assert_eq!(target_type_from_component_id(190), TYPE_CREATURE);
    }

    /// §4: Chorizite (0x6F) sits between two power scarabs in the scarab-only
    /// whitelist and has no power level. The gap is the behaviour.
    #[test]
    fn exactly_ten_scids_carry_a_power_level_and_chorizite_is_not_one() {
        let levelled: Vec<u32> = (1..=193)
            .filter(|&i| power_level_of_component(i) != 0)
            .collect();
        assert_eq!(levelled, vec![1, 2, 3, 4, 5, 6, 110, 112, 192, 193]);
        assert_eq!(power_level_of_component(0x6F), 0);
        assert_eq!(power_level_of_component(0x6E), 7);
        assert_eq!(power_level_of_component(0x70), 8);
    }

    #[test]
    fn spell_index_known_is_the_union_of_the_named_bits_and_the_unnamed_one() {
        let named = SPELL_INDEX_RESISTABLE
            | SPELL_INDEX_PK_SENSITIVE
            | SPELL_INDEX_BENEFICIAL
            | SPELL_INDEX_SELF_TARGETED
            | SPELL_INDEX_REVERSED
            | SPELL_INDEX_NOT_INDOOR
            | SPELL_INDEX_NOT_OUTDOOR
            | SPELL_INDEX_NOT_RESEARCHABLE
            | SPELL_INDEX_PROJECTILE
            | SPELL_INDEX_CREATURE_SPELL
            | SPELL_INDEX_EXCLUDED_FROM_ITEM_DESCRIPTIONS
            | SPELL_INDEX_IGNORES_MANA_CONVERSION
            | SPELL_INDEX_NON_TRACKING_PROJECTILE
            | SPELL_INDEX_FELLOWSHIP_SPELL
            | SPELL_INDEX_FAST_CAST
            | SPELL_INDEX_INDOOR_LONG_RANGE
            | SPELL_INDEX_DAMAGE_OVER_TIME;
        assert_eq!(named, 0x1FFFF);
        assert_eq!(named | SPELL_INDEX_UNNAMED_2015, SPELL_INDEX_KNOWN);
    }

    #[test]
    fn spell_types_are_dense_one_through_fifteen() {
        assert!(SpellType::from_raw(0).is_none());
        assert!(SpellType::from_raw(16).is_none());
        let all: Vec<SpellType> = (1..=15).map(|v| SpellType::from_raw(v).unwrap()).collect();
        let mut sorted = all.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 15, "no two raw values share a variant");
        assert_eq!(
            all.iter().filter(|t| t.is_projectile()).count(),
            3,
            "Projectile, LifeProjectile, EnchantmentProjectile"
        );
    }
}

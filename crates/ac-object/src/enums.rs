//! The quality vocabulary — `specs/types/enums.md`.
//!
//! Two kinds of thing live here, and the spec is emphatic about the difference
//! (`enums.md` §1):
//!
//! - **Closed enums** the client's own type stream names — `StatType`,
//!   `SKILL_ADVANCEMENT_CLASS`, `SKILL_CATEGORY`, the attribute/vital slots, and the
//!   pack-header bit sets. These are modelled as Rust enums and bit constants, and
//!   every value round-trips.
//! - **Property ids**, which are *open*: the retail client ships no name table for
//!   them, the id space is only partly observable, and ids that exist server-side
//!   cannot be enumerated from here at all. Those stay bare `u32` keys — inventing a
//!   closed Rust enum for them would turn "an id this corpus never showed" into a
//!   decode failure, which is exactly the confident-nonsense the spec warns against.
//!   `enums.md`'s name column is `xref:` ACE and is not mirrored here; the parity
//!   harness holds the id/count tables instead, where they can gate.

/// `StatType` — which table a quality lives in (`enums.md` §2).
///
/// **Never a wire field.** It is the client's namespace tag, and the half of the
/// `WTimeStamper` key that keeps a skill update from colliding with an int update
/// of the same id (`updates.md` §3.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum StatType {
    Undef = 0,
    Int = 1,
    Float = 2,
    Position = 3,
    Skill = 4,
    String = 5,
    DataId = 6,
    InstanceId = 7,
    Attribute = 8,
    Attribute2nd = 9,
    BodyDamageValue = 10,
    BodyDamageVariance = 11,
    BodyArmorValue = 12,
    Bool = 13,
    Int64 = 14,
}

/// `Num_StatTypes` — the enum's sentinel, one past `Int64`.
pub const NUM_STAT_TYPES: u32 = 15;

impl StatType {
    pub const ALL: [StatType; 15] = [
        StatType::Undef,
        StatType::Int,
        StatType::Float,
        StatType::Position,
        StatType::Skill,
        StatType::String,
        StatType::DataId,
        StatType::InstanceId,
        StatType::Attribute,
        StatType::Attribute2nd,
        StatType::BodyDamageValue,
        StatType::BodyDamageVariance,
        StatType::BodyArmorValue,
        StatType::Bool,
        StatType::Int64,
    ];

    pub fn from_u32(v: u32) -> Option<StatType> {
        StatType::ALL.get(v as usize).copied()
    }
    pub fn to_u32(self) -> u32 {
        self as u32
    }

    /// The `WTimeStamper` key: `(StatType << 16) | property_id` (`updates.md`
    /// §3.5.2). The shift is what makes this numbering load-bearing.
    pub fn stamp_key(self, property_id: u32) -> u32 {
        (self.to_u32() << 16) | (property_id & 0xFFFF)
    }
}

/// `SKILL_ADVANCEMENT_CLASS` — a skill's training state (`enums.md` §2).
///
/// `Undef` is on the wire: `updates.md` §4.6 observed 59 `SkillAC` updates carrying
/// 0, which no `PlayerDescription` shows. A decoder must accept 0–3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum SkillAdvancementClass {
    Undef = 0,
    Untrained = 1,
    Trained = 2,
    Specialized = 3,
}

/// `NUM_SKILL_ADVANCEMENT_CLASSES`.
pub const NUM_SKILL_ADVANCEMENT_CLASSES: u32 = 4;

impl SkillAdvancementClass {
    pub const ALL: [SkillAdvancementClass; 4] = [
        SkillAdvancementClass::Undef,
        SkillAdvancementClass::Untrained,
        SkillAdvancementClass::Trained,
        SkillAdvancementClass::Specialized,
    ];
    pub fn from_u32(v: u32) -> Option<SkillAdvancementClass> {
        SkillAdvancementClass::ALL.get(v as usize).copied()
    }
    pub fn to_u32(self) -> u32 {
        self as u32
    }
}

/// `SKILL_CATEGORY` (`enums.md` §2). Not on the wire — it is a field of the static
/// `SkillTable` DAT record, which is M9's input. Recorded so M9 need not re-derive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum SkillCategory {
    Undef = 0,
    Weapon = 1,
    NonWeapon = 2,
    Magic = 3,
}

/// `NUM_SKILL_CATEGORIES`.
pub const NUM_SKILL_CATEGORIES: u32 = 4;

impl SkillCategory {
    pub const ALL: [SkillCategory; 4] = [
        SkillCategory::Undef,
        SkillCategory::Weapon,
        SkillCategory::NonWeapon,
        SkillCategory::Magic,
    ];
    pub fn from_u32(v: u32) -> Option<SkillCategory> {
        SkillCategory::ALL.get(v as usize).copied()
    }
    pub fn to_u32(self) -> u32 {
        self as u32
    }
}

/// The six attribute slots as property ids (`enums.md` §2). The wire never sends an
/// attribute id inside `AttributeCache` — that is positional — but the `Attribute`
/// update messages key on these, and `updates.md` §4.9 gates them to 1..=6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum AttributeId {
    Undef = 0,
    Strength = 1,
    Endurance = 2,
    Quickness = 3,
    Coordination = 4,
    Focus = 5,
    /// ACE's `Self`; not spellable as a Rust variant.
    SelfAttr = 6,
}

impl AttributeId {
    pub const ALL: [AttributeId; 7] = [
        AttributeId::Undef,
        AttributeId::Strength,
        AttributeId::Endurance,
        AttributeId::Quickness,
        AttributeId::Coordination,
        AttributeId::Focus,
        AttributeId::SelfAttr,
    ];
    pub fn from_u32(v: u32) -> Option<AttributeId> {
        AttributeId::ALL.get(v as usize).copied()
    }
    pub fn to_u32(self) -> u32 {
        self as u32
    }
}

/// The three vitals, each with its maximum, as property ids (`enums.md` §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum VitalId {
    Undef = 0,
    MaxHealth = 1,
    Health = 2,
    MaxStamina = 3,
    Stamina = 4,
    MaxMana = 5,
    Mana = 6,
}

impl VitalId {
    pub const ALL: [VitalId; 7] = [
        VitalId::Undef,
        VitalId::MaxHealth,
        VitalId::Health,
        VitalId::MaxStamina,
        VitalId::Stamina,
        VitalId::MaxMana,
        VitalId::Mana,
    ];
    pub fn from_u32(v: u32) -> Option<VitalId> {
        VitalId::ALL.get(v as usize).copied()
    }
    pub fn to_u32(self) -> u32 {
        self as u32
    }
}

/// Which of the eight typed property tables a value lives in (`qualities.md` §3.4).
/// The discriminants are the `CBaseQualities` **header bits**, not the wire order —
/// see [`PropertyKind::WIRE_ORDER`], which is the order they are packed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PropertyKind {
    Int,
    Int64,
    Bool,
    Float,
    String,
    DataId,
    InstanceId,
    Position,
}

impl PropertyKind {
    /// `CBaseQualities`' packing order. **Int64 is second** — the wire order is not
    /// the bit order, and a decoder that walks the bits numerically mis-parses every
    /// player (`qualities.md` §3.4).
    pub const WIRE_ORDER: [PropertyKind; 8] = [
        PropertyKind::Int,
        PropertyKind::Int64,
        PropertyKind::Bool,
        PropertyKind::Float,
        PropertyKind::String,
        PropertyKind::DataId,
        PropertyKind::InstanceId,
        PropertyKind::Position,
    ];

    /// The `CBaseQualities` header bit that says the table is present.
    pub fn header_bit(self) -> u32 {
        match self {
            PropertyKind::Int => 0x01,
            PropertyKind::Int64 => 0x80,
            PropertyKind::Bool => 0x02,
            PropertyKind::Float => 0x04,
            PropertyKind::String => 0x10,
            PropertyKind::DataId => 0x08,
            PropertyKind::InstanceId => 0x40,
            PropertyKind::Position => 0x20,
        }
    }

    pub fn stat_type(self) -> StatType {
        match self {
            PropertyKind::Int => StatType::Int,
            PropertyKind::Int64 => StatType::Int64,
            PropertyKind::Bool => StatType::Bool,
            PropertyKind::Float => StatType::Float,
            PropertyKind::String => StatType::String,
            PropertyKind::DataId => StatType::DataId,
            PropertyKind::InstanceId => StatType::InstanceId,
            PropertyKind::Position => StatType::Position,
        }
    }
}

/// `CBaseQualities`' header — the eight table bits (`qualities.md` §3.4). Bits
/// outside `0x00FF` are undefined; the retail client ignores them silently, this
/// decoder rejects them (§4.3's "a client implementation should still check").
pub const BASE_HEADER_BITS: u32 = 0x00FF;

/// `CACQualities`' header — the twelve sub-object bits (`qualities.md` §3.5).
pub mod ac_header {
    pub const ATTRIBUTES: u32 = 0x0001;
    pub const SKILLS: u32 = 0x0002;
    pub const BODY: u32 = 0x0004;
    pub const EVENT_FILTER: u32 = 0x0008;
    pub const EMOTE_TABLE: u32 = 0x0010;
    pub const CREATION_PROFILES: u32 = 0x0020;
    pub const PAGE_DATA: u32 = 0x0040;
    pub const GENERATOR_TABLE: u32 = 0x0080;
    pub const SPELL_BOOK: u32 = 0x0100;
    pub const ENCHANTMENTS: u32 = 0x0200;
    pub const GENERATOR_REGISTRY: u32 = 0x0400;
    pub const GENERATOR_QUEUE: u32 = 0x0800;
    /// Every defined bit.
    pub const ALL: u32 = 0x0FFF;
}

/// `ATTRIBUTE_CACHE_MASK` — which attribute/vital slots are packed
/// (`enums.md` §2, `qualities.md` §3.6.1). Wire order is bit order here.
pub const ATTRIBUTE_CACHE_ALL: u32 = 0x1FF;

/// `EnchantmentRegistryPackHeader` (`qualities.md` §3.6.5). The wire order is
/// `0x1, 0x2, 0x8, 0x4` — **vitae is packed last**, after the cooldown list.
pub mod enchantment_header {
    pub const MULTIPLICATIVE: u32 = 0x1;
    pub const ADDITIVE: u32 = 0x2;
    pub const VITAE: u32 = 0x4;
    pub const COOLDOWN: u32 = 0x8;
    pub const ALL: u32 = 0xF;
}

/// `GenericQualitiesPackHeader` (`qualities.md` §3.7). Wire order *is* bit order.
pub mod generic_header {
    pub const INT: u32 = 0x1;
    pub const BOOL: u32 = 0x2;
    pub const FLOAT: u32 = 0x4;
    pub const STRING: u32 = 0x8;
    pub const ALL: u32 = 0xF;
}

/// `PlayerModulePackHeader` (`qualities.md` §3.8).
pub mod module_header {
    pub const SHORTCUTS: u32 = 0x001;
    /// Five favourite-spell lists; tested first.
    pub const SPELL_LISTS_5: u32 = 0x004;
    pub const DESIRED_COMPONENTS: u32 = 0x008;
    /// Seven favourite-spell lists; tested second.
    pub const SPELL_LISTS_7: u32 = 0x010;
    pub const SPELL_FILTERS: u32 = 0x020;
    pub const OPTIONS2: u32 = 0x040;
    pub const TIMESTAMP_FORMAT: u32 = 0x080;
    pub const PLAYER_OPTIONS: u32 = 0x100;
    pub const GAMEPLAY_OPTIONS: u32 = 0x200;
    /// Eight favourite-spell lists; tested third. Retail 2015 always sets it.
    pub const SPELL_LISTS_8: u32 = 0x400;
    pub const ALL: u32 = 0x7FF;
}

/// `MasterProperty::AllocatePropertyValue`'s type codes (`qualities.md` §3.10) —
/// the **engine** property system, not the gameplay qualities. Only the handful
/// `PlayerModule`'s gameplay-options archive uses reach the wire; the rest are here
/// because the factory is what says what a descriptor's type code means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum EnginePropertyType {
    Bool = 1,
    Integer = 2,
    LongInteger = 3,
    Float = 4,
    Vector = 5,
    Color = 6,
    String = 7,
    StringInfo = 8,
    Enum = 9,
    DataFile = 10,
    Waveform = 11,
    InstanceId = 12,
    Position = 13,
    TimeStamp = 14,
    Bitfield32 = 15,
    Bitfield64 = 16,
    Array = 17,
    Struct = 18,
    StringToken = 19,
    /// Type 20 is an alias of 9 in the factory's switch.
    EnumAlias = 20,
    TriState = 21,
}

impl EnginePropertyType {
    pub const ALL: [EnginePropertyType; 21] = [
        EnginePropertyType::Bool,
        EnginePropertyType::Integer,
        EnginePropertyType::LongInteger,
        EnginePropertyType::Float,
        EnginePropertyType::Vector,
        EnginePropertyType::Color,
        EnginePropertyType::String,
        EnginePropertyType::StringInfo,
        EnginePropertyType::Enum,
        EnginePropertyType::DataFile,
        EnginePropertyType::Waveform,
        EnginePropertyType::InstanceId,
        EnginePropertyType::Position,
        EnginePropertyType::TimeStamp,
        EnginePropertyType::Bitfield32,
        EnginePropertyType::Bitfield64,
        EnginePropertyType::Array,
        EnginePropertyType::Struct,
        EnginePropertyType::StringToken,
        EnginePropertyType::EnumAlias,
        EnginePropertyType::TriState,
    ];
    pub fn from_u32(v: u32) -> Option<EnginePropertyType> {
        if v == 0 {
            return None;
        }
        EnginePropertyType::ALL.get(v as usize - 1).copied()
    }
    pub fn to_u32(self) -> u32 {
        self as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every value of every closed enum round-trips, and the first value past the
    /// end does not decode. `ALL` doubling as the lookup table makes the two halves
    /// of each enum impossible to drift apart.
    #[test]
    fn every_enum_value_round_trips() {
        for (i, v) in StatType::ALL.iter().enumerate() {
            assert_eq!(v.to_u32(), i as u32);
            assert_eq!(StatType::from_u32(i as u32), Some(*v));
        }
        assert_eq!(StatType::ALL.len() as u32, NUM_STAT_TYPES);
        assert_eq!(StatType::from_u32(NUM_STAT_TYPES), None);

        for (i, v) in SkillAdvancementClass::ALL.iter().enumerate() {
            assert_eq!(v.to_u32(), i as u32);
            assert_eq!(SkillAdvancementClass::from_u32(i as u32), Some(*v));
        }
        assert_eq!(
            SkillAdvancementClass::from_u32(NUM_SKILL_ADVANCEMENT_CLASSES),
            None
        );

        for (i, v) in SkillCategory::ALL.iter().enumerate() {
            assert_eq!(v.to_u32(), i as u32);
            assert_eq!(SkillCategory::from_u32(i as u32), Some(*v));
        }
        assert_eq!(SkillCategory::from_u32(NUM_SKILL_CATEGORIES), None);

        for (i, v) in AttributeId::ALL.iter().enumerate() {
            assert_eq!(v.to_u32(), i as u32);
            assert_eq!(AttributeId::from_u32(i as u32), Some(*v));
        }
        assert_eq!(AttributeId::from_u32(7), None);

        for (i, v) in VitalId::ALL.iter().enumerate() {
            assert_eq!(v.to_u32(), i as u32);
            assert_eq!(VitalId::from_u32(i as u32), Some(*v));
        }
        assert_eq!(VitalId::from_u32(7), None);

        for (i, v) in EnginePropertyType::ALL.iter().enumerate() {
            assert_eq!(v.to_u32(), i as u32 + 1);
            assert_eq!(EnginePropertyType::from_u32(i as u32 + 1), Some(*v));
        }
        assert_eq!(EnginePropertyType::from_u32(0), None);
        assert_eq!(EnginePropertyType::from_u32(22), None);
    }

    /// `enums.md` §2's numbering is what the stamper key is built from; the two
    /// halves must not overlap (`updates.md` §3.5.2).
    #[test]
    fn stamp_keys_separate_the_tables() {
        assert_eq!(StatType::Int.stamp_key(25), 0x0001_0019);
        assert_eq!(StatType::Skill.stamp_key(25), 0x0004_0019);
        assert_eq!(StatType::Int64.stamp_key(1), 0x000E_0001);
        // A skill update and an int update of the same id never collide.
        assert_ne!(StatType::Int.stamp_key(6), StatType::Skill.stamp_key(6));
    }

    /// The eight tables' bits and their wire order (`qualities.md` §3.4) — Int64 is
    /// packed second even though its bit is the highest.
    #[test]
    fn base_table_bits_and_wire_order() {
        let bits: Vec<u32> = PropertyKind::WIRE_ORDER
            .iter()
            .map(|k| k.header_bit())
            .collect();
        assert_eq!(bits, vec![0x01, 0x80, 0x02, 0x04, 0x10, 0x08, 0x40, 0x20]);
        assert_eq!(bits.iter().fold(0, |a, b| a | b), BASE_HEADER_BITS);
        assert_eq!(PropertyKind::WIRE_ORDER[1], PropertyKind::Int64);
    }
}

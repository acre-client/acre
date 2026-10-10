//! The assess exchange — `specs/types/appraisal.md`.
//!
//! Three messages, of which two carry anything:
//!
//! ```text
//! client -> server   0x00C8  IdentifyObject   { u32 object }                  queue 3, OrderHdr
//! server -> client   0x00C9  (appraisal)      { u32 object, AppraisalProfile } queue 9, WOrderHdr
//! server -> client   0x01CB  ItemAppraiseDone { u32 }                         queue 9, WOrderHdr
//! ```
//!
//! ## What the spec makes non-obvious, and this module therefore makes explicit
//!
//! - **The wire order is not the bit order** (§3.3). `0x2000` is read *second*,
//!   `0x1000` sixth, `0x0080` ahead of `0x0100`/`0x0020`/`0x0040`, and `0x0800` ahead
//!   of `0x0400`. [`pack::WIRE_ORDER`] is that order, and [`AppraisalProfile::read`]
//!   follows it literally; a unit test builds a message that sets two of the
//!   misordered blocks and proves the ascending walk desynchronises.
//! - **`ArmorProfile` transposes nether and electric** (§3.5/§4.2), and
//!   `WeaponProfile` transposes `weapon_time` and `weapon_skill` (§3.4). Both are
//!   read in *wire* order here, so the named fields hold what retail meant. Because
//!   the byte count is right either way, this is the one mistake in the family that
//!   a consumption gate cannot catch — which is why it is a unit test and why the
//!   parity check gates on the corpus statistic that separates the two columns.
//! - **The client's bound is `consumed <= size`, and every sub-object is handed the
//!   whole message size rather than the remainder** (§4.10). A truncated message is
//!   read past its own end. This decoder does what §4.10 says a parity client must:
//!   each sub-object's minimum-size gate is checked against the **remainder**, and
//!   [`AppraisalResponse::decode`] reports trailing bytes rather than erroring —
//!   retail accepts them, so refusing them would reject messages retail consumed.
//! - **`success` has no reader and defaults to 1** (§4.7); `0x01CB` reaches a
//!   `xor eax,eax; ret 4` stub (§4.6). Both are carried, neither is acted on.
//! - **The `WOrderHdr` iid is the local player, not the appraised object** (§4.8), so
//!   [`AppraisalResponse::player`] and `object` are separate fields and coincide only
//!   for self-assessment.
//! - **`CreatureAppraisalProfilePackHeader` bits `0x2`/`0x4` are named nowhere and
//!   tested nowhere** (§4.3). A parity client mirrors retail and ignores them.
//!
//! ## Verified by
//!
//! `cargo xtask parity types-appraisal` — every assess message in the 4.T1 corpus,
//! the retail partition to exact consumption — and the live `/assess` gate that
//! `appraisal.md` §6.3 specifies (`acre-headless --assess`).

use ac_proto::outbound::ActionPayload;
use ac_proto::wire::{PString, Reader, Writer};

use crate::packed::{check_header_bits, hash_table, Duplicate};
use crate::store::{PropertyStore, PropertyValue};
use crate::ObjectError;

/// The ordered wrappers the three messages ride under (`net/fragments.md` §3.8).
pub const GAME_ACTION: u32 = 0xF7B1;
pub const GAME_EVENT: u32 = 0xF7B0;

/// §3.1's three opcodes.
pub const IDENTIFY_OBJECT: u32 = 0x00C8;
pub const APPRAISAL_RESPONSE: u32 = 0x00C9;
pub const ITEM_APPRAISE_DONE: u32 = 0x01CB;

/// `AppraisalProfilePackHeader` (§3.3).
pub mod pack {
    pub const INT_STATS: u32 = 0x0001;
    pub const BOOL_STATS: u32 = 0x0002;
    pub const FLOAT_STATS: u32 = 0x0004;
    pub const STRING_STATS: u32 = 0x0008;
    pub const SPELL_LIST: u32 = 0x0010;
    pub const WEAPON_PROFILE: u32 = 0x0020;
    pub const HOOK_PROFILE: u32 = 0x0040;
    pub const ARMOR_PROFILE: u32 = 0x0080;
    pub const CREATURE_PROFILE: u32 = 0x0100;
    pub const ARMOR_ENCHANT: u32 = 0x0200;
    pub const RESIST_ENCHANT: u32 = 0x0400;
    pub const WEAPON_ENCHANT: u32 = 0x0800;
    pub const DATA_ID_STATS: u32 = 0x1000;
    pub const INT64_STATS: u32 = 0x2000;
    pub const ARMOR_LEVELS: u32 = 0x4000;
    /// Every defined bit; anything else is refused.
    pub const ALL: u32 = 0x7FFF;

    /// **The order `AppraisalProfile::UnPack` consumes the blocks in** — §3.3, read
    /// out of the fifteen bit-test instructions of the body itself. It is not
    /// ascending, and a decoder that walks the bits numerically desynchronises on
    /// the first message that sets two of the misordered blocks.
    pub const WIRE_ORDER: [u32; 15] = [
        INT_STATS,
        INT64_STATS,
        BOOL_STATS,
        FLOAT_STATS,
        STRING_STATS,
        DATA_ID_STATS,
        SPELL_LIST,
        ARMOR_PROFILE,
        CREATURE_PROFILE,
        WEAPON_PROFILE,
        HOOK_PROFILE,
        ARMOR_ENCHANT,
        WEAPON_ENCHANT,
        RESIST_ENCHANT,
        ARMOR_LEVELS,
    ];
}

/// `CreatureAppraisalProfilePackHeader` (§3.6). `0x2` and `0x4` are named nowhere
/// and tested nowhere in the retail client (§4.3); they are accepted and ignored.
pub mod creature_pack {
    pub const ENCHANTMENTS: u32 = 0x1;
    pub const UNKNOWN_2: u32 = 0x2;
    pub const UNKNOWN_4: u32 = 0x4;
    pub const ATTRIBUTES: u32 = 0x8;
    pub const ALL: u32 = 0xF;
}

/// `HookAppraisal_BF` (§3.7).
pub mod hook_bf {
    pub const INSCRIBABLE: u32 = 0x1;
    pub const HEALER: u32 = 0x2;
    pub const FOOD: u32 = 0x4;
    pub const LOCKPICK: u32 = 0x8;
    pub const ALL: u32 = 0xF;
}

/// `AMMO_TYPE` (§3.7): none, the three plain types, the crystal trio and the
/// chorizite trio.
///
/// §6 `[B]` calls these "the nine PDB values" while §3.7 names ten; the ten of §3.7
/// are what is gated here, since that is the list the spec actually enumerates. No
/// captured value falls outside it (the corpus shows six of them).
pub const AMMO_TYPES: [u32; 10] = [0x0, 0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0x100];

/// `ArmorEnchantment_BFIndex` (§3.9).
pub mod armor_enchantment {
    pub const ARMOR_LEVEL: u32 = 0x0001;
    pub const MOD_VS_SLASH: u32 = 0x0002;
    pub const MOD_VS_PIERCE: u32 = 0x0004;
    pub const MOD_VS_BLUDGEON: u32 = 0x0008;
    pub const MOD_VS_COLD: u32 = 0x0010;
    pub const MOD_VS_FIRE: u32 = 0x0020;
    pub const MOD_VS_ACID: u32 = 0x0040;
    pub const MOD_VS_ELECTRIC: u32 = 0x0080;
    pub const MOD_VS_NETHER: u32 = 0x0100;
    pub const ALL: u32 = 0x01FF;
}

/// `WeaponEnchantment_BFIndex` (§3.9).
pub mod weapon_enchantment {
    pub const OFFENSE: u32 = 0x0001;
    pub const DEFENSE: u32 = 0x0002;
    pub const TIME: u32 = 0x0004;
    pub const DAMAGE: u32 = 0x0008;
    pub const DAMAGE_VARIANCE: u32 = 0x0010;
    pub const DAMAGE_MOD: u32 = 0x0020;
    pub const ALL: u32 = 0x003F;
}

/// `ResistanceEnchantment_BFIndex` (§3.9).
pub mod resist_enchantment {
    pub const ALL: u32 = 0x7FFF;
}

/// `Enchantment_BFIndex` — the creature profile's own bitfield (§3.9): the six
/// attributes, then max health / stamina / mana. The three "current" vital ids have
/// no bit.
pub mod creature_enchantment {
    pub const STRENGTH: u32 = 0x0001;
    pub const MAX_HEALTH: u32 = 0x0040;
    pub const MAX_STAMINA: u32 = 0x0080;
    pub const MAX_MANA: u32 = 0x0100;
    pub const ALL: u32 = 0x01FF;
}

/// §3.9's `AppraisalProfile::InqIntEnchantmentMod` — `PropertyInt` id → armour bit.
pub const ARMOR_INT_ENCHANTMENTS: [(u32, u32); 1] = [(28, armor_enchantment::ARMOR_LEVEL)];
/// `InqFloatEnchantmentMod`, armour half — `PropertyFloat` id → armour bit.
pub const ARMOR_FLOAT_ENCHANTMENTS: [(u32, u32); 8] = [
    (13, armor_enchantment::MOD_VS_SLASH),
    (14, armor_enchantment::MOD_VS_PIERCE),
    (15, armor_enchantment::MOD_VS_BLUDGEON),
    (16, armor_enchantment::MOD_VS_COLD),
    (17, armor_enchantment::MOD_VS_FIRE),
    (18, armor_enchantment::MOD_VS_ACID),
    (19, armor_enchantment::MOD_VS_ELECTRIC),
    (165, armor_enchantment::MOD_VS_NETHER),
];
/// `InqIntEnchantmentMod`, weapon half.
pub const WEAPON_INT_ENCHANTMENTS: [(u32, u32); 2] = [
    (49, weapon_enchantment::TIME),
    (44, weapon_enchantment::DAMAGE),
];
/// `InqFloatEnchantmentMod`, weapon half.
pub const WEAPON_FLOAT_ENCHANTMENTS: [(u32, u32); 4] = [
    (62, weapon_enchantment::OFFENSE),
    (29, weapon_enchantment::DEFENSE),
    (22, weapon_enchantment::DAMAGE_VARIANCE),
    (63, weapon_enchantment::DAMAGE_MOD),
];
/// `InqFloatEnchantmentMod`, resistance half — `PropertyFloat` id → resist bit.
pub const RESIST_FLOAT_ENCHANTMENTS: [(u32, u32); 15] = [
    (64, 0x0001),
    (65, 0x0002),
    (66, 0x0004),
    (67, 0x0008),
    (68, 0x0010),
    (69, 0x0020),
    (70, 0x0040),
    (71, 0x0080),
    (72, 0x0100),
    (73, 0x0200),
    (74, 0x0400),
    (75, 0x0800),
    (144, 0x1000),
    (152, 0x2000),
    (166, 0x4000),
];

/// The body of all four `Inq*EnchantmentMod` accessors (§3.9), and the whole of
/// `types/appraisal.md` §3.14.1's three-way answer.
///
/// **The low half is a presence test and the high half is a direction.** §3.9: "bit
/// *N* in the low half says *this stat is modified*, and bit *N* + 16 in the high half
/// carries the modification's direction". §3.14.1 then tables what the caller renders:
/// index **0** when "the stat carries no enchantment", **2** when "the low half is set
/// but the high half is not", **1** when the high half is set. So the three cases are
/// distinguished by *two* bits and a client that reads only the high half collapses the
/// first two — every unenchanted stat lands on index 2 and paints in the *lowered*
/// colour. That was board defect 38: a character sheet with no debuff on it rendered
/// Coordination and Quickness red, and three green attributes sitting at base value
/// were the tell that the colour was not tracking enchantment at all.
///
/// `None` here is §3.14.1's "the call fails" (index 0), `Some(0)` its "returned 0"
/// (index 2), and any other `Some` its high-half case (index 1).
fn enchantment_mod(field: Option<u32>, bit: u32) -> Option<u32> {
    let field = field?;
    // Not named by the low half => the stat is unenchanted, and the call fails.
    if field & bit == 0 {
        return None;
    }
    Some(field & (bit << 16))
}

/// §3.1's minimum-size gates, script-read from both images. The retail client
/// applies these to the **whole message length**; §4.10 says a parity client must
/// apply them to the remainder, which is what [`require`] does.
pub mod min_size {
    pub const ARMOR: usize = 32;
    pub const CREATURE: usize = 12;
    pub const WEAPON: usize = 60;
    pub const HOOK: usize = 12;
}

fn require(what: &'static str, r: &Reader<'_>, need: usize) -> Result<(), ObjectError> {
    if r.remaining() < need {
        return Err(ObjectError::ShortSubObject {
            what,
            need,
            have: r.remaining(),
        });
    }
    Ok(())
}

/// `ArmorProfile` — eight `f32`, 32 bytes (§3.5).
///
/// **The seventh wire float is nether and the eighth is electric**, the reverse of
/// the struct's field order. Reading them the struct's way consumes exactly the right
/// number of bytes and reports the wrong two resistances forever, so the fields here
/// are named for what the *wire* puts in them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmorProfile {
    pub mod_vs_slash: f32,
    pub mod_vs_pierce: f32,
    pub mod_vs_bludgeon: f32,
    pub mod_vs_cold: f32,
    pub mod_vs_fire: f32,
    pub mod_vs_acid: f32,
    /// Seventh on the wire (`+0x20` in the struct).
    pub mod_vs_nether: f32,
    /// Eighth on the wire (`+0x1C` in the struct).
    pub mod_vs_electric: f32,
}

impl ArmorProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<ArmorProfile, ObjectError> {
        require("ArmorProfile", r, min_size::ARMOR)?;
        Ok(ArmorProfile {
            mod_vs_slash: r.f32()?,
            mod_vs_pierce: r.f32()?,
            mod_vs_bludgeon: r.f32()?,
            mod_vs_cold: r.f32()?,
            mod_vs_fire: r.f32()?,
            mod_vs_acid: r.f32()?,
            mod_vs_nether: r.f32()?,
            mod_vs_electric: r.f32()?,
        })
    }

    /// The eight resistances in the order the wire sends them.
    pub fn wire_order(&self) -> [f32; 8] {
        [
            self.mod_vs_slash,
            self.mod_vs_pierce,
            self.mod_vs_bludgeon,
            self.mod_vs_cold,
            self.mod_vs_fire,
            self.mod_vs_acid,
            self.mod_vs_nether,
            self.mod_vs_electric,
        ]
    }
}

/// The ten words `CreatureAppraisalProfilePackHeader`'s `Packed_Attributes` gates
/// (§3.6). `health`/`max_health` are **outside** the flag; these are inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreatureAttributes {
    pub strength: u32,
    pub endurance: u32,
    pub quickness: u32,
    pub coordination: u32,
    pub focus: u32,
    pub self_: u32,
    pub stamina: u32,
    pub mana: u32,
    pub max_stamina: u32,
    pub max_mana: u32,
}

/// `CreatureAppraisalProfile` — 12, 16, 52 or 56 bytes (§3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreatureAppraisalProfile {
    pub header: u32,
    pub health: u32,
    pub max_health: u32,
    pub attributes: Option<CreatureAttributes>,
    pub enchantments: Option<u32>,
}

impl CreatureAppraisalProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<CreatureAppraisalProfile, ObjectError> {
        require("CreatureAppraisalProfile", r, min_size::CREATURE)?;
        let header = r.u32()?;
        // §4.3: 0x2 and 0x4 are on the wire and the client tests neither, so they
        // are accepted and ignored here too. Anything above them is undefined.
        check_header_bits("CreatureAppraisalProfile", header, creature_pack::ALL)?;
        let health = r.u32()?;
        let max_health = r.u32()?;
        let attributes = if header & creature_pack::ATTRIBUTES != 0 {
            require("CreatureAppraisalProfile attributes", r, 40)?;
            Some(CreatureAttributes {
                strength: r.u32()?,
                endurance: r.u32()?,
                quickness: r.u32()?,
                coordination: r.u32()?,
                focus: r.u32()?,
                self_: r.u32()?,
                stamina: r.u32()?,
                mana: r.u32()?,
                max_stamina: r.u32()?,
                max_mana: r.u32()?,
            })
        } else {
            None
        };
        let enchantments = if header & creature_pack::ENCHANTMENTS != 0 {
            require("CreatureAppraisalProfile enchantments", r, 4)?;
            Some(r.u32()?)
        } else {
            None
        };
        Ok(CreatureAppraisalProfile {
            header,
            health,
            max_health,
            attributes,
            enchantments,
        })
    }

    /// §3.6: attribute ids 1–6 read strength…self.
    pub fn attribute(&self, id: u32) -> Option<u32> {
        let a = self.attributes.as_ref()?;
        Some(match id {
            1 => a.strength,
            2 => a.endurance,
            3 => a.quickness,
            4 => a.coordination,
            5 => a.focus,
            6 => a.self_,
            _ => return None,
        })
    }

    /// §3.6: vital ids 1–6 read max_health, health, max_stamina, stamina, max_mana,
    /// mana. Only the first two exist without `Packed_Attributes`.
    pub fn vital(&self, id: u32) -> Option<u32> {
        match id {
            1 => Some(self.max_health),
            2 => Some(self.health),
            _ => {
                let a = self.attributes.as_ref()?;
                Some(match id {
                    3 => a.max_stamina,
                    4 => a.stamina,
                    5 => a.max_mana,
                    6 => a.mana,
                    _ => return None,
                })
            }
        }
    }

    /// `InqAttributeEnchantmentMod` / `InqAttribute2ndEnchantmentMod` (§3.9): the
    /// masked **high** half, which is what the client hands the UI —
    /// `None` when the stat is not enchanted at all ([`enchantment_mod`]).
    pub fn attribute_enchantment_mod(&self, id: u32) -> Option<u32> {
        let bit = match id {
            1..=6 => 1u32 << (id - 1),
            _ => return None,
        };
        enchantment_mod(self.enchantments, bit)
    }

    /// The same for vital ids 1, 3 and 5 (max health/stamina/mana). Ids 2, 4 and 6 —
    /// the "current" vitals — have no bit.
    pub fn vital_enchantment_mod(&self, id: u32) -> Option<u32> {
        let bit = match id {
            1 => creature_enchantment::MAX_HEALTH,
            3 => creature_enchantment::MAX_STAMINA,
            5 => creature_enchantment::MAX_MANA,
            _ => return None,
        };
        enchantment_mod(self.enchantments, bit)
    }
}

/// `WeaponProfile` — 60 bytes (§3.4).
///
/// **The wire order is not the struct order**: `weapon_time` is sent second and
/// `weapon_skill` third, while in memory they sit the other way round.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeaponProfile {
    pub damage_type: u32,
    /// Second on the wire (`+0x0C` in the struct).
    pub weapon_time: i32,
    /// Third on the wire (`+0x08` in the struct).
    pub weapon_skill: u32,
    pub weapon_damage: i32,
    pub damage_variance: f64,
    pub damage_mod: f64,
    pub weapon_length: f64,
    pub max_velocity: f64,
    pub weapon_offense: f64,
    pub max_velocity_estimated: i32,
}

impl WeaponProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<WeaponProfile, ObjectError> {
        require("WeaponProfile", r, min_size::WEAPON)?;
        let w = WeaponProfile {
            damage_type: r.u32()?,
            weapon_time: r.i32()?,
            weapon_skill: r.u32()?,
            weapon_damage: r.i32()?,
            damage_variance: r.f64()?,
            damage_mod: r.f64()?,
            weapon_length: r.f64()?,
            max_velocity: r.f64()?,
            weapon_offense: r.f64()?,
            max_velocity_estimated: r.i32()?,
        };
        r.align4()?; // PackObj::ALIGN_PTR — structurally a no-op here
        Ok(w)
    }
}

/// `HookAppraisalProfile` — 12 bytes (§3.7). Describes the item *on* the hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookAppraisalProfile {
    /// `HookAppraisal_BF`.
    pub bitfield: u32,
    /// The wield/cover location mask of the hooked item (its bit meanings are M6's).
    pub valid_locations: u32,
    /// `AMMO_TYPE`.
    pub ammo_type: u32,
}

impl HookAppraisalProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<HookAppraisalProfile, ObjectError> {
        require("HookAppraisalProfile", r, min_size::HOOK)?;
        Ok(HookAppraisalProfile {
            bitfield: r.u32()?,
            valid_locations: r.u32()?,
            ammo_type: r.u32()?,
        })
    }
}

/// Which of the four examination panels a profile opens (§3.11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExaminePanel {
    /// No `CreatureProfile`.
    Item,
    /// A creature profile, without `PropertyString 5` or `PropertyInt 261`.
    Creature,
    /// A creature profile carrying either of those two — a player character.
    Character,
}

/// §3.11: the two property ids whose *presence* makes an assessed creature a
/// "character" (`Template` / `CharacterTitleId` in ACE's naming).
pub const CHARACTER_STRING: u32 = 5;
pub const CHARACTER_INT: u32 = 261;
/// §3.11: the window title, when the profile carries it.
pub const TITLE_STRING: u32 = 52;

/// The whole flag-gated body of the `0x00C9` response (§3.3).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppraisalProfile {
    pub header: u32,
    /// §4.7: nothing on the appraisal path reads it, and `Clear` defaults it to 1.
    pub success: u32,
    /// The six property tables, folded into the same typed store the qualities blob
    /// fills. Which of them were *present* is the header's business, not the store's.
    pub props: PropertyStore,
    pub spells: Option<Vec<u32>>,
    pub armor: Option<ArmorProfile>,
    pub creature: Option<CreatureAppraisalProfile>,
    pub weapon: Option<WeaponProfile>,
    pub hook: Option<HookAppraisalProfile>,
    pub armor_enchantments: Option<u32>,
    pub weapon_enchantments: Option<u32>,
    pub resist_enchantments: Option<u32>,
    /// Nine `i32`: head, chest, groin, bicep, wrist, hand, thigh, shin, foot (§3.3).
    pub armor_levels: Option<[i32; 9]>,
    /// Keys a packed table repeated. Retail sends none.
    pub duplicates: Vec<Duplicate>,
}

impl AppraisalProfile {
    /// `AppraisalProfile::UnPack`, in **wire** order (§3.3).
    pub fn read(r: &mut Reader<'_>) -> Result<AppraisalProfile, ObjectError> {
        let header = r.u32()?;
        check_header_bits("AppraisalProfile", header, pack::ALL)?;
        let success = r.u32()?;
        let mut p = AppraisalProfile {
            header,
            success,
            ..AppraisalProfile::default()
        };
        let mut dups = Vec::new();

        // 1..6 — the six property tables, keyed by property id (`enums.md`).
        if header & pack::INT_STATS != 0 {
            let (t, d) = hash_table("PropertyInt", r, |r| Ok(r.i32()?))?;
            p.props.ints = t;
            dups.extend(d);
        }
        if header & pack::INT64_STATS != 0 {
            let (t, d) = hash_table("PropertyInt64", r, |r| Ok(r.i64()?))?;
            p.props.int64s = t;
            dups.extend(d);
        }
        if header & pack::BOOL_STATS != 0 {
            let (t, d) = hash_table("PropertyBool", r, |r| Ok(r.i32()?))?;
            p.props.bools = t;
            dups.extend(d);
        }
        if header & pack::FLOAT_STATS != 0 {
            let (t, d) = hash_table("PropertyFloat", r, |r| Ok(r.f64()?))?;
            p.props.floats = t;
            dups.extend(d);
        }
        if header & pack::STRING_STATS != 0 {
            let (t, d) = hash_table("PropertyString", r, |r| Ok(r.pstring()?))?;
            p.props.strings = t;
            dups.extend(d);
        }
        if header & pack::DATA_ID_STATS != 0 {
            let (t, d) = hash_table("PropertyDataId", r, |r| Ok(r.u32()?))?;
            p.props.data_ids = t;
            dups.extend(d);
        }
        // 7 — the spell list. `STREAMPACK` bounds its element loop; a bounded reader
        // does the same by truncating.
        if header & pack::SPELL_LIST != 0 {
            let count = r.u32()? as usize;
            let mut spells = Vec::new();
            for _ in 0..count {
                spells.push(r.u32()?);
            }
            p.spells = Some(spells);
        }
        // 8..11 — the four sub-profiles, in wire order (armour before creature
        // before weapon before hook, which is neither bit order nor struct order).
        if header & pack::ARMOR_PROFILE != 0 {
            p.armor = Some(ArmorProfile::read(r)?);
        }
        if header & pack::CREATURE_PROFILE != 0 {
            p.creature = Some(CreatureAppraisalProfile::read(r)?);
        }
        if header & pack::WEAPON_PROFILE != 0 {
            p.weapon = Some(WeaponProfile::read(r)?);
        }
        if header & pack::HOOK_PROFILE != 0 {
            p.hook = Some(HookAppraisalProfile::read(r)?);
        }
        // 12..14 — the three enchantment bitfields: armour, **weapon, resist**.
        if header & pack::ARMOR_ENCHANT != 0 {
            p.armor_enchantments = Some(r.u32()?);
        }
        if header & pack::WEAPON_ENCHANT != 0 {
            p.weapon_enchantments = Some(r.u32()?);
        }
        if header & pack::RESIST_ENCHANT != 0 {
            p.resist_enchantments = Some(r.u32()?);
        }
        // 15 — the nine base armour levels.
        if header & pack::ARMOR_LEVELS != 0 {
            let mut levels = [0i32; 9];
            for l in &mut levels {
                *l = r.i32()?;
            }
            p.armor_levels = Some(levels);
        }
        p.duplicates = dups;
        Ok(p)
    }

    /// §3.11's panel law.
    pub fn panel(&self) -> ExaminePanel {
        if self.creature.is_none() {
            return ExaminePanel::Item;
        }
        if self.props.strings.contains_key(&CHARACTER_STRING)
            || self.props.ints.contains_key(&CHARACTER_INT)
        {
            ExaminePanel::Character
        } else {
            ExaminePanel::Creature
        }
    }

    /// The window title (§3.11): `PropertyString 52` when the profile carries it —
    /// otherwise the caller falls back to the object's own name.
    pub fn title(&self) -> Option<&PString> {
        self.props.strings.get(&TITLE_STRING)
    }

    /// `InqIntEnchantmentMod` (§3.9) — the masked high half for a `PropertyInt` id,
    /// or `None` when the id has no bit, the field was not sent, or **the stat
    /// carries no enchantment at all** ([`enchantment_mod`]).
    pub fn int_enchantment_mod(&self, id: u32) -> Option<u32> {
        lookup(&ARMOR_INT_ENCHANTMENTS, id)
            .and_then(|bit| enchantment_mod(self.armor_enchantments, bit))
            .or_else(|| {
                lookup(&WEAPON_INT_ENCHANTMENTS, id)
                    .and_then(|bit| enchantment_mod(self.weapon_enchantments, bit))
            })
    }

    /// `InqFloatEnchantmentMod` (§3.9) — armour, then weapon, then resistance.
    pub fn float_enchantment_mod(&self, id: u32) -> Option<u32> {
        lookup(&ARMOR_FLOAT_ENCHANTMENTS, id)
            .and_then(|bit| enchantment_mod(self.armor_enchantments, bit))
            .or_else(|| {
                lookup(&WEAPON_FLOAT_ENCHANTMENTS, id)
                    .and_then(|bit| enchantment_mod(self.weapon_enchantments, bit))
            })
            .or_else(|| {
                lookup(&RESIST_FLOAT_ENCHANTMENTS, id)
                    .and_then(|bit| enchantment_mod(self.resist_enchantments, bit))
            })
    }

    /// Fold the six property tables onto an object's store (C5.3's apply path).
    /// Everything else a profile carries — the sub-profiles, the bitfields, the
    /// armour levels — is not a property and is kept on the profile itself.
    pub fn apply(&self, store: &mut PropertyStore) {
        for (k, v) in &self.props.ints {
            store.set(*k, PropertyValue::Int(*v));
        }
        for (k, v) in &self.props.int64s {
            store.set(*k, PropertyValue::Int64(*v));
        }
        for (k, v) in &self.props.bools {
            store.set(*k, PropertyValue::Bool(*v));
        }
        for (k, v) in &self.props.floats {
            store.set(*k, PropertyValue::Float(*v));
        }
        for (k, v) in &self.props.strings {
            store.set(*k, PropertyValue::String(v.clone()));
        }
        for (k, v) in &self.props.data_ids {
            store.set(*k, PropertyValue::DataId(*v));
        }
    }

    /// Does `store` hold every property this profile carried? The read-back the
    /// parity harness runs on all four million responses.
    pub fn matches(&self, store: &PropertyStore) -> bool {
        self.props
            .ints
            .iter()
            .all(|(k, v)| store.ints.get(k) == Some(v))
            && self
                .props
                .int64s
                .iter()
                .all(|(k, v)| store.int64s.get(k) == Some(v))
            && self
                .props
                .bools
                .iter()
                .all(|(k, v)| store.bools.get(k) == Some(v))
            && self
                .props
                .floats
                .iter()
                .all(|(k, v)| store.floats.get(k) == Some(v))
            && self
                .props
                .strings
                .iter()
                .all(|(k, v)| store.strings.get(k) == Some(v))
            && self
                .props
                .data_ids
                .iter()
                .all(|(k, v)| store.data_ids.get(k) == Some(v))
    }
}

fn lookup(map: &[(u32, u32)], id: u32) -> Option<u32> {
    map.iter().find(|(k, _)| *k == id).map(|(_, bit)| *bit)
}

/// `0x00C8` — the request (§3.2). `object == 0` is §3.2.3's cancel and is legal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentifyObject {
    /// `eventCounter_`, from the `OrderHdr`.
    pub sequence: u32,
    pub object: u32,
}

impl IdentifyObject {
    /// Decode one complete queue-3 blob, `OrderHdr` included.
    pub fn decode(buf: &[u8]) -> Result<IdentifyObject, ObjectError> {
        let mut r = Reader::new(buf);
        let magic = r.u32()?;
        if magic != GAME_ACTION {
            return Err(ObjectError::UnknownOpcode { opcode: magic });
        }
        let sequence = r.u32()?;
        let op = r.u32()?;
        if op != IDENTIFY_OBJECT {
            return Err(ObjectError::UnknownOpcode { opcode: op });
        }
        let object = r.u32()?;
        r.finish()?;
        Ok(IdentifyObject { sequence, object })
    }

    /// The 16-byte blob, `OrderHdr` included.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_ACTION);
        w.u32(self.sequence);
        w.u32(IDENTIFY_OBJECT);
        w.u32(self.object);
        w.align4(); // the sender's trailing pad — always a no-op here
        w.into_inner()
    }
}

/// The `0x00C8` GameAction payload, for the session layer to stamp with the shared
/// `eventCounter_` and send on queue 3 (`messages-outbound.md` §3.2, verbatim).
pub fn identify_object(object: u32) -> ActionPayload {
    ActionPayload::Other {
        opcode: IDENTIFY_OBJECT,
        payload: object.to_le_bytes().to_vec(),
    }
}

/// `0x00C9` — the response (§3.3), `WOrderHdr` included.
#[derive(Debug, Clone, PartialEq)]
pub struct AppraisalResponse {
    /// §4.8: the `WOrderHdr` iid is the **local player**, not the appraised object.
    pub player: u32,
    pub ordinal: u32,
    /// The appraised object.
    pub object: u32,
    pub profile: AppraisalProfile,
    /// Bytes the profile did not consume. Retail leaves none; the client's own law
    /// is `consumed <= size` (§4.10), so this is reported rather than refused.
    pub trailing: usize,
}

impl AppraisalResponse {
    pub fn decode(buf: &[u8]) -> Result<AppraisalResponse, ObjectError> {
        let mut r = Reader::new(buf);
        let magic = r.u32()?;
        if magic != GAME_EVENT {
            return Err(ObjectError::UnknownOpcode { opcode: magic });
        }
        let player = r.u32()?;
        let ordinal = r.u32()?;
        let event = r.u32()?;
        if event != APPRAISAL_RESPONSE {
            return Err(ObjectError::UnknownOpcode { opcode: event });
        }
        let object = r.u32()?;
        let profile = AppraisalProfile::read(&mut r)?;
        Ok(AppraisalResponse {
            player,
            ordinal,
            object,
            profile,
            trailing: r.remaining(),
        })
    }
}

/// `0x01CB` — `ItemAppraiseDone` (§3.10). The retail client's handler is a
/// two-instruction `return 0` stub, so this exists to be counted, not acted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppraiseDone {
    pub player: u32,
    pub ordinal: u32,
    /// Read off the wire and discarded by retail; `0` in every captured instance.
    pub word: u32,
}

impl AppraiseDone {
    pub fn decode(buf: &[u8]) -> Result<AppraiseDone, ObjectError> {
        let mut r = Reader::new(buf);
        let magic = r.u32()?;
        if magic != GAME_EVENT {
            return Err(ObjectError::UnknownOpcode { opcode: magic });
        }
        let player = r.u32()?;
        let ordinal = r.u32()?;
        let event = r.u32()?;
        if event != ITEM_APPRAISE_DONE {
            return Err(ObjectError::UnknownOpcode { opcode: event });
        }
        let word = r.u32()?;
        r.finish()?;
        Ok(AppraiseDone {
            player,
            ordinal,
            word,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::Writer;

    fn table_u32(w: &mut Writer, entries: &[(u32, u32)]) {
        w.u32((8 << 16) | entries.len() as u32);
        for (k, v) in entries {
            w.u32(*k);
            w.u32(*v);
        }
    }

    /// The wrapper + `{object, header, success}` prelude every test message shares.
    fn response(object: u32, header: u32, success: u32, body: &[u8]) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT);
        w.u32(0x5000_0001);
        w.u32(3);
        w.u32(APPRAISAL_RESPONSE);
        w.u32(object);
        w.u32(header);
        w.u32(success);
        w.bytes(body);
        w.into_inner()
    }

    #[test]
    fn the_request_is_sixteen_bytes_and_round_trips() {
        let m = IdentifyObject {
            sequence: 7,
            object: 0x8000_1234,
        };
        let bytes = m.encode();
        assert_eq!(bytes.len(), 16, "§3.1: the request is always 16 bytes");
        assert_eq!(IdentifyObject::decode(&bytes).unwrap(), m);
        // §3.2.3: object 0 is the cancel, and is legal.
        let cancel = IdentifyObject {
            sequence: 8,
            object: 0,
        };
        assert_eq!(IdentifyObject::decode(&cancel.encode()).unwrap(), cancel);
    }

    /// The GameAction payload the session layer sends is the same 16 bytes once the
    /// wrapper is stamped on.
    #[test]
    fn the_action_payload_matches_the_encoded_request() {
        let action = ac_proto::outbound::GameAction {
            sequence: 7,
            payload: identify_object(0x8000_1234),
        };
        assert_eq!(
            action.encode().unwrap(),
            IdentifyObject {
                sequence: 7,
                object: 0x8000_1234
            }
            .encode()
        );
    }

    /// The trap: a message that sets `Int` (bit 1) **and** `Int64` (bit 0x2000).
    /// Wire order puts Int64 second; ascending bit order would put it after String.
    #[test]
    fn int64_is_read_second_not_in_bit_order() {
        let mut w = Writer::new();
        table_u32(&mut w, &[(25, 275)]); // Int: Level
        w.u32((8 << 16) | 1); // Int64 table
        w.u32(1);
        w.i64(191_226_112_345);
        table_u32(&mut w, &[(5, 1)]); // Bool
        let buf = response(
            0x8000_0001,
            pack::INT_STATS | pack::INT64_STATS | pack::BOOL_STATS,
            1,
            &w.into_inner(),
        );
        let m = AppraisalResponse::decode(&buf).unwrap();
        assert_eq!(m.trailing, 0, "the profile must land on the last byte");
        assert_eq!(m.profile.props.ints[&25], 275);
        assert_eq!(m.profile.props.int64s[&1], 191_226_112_345);
        assert_eq!(m.profile.props.bools[&5], 1);
        // The ascending-bit walk reads the Int64 table's header as a Bool table and
        // desynchronises: `WIRE_ORDER` is not sorted, and that is the whole point.
        let mut ascending = pack::WIRE_ORDER;
        ascending.sort_unstable();
        assert_ne!(ascending, pack::WIRE_ORDER);
    }

    /// §3.5/§4.2: the seventh wire float is nether and the eighth electric. Byte
    /// counts cannot catch this, so it is a fixture.
    #[test]
    fn armor_profile_transposes_nether_and_electric() {
        let mut w = Writer::new();
        for v in [0.1f32, 0.2, 0.3, 0.4, 0.5, 0.6] {
            w.f32(v);
        }
        w.f32(1.0); // seventh -> nether
        w.f32(0.75); // eighth  -> electric
        let buf = response(0x8000_0002, pack::ARMOR_PROFILE, 1, &w.into_inner());
        let a = AppraisalResponse::decode(&buf)
            .unwrap()
            .profile
            .armor
            .unwrap();
        assert_eq!(a.mod_vs_nether, 1.0);
        assert_eq!(a.mod_vs_electric, 0.75);
        assert_eq!(a.wire_order()[6], a.mod_vs_nether);
        assert_eq!(a.wire_order()[7], a.mod_vs_electric);
    }

    /// §3.4: `weapon_time` is second on the wire, `weapon_skill` third — the reverse
    /// of the struct.
    #[test]
    fn weapon_profile_transposes_time_and_skill() {
        let mut w = Writer::new();
        w.u32(0x11); // damage_type, a mask
        w.i32(40); // weapon_time, second
        w.u32(45); // weapon_skill, third
        w.i32(60);
        for v in [0.5f64, 1.25, 1.5, 2.0, 1.1] {
            w.f64(v);
        }
        w.i32(1);
        let body = w.into_inner();
        assert_eq!(body.len(), 60, "§3.4: the weapon profile is 60 bytes");
        let buf = response(0x8000_0003, pack::WEAPON_PROFILE, 1, &body);
        let wp = AppraisalResponse::decode(&buf)
            .unwrap()
            .profile
            .weapon
            .unwrap();
        assert_eq!(wp.weapon_time, 40);
        assert_eq!(wp.weapon_skill, 45);
        assert_eq!(wp.max_velocity_estimated, 1);
    }

    /// §3.3's remaining out-of-bit-order pair: armour enchantments, then **weapon**,
    /// then resist.
    #[test]
    fn weapon_enchantments_are_read_before_resistances() {
        let mut w = Writer::new();
        w.u32(0x0001_0001); // armour
        w.u32(0x0002_0002); // weapon  -- bit 0x0800, read 13th
        w.u32(0x0004_0004); // resist  -- bit 0x0400, read 14th
        let buf = response(
            0x8000_0004,
            pack::ARMOR_ENCHANT | pack::WEAPON_ENCHANT | pack::RESIST_ENCHANT,
            1,
            &w.into_inner(),
        );
        let p = AppraisalResponse::decode(&buf).unwrap().profile;
        assert_eq!(p.armor_enchantments, Some(0x0001_0001));
        assert_eq!(p.weapon_enchantments, Some(0x0002_0002));
        assert_eq!(p.resist_enchantments, Some(0x0004_0004));
        // §3.9: the client hands the UI the masked high half.
        assert_eq!(p.int_enchantment_mod(28), Some(0x0001_0000));
        assert_eq!(p.float_enchantment_mod(29), Some(0x0002_0000));
        assert_eq!(p.float_enchantment_mod(66), Some(0x0004_0000));
        assert_eq!(p.float_enchantment_mod(999), None);
    }

    /// §3.6: health and max_health are outside the attributes flag; the four other
    /// vitals are inside it. And the creature header's four sizes.
    #[test]
    fn creature_profile_sizes_and_accessors() {
        let mut w = Writer::new();
        w.u32(creature_pack::ATTRIBUTES | creature_pack::ENCHANTMENTS);
        w.u32(100); // health
        w.u32(120); // max_health
        for v in [10u32, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            w.u32(v);
        }
        w.u32(0x0041_0041);
        let body = w.into_inner();
        assert_eq!(body.len(), 56, "§3.6: header 0x9 is 56 bytes");
        let buf = response(0x8000_0005, pack::CREATURE_PROFILE, 1, &body);
        let c = AppraisalResponse::decode(&buf)
            .unwrap()
            .profile
            .creature
            .unwrap();
        assert_eq!(c.attribute(1), Some(10));
        assert_eq!(c.attribute(6), Some(60));
        assert_eq!(c.vital(1), Some(120), "vital 1 is max health");
        assert_eq!(c.vital(2), Some(100), "vital 2 is health");
        assert_eq!(c.vital(3), Some(90), "vital 3 is max stamina");
        assert_eq!(c.attribute_enchantment_mod(1), Some(0x0001_0000));
        assert_eq!(c.vital_enchantment_mod(1), Some(0x0040_0000));
        assert_eq!(
            c.vital_enchantment_mod(2),
            None,
            "current vitals have no bit"
        );

        // The minimal form: 12 bytes, health and max_health only.
        let mut w = Writer::new();
        w.u32(0);
        w.u32(7);
        w.u32(9);
        let buf = response(0x8000_0005, pack::CREATURE_PROFILE, 0, &w.into_inner());
        let c = AppraisalResponse::decode(&buf)
            .unwrap()
            .profile
            .creature
            .unwrap();
        assert_eq!((c.health, c.max_health), (7, 9));
        assert!(c.attributes.is_none() && c.enchantments.is_none());
        assert_eq!(c.vital(3), None);
    }

    /// §3.14.1's index is **three**-way, and the discriminator is the LOW half.
    /// Board defect 38: reading only the high half collapses "unenchanted" onto
    /// "lowered", so every attribute on an un-buffed character painted red.
    #[test]
    fn an_unenchanted_stat_is_none_not_some_zero() {
        // Strength (bit 0x0001) raised: low AND high set.
        // Endurance (bit 0x0002) lowered: low set, high clear.
        // Everything else: neither half — unenchanted.
        let mut w = Writer::new();
        w.u32(creature_pack::ATTRIBUTES | creature_pack::ENCHANTMENTS);
        w.u32(100);
        w.u32(120);
        for v in [10u32, 20, 30, 40, 50, 60, 70, 80, 90, 100] {
            w.u32(v);
        }
        w.u32(0x0001_0003);
        let buf = response(0x8000_0007, pack::CREATURE_PROFILE, 1, &w.into_inner());
        let c = AppraisalResponse::decode(&buf)
            .unwrap()
            .profile
            .creature
            .unwrap();
        assert_eq!(
            c.attribute_enchantment_mod(1),
            Some(0x0001_0000),
            "raised: high half set => index 1"
        );
        assert_eq!(
            c.attribute_enchantment_mod(2),
            Some(0),
            "lowered: low half alone => index 2"
        );
        for id in 3..=6 {
            assert_eq!(
                c.attribute_enchantment_mod(id),
                None,
                "attribute {id} is named by neither half => index 0"
            );
        }
        // The vitals take the same rule off the same word.
        assert_eq!(c.vital_enchantment_mod(1), None, "max health unenchanted");

        // …and so does every item-side bitfield.
        let mut w = Writer::new();
        w.u32(0x0000_0001); // armour: ARMOR_LEVEL lowered (low half only)
        w.u32(0x0000_0000); // weapon: nothing at all
        let buf = response(
            0x8000_0008,
            pack::ARMOR_ENCHANT | pack::WEAPON_ENCHANT,
            1,
            &w.into_inner(),
        );
        let p = AppraisalResponse::decode(&buf).unwrap().profile;
        assert_eq!(p.int_enchantment_mod(28), Some(0), "armour level lowered");
        assert_eq!(p.float_enchantment_mod(13), None, "slash mod unenchanted");
        assert_eq!(p.int_enchantment_mod(44), None, "weapon damage unenchanted");
    }

    /// §4.3: the two undocumented creature-header bits are accepted and ignored,
    /// exactly as the retail client does — and the 80 trailing bytes they came with
    /// in the corpus are reported, not refused (§4.10).
    #[test]
    fn undocumented_creature_bits_are_ignored_and_a_tail_is_reported() {
        let mut w = Writer::new();
        w.u32(creature_pack::ENCHANTMENTS | creature_pack::UNKNOWN_2 | creature_pack::UNKNOWN_4);
        w.u32(7);
        w.u32(9);
        w.u32(0);
        w.bytes(&[0u8; 80]);
        let buf = response(0x8000_0006, pack::CREATURE_PROFILE, 1, &w.into_inner());
        let m = AppraisalResponse::decode(&buf).unwrap();
        assert_eq!(m.trailing, 80);
        assert_eq!(m.profile.creature.unwrap().header, 0x7);
    }

    /// §3.11's panel law, all three ways.
    #[test]
    fn panel_selection() {
        let mut w = Writer::new();
        table_u32(&mut w, &[(25, 275)]);
        let item = response(0x8000_0007, pack::INT_STATS, 1, &w.into_inner());
        assert_eq!(
            AppraisalResponse::decode(&item).unwrap().profile.panel(),
            ExaminePanel::Item
        );

        let mut w = Writer::new();
        w.u32(0);
        w.u32(7);
        w.u32(9);
        let creature = response(0x8000_0008, pack::CREATURE_PROFILE, 1, &w.into_inner());
        assert_eq!(
            AppraisalResponse::decode(&creature)
                .unwrap()
                .profile
                .panel(),
            ExaminePanel::Creature
        );

        // A creature profile plus `PropertyInt 261` is a character.
        let mut w = Writer::new();
        table_u32(&mut w, &[(CHARACTER_INT, 12)]);
        w.u32(0);
        w.u32(7);
        w.u32(9);
        let character = response(
            0x8000_0009,
            pack::INT_STATS | pack::CREATURE_PROFILE,
            1,
            &w.into_inner(),
        );
        assert_eq!(
            AppraisalResponse::decode(&character)
                .unwrap()
                .profile
                .panel(),
            ExaminePanel::Character
        );
    }

    /// §4.10: a sub-object is bounded by the **remainder**, not the message length.
    /// A truncated armour profile is refused instead of read past the end.
    #[test]
    fn a_truncated_sub_object_is_refused() {
        let mut w = Writer::new();
        for v in [0.1f32, 0.2, 0.3] {
            w.f32(v);
        }
        let buf = response(0x8000_000A, pack::ARMOR_PROFILE, 1, &w.into_inner());
        assert!(matches!(
            AppraisalResponse::decode(&buf),
            Err(ObjectError::ShortSubObject {
                what: "ArmorProfile",
                need: 32,
                have: 12
            })
        ));
    }

    #[test]
    fn an_undefined_header_bit_is_refused() {
        let buf = response(0x8000_000B, 0x8000, 1, &[]);
        assert!(matches!(
            AppraisalResponse::decode(&buf),
            Err(ObjectError::UndefinedHeaderBits { bad: 0x8000, .. })
        ));
    }

    /// The spell list, the nine armour levels, and the hook block — the three
    /// remaining shapes, and a store apply + read-back over the tables.
    #[test]
    fn spells_levels_hook_and_the_store_apply() {
        let mut w = Writer::new();
        table_u32(&mut w, &[(28, 200)]); // Int: ArmorLevel
        w.u32((8 << 16) | 1); // String table
        w.u32(TITLE_STRING);
        w.pstring(&PString::new("Sturdy Iron Key"));
        w.u32(3); // spell list
        for id in [157u32, 1042, 2081] {
            w.u32(id);
        }
        w.u32(hook_bf::INSCRIBABLE); // hook
        w.u32(0x0000_0004);
        w.u32(0x1); // AMMO_ARROW
        for l in 1..=9i32 {
            w.i32(l * 10);
        }
        let buf = response(
            0x8000_000C,
            pack::INT_STATS
                | pack::STRING_STATS
                | pack::SPELL_LIST
                | pack::HOOK_PROFILE
                | pack::ARMOR_LEVELS,
            1,
            &w.into_inner(),
        );
        let m = AppraisalResponse::decode(&buf).unwrap();
        assert_eq!(m.trailing, 0);
        let p = m.profile;
        assert_eq!(p.spells.as_deref(), Some(&[157u32, 1042, 2081][..]));
        assert_eq!(p.armor_levels.unwrap()[8], 90);
        assert_eq!(p.hook.unwrap().ammo_type, 0x1);
        assert_eq!(
            p.title().map(PString::text).as_deref(),
            Some("Sturdy Iron Key")
        );

        let mut store = PropertyStore::new();
        assert!(!p.matches(&store));
        p.apply(&mut store);
        assert!(p.matches(&store));
        assert_eq!(store.ints[&28], 200);
        assert_eq!(store.keys(crate::PropertyKind::Int), vec![28]);
    }

    /// §3.10: the appraise-done message is two words and is inert.
    #[test]
    fn appraise_done_is_twenty_bytes() {
        let mut w = Writer::new();
        w.u32(GAME_EVENT);
        w.u32(0x5000_0001);
        w.u32(4);
        w.u32(ITEM_APPRAISE_DONE);
        w.u32(0);
        let buf = w.into_inner();
        assert_eq!(buf.len(), 20);
        let m = AppraiseDone::decode(&buf).unwrap();
        assert_eq!(m.word, 0);
        assert_eq!(m.player, 0x5000_0001);
    }

    /// One byte over or under the profile: under fails, over is *reported* — the
    /// asymmetry §4.10 describes.
    #[test]
    fn short_fails_and_long_is_reported() {
        let mut w = Writer::new();
        table_u32(&mut w, &[(25, 275)]);
        let body = w.into_inner();
        let buf = response(0x8000_000D, pack::INT_STATS, 1, &body);
        assert_eq!(AppraisalResponse::decode(&buf).unwrap().trailing, 0);
        let mut long = buf.clone();
        long.push(0);
        assert_eq!(AppraisalResponse::decode(&long).unwrap().trailing, 1);
        assert!(AppraisalResponse::decode(&buf[..buf.len() - 1]).is_err());
    }
}

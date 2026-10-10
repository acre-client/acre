//! The qualities blob — `specs/types/qualities.md` §3.4–§3.7.
//!
//! `CBaseQualities` is the eight typed tables; `CACQualities` is that plus up to
//! twelve optional sub-objects. Two things in here are traps the spec found by
//! exact-consumption failures on real captures, and both are load-bearing:
//!
//! 1. **`CBaseQualities` packs Int64 second**, between Int and Bool — the wire order
//!    is not the bit order (§3.4). Every player has Int64 properties (total and
//!    available XP), so walking the bits numerically mis-parses every player.
//! 2. **`CEnchantmentRegistry` packs vitae last**, after the cooldown list, even
//!    though its bit is lower (§3.6.5). Getting it backwards mis-parses every
//!    character that has died.
//!
//! `CACQualities`' own sub-object order is likewise not its bit order: `0x100` and
//! `0x200` are packed fourth and fifth, before `0x008`.
//!
//! The six sub-objects retail never sends (`Body`, `CEmoteTable`, `PageDataList` and
//! the three generator structures) are **refused**, not guessed: their element
//! layouts are UNKNOWN in the spec (§3.6.3, §3.6.6), and a blob that carries one
//! fails loudly instead of silently mis-parsing.

use std::collections::BTreeMap;

use ac_proto::wire::{PString, Reader, Writer};

use crate::enums::{ac_header, SkillAdvancementClass, ATTRIBUTE_CACHE_ALL, BASE_HEADER_BITS};
use crate::packed::{
    check_header_bits, hash_table, hash_table_sized, list, write_hash_table, Duplicate,
};
use crate::store::{Position, PropertyStore, PropertyValue};
use crate::ObjectError;

/// `qualities.md` §3.1 — the minimum `size` each fixed-shape `UnPack` demands before
/// it will move the cursor. Read out of both images by the spec's recipe. A
/// bounds-checked reader rejects the same short payloads by truncation; the numbers
/// are kept because they are the client's actual gate, and the tests use them.
pub mod min_size {
    pub const AC_QUALITIES: usize = 4;
    pub const BASE_QUALITIES: usize = 4;
    pub const ATTRIBUTE: usize = 12;
    pub const SECONDARY_ATTRIBUTE: usize = 16;
    pub const SKILL: usize = 28;
    pub const ENCHANTMENT: usize = 48;
    pub const CREATION_PROFILE: usize = 24;
    pub const ARMOR_CACHE: usize = 36;
    pub const SPELL_BOOK_PAGE: usize = 4;
}

/// [`hash_table`], with the discarded keys appended to `dups` — the shape every
/// caller here wants, since a repeat is an observation rather than a value.
fn table_map<V>(
    what: &'static str,
    r: &mut Reader<'_>,
    dups: &mut Vec<Duplicate>,
    value: impl FnMut(&mut Reader<'_>) -> Result<V, ObjectError>,
) -> Result<BTreeMap<u32, V>, ObjectError> {
    let (t, d) = hash_table(what, r, value)?;
    dups.extend(d);
    Ok(t)
}

/// The same, as an iterable — for the loops that fold a table into the store.
fn table<V>(
    what: &'static str,
    r: &mut Reader<'_>,
    dups: &mut Vec<Duplicate>,
    value: impl FnMut(&mut Reader<'_>) -> Result<V, ObjectError>,
) -> Result<BTreeMap<u32, V>, ObjectError> {
    table_map(what, r, dups, value)
}

/// One attribute: three `u32` (§3.6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute {
    /// Levels bought.
    pub ranks: u32,
    /// The value chosen at character creation.
    pub init_level: u32,
    pub xp_spent: u32,
}

impl Attribute {
    pub fn read(r: &mut Reader<'_>) -> Result<Attribute, ObjectError> {
        Ok(Attribute {
            ranks: r.u32()?,
            init_level: r.u32()?,
            xp_spent: r.u32()?,
        })
    }
}

/// A vital: an [`Attribute`] plus the *current* (damaged/drained) value. The maximum
/// is derived, not sent (§3.6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecondaryAttribute {
    pub base: Attribute,
    pub current: u32,
}

impl SecondaryAttribute {
    pub fn read(r: &mut Reader<'_>) -> Result<SecondaryAttribute, ObjectError> {
        Ok(SecondaryAttribute {
            base: Attribute::read(r)?,
            current: r.u32()?,
        })
    }
}

/// `AttributeCache` — six attributes and three vitals behind one mask (§3.6.1).
/// Wire order is bit order here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AttributeCache {
    pub mask: u32,
    /// Strength, Endurance, Quickness, Coordination, Focus, Self — mask bits
    /// `0x001`..`0x020`.
    pub attributes: [Option<Attribute>; 6],
    /// Health, Stamina, Mana — mask bits `0x040`, `0x080`, `0x100`.
    pub vitals: [Option<SecondaryAttribute>; 3],
}

impl AttributeCache {
    pub fn read(r: &mut Reader<'_>) -> Result<AttributeCache, ObjectError> {
        let mask = r.u32()?;
        check_header_bits("ATTRIBUTE_CACHE_MASK", mask, ATTRIBUTE_CACHE_ALL)?;
        let mut c = AttributeCache {
            mask,
            ..AttributeCache::default()
        };
        for (i, slot) in c.attributes.iter_mut().enumerate() {
            if mask & (1 << i) != 0 {
                *slot = Some(Attribute::read(r)?);
            }
        }
        for (i, slot) in c.vitals.iter_mut().enumerate() {
            if mask & (0x40 << i) != 0 {
                *slot = Some(SecondaryAttribute::read(r)?);
            }
        }
        Ok(c)
    }
}

/// One entry of the skill table — 28 bytes (§3.6.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Skill {
    /// The low half of the first `u32`.
    pub ranks: u16,
    /// The high half. Retail sends 1; see [`Skill::is_legacy`].
    pub version: u16,
    pub training: SkillAdvancementClass,
    pub xp_spent: u32,
    /// The training/specialisation bonus fixed at creation.
    pub init_level: u32,
    /// The last difficulty rolled against.
    pub resistance_of_last_check: i32,
    /// The wire value — seconds since the skill's last use (§3.6.2, A·R376).
    pub last_used_time_wire: f64,
    /// `_last_used_time` — what retail stores: `Timer::cur_time − wire` (§3.6.2,
    /// `Skill::UnPack`). This crate has no clock, so [`Skill::read`] leaves the wire value
    /// here and the client's store runs [`Skill::rebase`] with its `Timer::cur_time`
    /// (item OL1), as `Enchantment::UnPack`'s rebase is run at the store (item ES1).
    pub last_used_time: f64,
}

impl Skill {
    pub fn read(r: &mut Reader<'_>) -> Result<Skill, ObjectError> {
        let packed = r.u32()?;
        let training_raw = r.u32()?;
        let training =
            SkillAdvancementClass::from_u32(training_raw).ok_or(ObjectError::BadEnum {
                what: "SKILL_ADVANCEMENT_CLASS",
                got: training_raw,
            })?;
        let xp_spent = r.u32()?;
        let init_level = r.u32()?;
        let resistance_of_last_check = r.i32()?;
        let wire = r.f64()?;
        Ok(Skill {
            ranks: (packed & 0xFFFF) as u16,
            version: (packed >> 16) as u16,
            training,
            xp_spent,
            init_level,
            resistance_of_last_check,
            last_used_time_wire: wire,
            last_used_time: wire,
        })
    }

    /// `version == 0` marks pre-revamp data: the client folds `init_level` into
    /// `ranks` through `Skill::AdjPP` and zeroes it. **`AdjPP`'s arithmetic is not in
    /// the spec**, and retail sends `version == 1`, so this crate decodes the entry
    /// and reports the condition rather than inventing the fold.
    pub fn is_legacy(&self) -> bool {
        self.version == 0
    }

    /// `Skill::UnPack`'s rebase (§3.6.2, item OL1): `_last_used_time = Timer::cur_time −
    /// wire_value`, on the storing client's clock.
    pub fn rebase(&mut self, cur_time: f64) {
        self.last_used_time = cur_time - self.last_used_time_wire;
    }
}

/// One page of `CSpellBook`, in whichever of its **two wire forms** the leading
/// float selects (§3.6.4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SpellBookPage {
    /// `v >= 2.0`: four bytes, `casting_likelihood = v - 2.0`. Retail sends exactly
    /// `2.0f`, so the likelihood is `0.0`.
    Retail { casting_likelihood: f32 },
    /// `v < 2.0`: twelve bytes — the float, four bytes the client skips entirely,
    /// then a `u32` stored in the likelihood slot as a raw dword. DERIVED from the
    /// instruction stream; it occurs in no captured spell book.
    Legacy { marker: f32, raw: u32 },
}

impl SpellBookPage {
    pub fn read(r: &mut Reader<'_>) -> Result<SpellBookPage, ObjectError> {
        let v = r.f32()?;
        if v >= 2.0 {
            Ok(SpellBookPage::Retail {
                casting_likelihood: v - 2.0,
            })
        } else {
            r.skip(4)?;
            Ok(SpellBookPage::Legacy {
                marker: v,
                raw: r.u32()?,
            })
        }
    }
}

// §3.6.5's `Enchantment` and its `StatMod` are the **same record** the eight
// `net/messages-inbound.md` §3.11 enchantment events carry -- one record, two
// carriers, as §3.11.2 states. Their codec therefore lives in `ac-proto`, which owns
// wire layout, and this module re-exports it rather than keeping a second copy that
// could drift. The login blob's job here is only to *place* the record inside
// `CEnchantmentRegistry`.
pub use ac_proto::magicevents::{Enchantment, StatMod};

/// `Enchantment::read` in this module's error type, for [`list`].
fn read_enchantment(r: &mut Reader<'_>) -> Result<Enchantment, ObjectError> {
    Ok(Enchantment::read(r)?)
}

/// `CEnchantmentRegistry` (§3.6.5). **Wire order is `0x1, 0x2, 0x8, 0x4`** — vitae
/// is a single `Enchantment`, not a list, and it is packed *last*.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnchantmentRegistry {
    pub header: u32,
    pub multiplicative: Vec<Enchantment>,
    pub additive: Vec<Enchantment>,
    pub cooldown: Vec<Enchantment>,
    pub vitae: Option<Enchantment>,
}

impl EnchantmentRegistry {
    pub fn read(r: &mut Reader<'_>) -> Result<EnchantmentRegistry, ObjectError> {
        let header = r.u32()?;
        check_header_bits(
            "EnchantmentRegistryPackHeader",
            header,
            crate::enums::enchantment_header::ALL,
        )?;
        let mut reg = EnchantmentRegistry {
            header,
            ..EnchantmentRegistry::default()
        };
        if header & crate::enums::enchantment_header::MULTIPLICATIVE != 0 {
            reg.multiplicative = list(r, read_enchantment)?;
        }
        if header & crate::enums::enchantment_header::ADDITIVE != 0 {
            reg.additive = list(r, read_enchantment)?;
        }
        if header & crate::enums::enchantment_header::COOLDOWN != 0 {
            reg.cooldown = list(r, read_enchantment)?;
        }
        if header & crate::enums::enchantment_header::VITAE != 0 {
            reg.vitae = Some(Enchantment::read(r)?);
        }
        Ok(reg)
    }

    /// Every enchantment the registry holds, in wire order.
    pub fn all(&self) -> impl Iterator<Item = &Enchantment> {
        self.multiplicative
            .iter()
            .chain(&self.additive)
            .chain(&self.cooldown)
            .chain(self.vitae.iter())
    }
}

/// Six `u32` (§3.6.6). Never sent to a retail client; framing fully derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreationProfile {
    pub weenie_class_id: u32,
    pub try_to_bond: u32,
    pub palette: u32,
    pub rest: [u32; 3],
}

impl CreationProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<CreationProfile, ObjectError> {
        Ok(CreationProfile {
            weenie_class_id: r.u32()?,
            try_to_bond: r.u32()?,
            palette: r.u32()?,
            rest: [r.u32()?, r.u32()?, r.u32()?],
        })
    }
}

/// `CBaseQualities` — the eight typed property tables (§3.4).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BaseQualities {
    pub header: u32,
    /// `WeenieType`; 10 (`Creature`) in every captured `PlayerDescription`. The full
    /// enum is M6's, so this stays a number.
    pub weenie_type: u32,
    pub props: PropertyStore,
    /// Keys a table repeated and the decode threw away ([`crate::packed::hash_table`]).
    /// Empty for all but a handful of captured messages.
    pub duplicates: Vec<Duplicate>,
}

impl BaseQualities {
    pub fn read(r: &mut Reader<'_>) -> Result<BaseQualities, ObjectError> {
        let header = r.u32()?;
        check_header_bits("CBaseQualities", header, BASE_HEADER_BITS)?;
        let weenie_type = r.u32()?;
        let mut props = PropertyStore::new();
        let mut duplicates = Vec::new();

        // IN WIRE ORDER (§3.4) — Int64 second, not last.
        if header & 0x01 != 0 {
            for (k, v) in table("PropertyInt", r, &mut duplicates, |r| Ok(r.i32()?))? {
                props.ints.insert(k, v);
            }
        }
        if header & 0x80 != 0 {
            for (k, v) in table("PropertyInt64", r, &mut duplicates, |r| Ok(r.i64()?))? {
                props.int64s.insert(k, v);
            }
        }
        if header & 0x02 != 0 {
            for (k, v) in table("PropertyBool", r, &mut duplicates, |r| Ok(r.i32()?))? {
                props.bools.insert(k, v);
            }
        }
        if header & 0x04 != 0 {
            for (k, v) in table("PropertyFloat", r, &mut duplicates, |r| Ok(r.f64()?))? {
                props.floats.insert(k, v);
            }
        }
        if header & 0x10 != 0 {
            for (k, v) in table("PropertyString", r, &mut duplicates, |r| Ok(r.pstring()?))? {
                props.strings.insert(k, v);
            }
        }
        if header & 0x08 != 0 {
            for (k, v) in table("PropertyDataId", r, &mut duplicates, |r| Ok(r.u32()?))? {
                props.data_ids.insert(k, v);
            }
        }
        if header & 0x40 != 0 {
            for (k, v) in table("PropertyInstanceId", r, &mut duplicates, |r| Ok(r.u32()?))? {
                props.instance_ids.insert(k, v);
            }
        }
        if header & 0x20 != 0 {
            for (k, v) in table("PropertyPosition", r, &mut duplicates, |r| {
                Ok(Position::read(r)?)
            })? {
                props.positions.insert(k, v);
            }
        }
        Ok(BaseQualities {
            header,
            weenie_type,
            props,
            duplicates,
        })
    }

    /// A `String`-typed property, as text where the bytes allow it.
    pub fn string(&self, id: u32) -> Option<&PString> {
        self.props.strings.get(&id)
    }

    /// Any property, by table and id.
    pub fn get(&self, kind: crate::enums::PropertyKind, id: u32) -> Option<PropertyValue> {
        self.props.get(kind, id)
    }
}

/// `CACQualities` — the creature qualities blob (§3.5).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcQualities {
    pub base: BaseQualities,
    pub header: u32,
    /// **A DataID, not a flag** (§3.5): the client hands it to `DBObj::SetDID`. It is
    /// 1 in most captured messages and `0xA9D8`/`0xA9D9` in the rest, which is what
    /// settles it — ACE's "has health boolean" reading cannot hold both. Nothing
    /// later reads it back; a client must simply not *validate* it as a boolean.
    pub dbo_did: u32,
    pub attributes: Option<AttributeCache>,
    pub skills: Option<BTreeMap<u32, Skill>>,
    pub spell_book: Option<BTreeMap<u32, SpellBookPage>>,
    pub enchantments: Option<EnchantmentRegistry>,
    pub event_filter: Option<Vec<u32>>,
    pub creation_profiles: Option<Vec<CreationProfile>>,
    /// The four sub-object *level* / *advancement-class* update forms, recorded as
    /// sent (`updates.md` §3.5.3, and the note on [`crate::registry`]): the spec
    /// names the setters but not which field of `Skill` / `Attribute` /
    /// `SecondaryAttribute` each one writes, and the wire ids do not map one-to-one
    /// onto the structs' slots. Keyed by the property id the message carried.
    /// Never populated by the blob decode -- only by an update.
    /// Every key any table under this blob repeated, base included.
    pub duplicates: Vec<Duplicate>,
    pub skill_levels: BTreeMap<u32, i32>,
    pub skill_advancement: BTreeMap<u32, u32>,
    pub attribute_levels: BTreeMap<u32, u32>,
    pub vital_levels: BTreeMap<u32, u32>,
}

impl AcQualities {
    pub fn read(r: &mut Reader<'_>) -> Result<AcQualities, ObjectError> {
        let base = BaseQualities::read(r)?;
        let header = r.u32()?;
        check_header_bits("CACQualities", header, ac_header::ALL)?;
        let dbo_did = r.u32()?;
        let mut q = AcQualities {
            duplicates: base.duplicates.clone(),
            base,
            header,
            dbo_did,
            ..AcQualities::default()
        };

        // IN WIRE ORDER (§3.5) — 0x100 and 0x200 come fourth and fifth, before 0x008.
        if header & ac_header::ATTRIBUTES != 0 {
            q.attributes = Some(AttributeCache::read(r)?);
        }
        if header & ac_header::SKILLS != 0 {
            let (t, d) = hash_table("Skill", r, Skill::read)?;
            q.duplicates.extend(d);
            q.skills = Some(t);
        }
        if header & ac_header::BODY != 0 {
            // §3.6.3: `BodyPart`'s trailing selection data has no known length rule
            // and the field appears in no captured message.
            return Err(ObjectError::Unspecified { what: "Body" });
        }
        if header & ac_header::SPELL_BOOK != 0 {
            let (t, d) = hash_table("CSpellBook", r, SpellBookPage::read)?;
            q.duplicates.extend(d);
            q.spell_book = Some(t);
        }
        if header & ac_header::ENCHANTMENTS != 0 {
            q.enchantments = Some(EnchantmentRegistry::read(r)?);
        }
        if header & ac_header::EVENT_FILTER != 0 {
            // `u32 count`, then `count` x `u32` (§3.6.6). The client's own length
            // gate uses the *previous* count (§4.6); a bounds-checked reader does
            // not reproduce that bug, and nothing on the wire exercises it.
            let n = r.u32()?;
            let mut ids = Vec::new();
            for _ in 0..n {
                ids.push(r.u32()?);
            }
            q.event_filter = Some(ids);
        }
        if header & ac_header::EMOTE_TABLE != 0 {
            return Err(ObjectError::Unspecified {
                what: "CEmoteTable",
            });
        }
        if header & ac_header::CREATION_PROFILES != 0 {
            q.creation_profiles = Some(list(r, CreationProfile::read)?);
        }
        if header & ac_header::PAGE_DATA != 0 {
            return Err(ObjectError::Unspecified {
                what: "PageDataList",
            });
        }
        if header & ac_header::GENERATOR_TABLE != 0 {
            return Err(ObjectError::Unspecified {
                what: "GeneratorTable",
            });
        }
        if header & ac_header::GENERATOR_REGISTRY != 0 {
            return Err(ObjectError::Unspecified {
                what: "GeneratorRegistry",
            });
        }
        if header & ac_header::GENERATOR_QUEUE != 0 {
            return Err(ObjectError::Unspecified {
                what: "GeneratorQueue",
            });
        }
        Ok(q)
    }
}

/// `GenericQualitiesData` — the four-table sibling of `CBaseQualities` used for the
/// player's client-side option store (§3.7). Here the wire order **is** bit order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenericQualities {
    pub header: u32,
    pub ints: BTreeMap<u32, i32>,
    pub bools: BTreeMap<u32, i32>,
    pub floats: BTreeMap<u32, f64>,
    pub strings: BTreeMap<u32, PString>,
    pub duplicates: Vec<Duplicate>,
    /// The four senders' own bucket counts, in wire order (int, bool, float,
    /// string) — carried only so the `0x01A1` save can put back the half word it
    /// was handed (`messages-outbound.md` §3.20.2: `table_size` is not derivable
    /// from the count). `0` means "this table never came off a wire".
    pub table_sizes: [u32; 4],
}

impl GenericQualities {
    pub fn read(r: &mut Reader<'_>) -> Result<GenericQualities, ObjectError> {
        use crate::enums::generic_header as bit;
        let header = r.u32()?;
        check_header_bits("GenericQualitiesPackHeader", header, bit::ALL)?;
        let mut g = GenericQualities {
            header,
            ..GenericQualities::default()
        };
        if header & bit::INT != 0 {
            let (t, d, n) = hash_table_sized("GenericQualities Int", r, |r| Ok(r.i32()?))?;
            g.duplicates.extend(d);
            g.ints = t;
            g.table_sizes[0] = n;
        }
        if header & bit::BOOL != 0 {
            let (t, d, n) = hash_table_sized("GenericQualities Bool", r, |r| Ok(r.i32()?))?;
            g.duplicates.extend(d);
            g.bools = t;
            g.table_sizes[1] = n;
        }
        if header & bit::FLOAT != 0 {
            let (t, d, n) = hash_table_sized("GenericQualities Float", r, |r| Ok(r.f64()?))?;
            g.duplicates.extend(d);
            g.floats = t;
            g.table_sizes[2] = n;
        }
        if header & bit::STRING != 0 {
            let (t, d, n) = hash_table_sized("GenericQualities String", r, |r| Ok(r.pstring()?))?;
            g.duplicates.extend(d);
            g.strings = t;
            g.table_sizes[3] = n;
        }
        Ok(g)
    }

    /// `GenericQualitiesData::Pack` — the inverse of [`GenericQualities::read`],
    /// for the `0x01A1` bulk save (`messages-outbound.md` §3.20.2). The header is
    /// written as it stands: which tables are present is the caller's, and the four
    /// bits are tested in the same wire order they are read in.
    ///
    /// A table that repeated a key on the way in cannot be reproduced — the decode
    /// threw the duplicate away (`packed::hash_table`) — so the re-encode is one
    /// entry shorter there. `duplicates` is what says so.
    pub fn write(&self, w: &mut Writer) {
        use crate::enums::generic_header as bit;
        w.u32(self.header);
        if self.header & bit::INT != 0 {
            write_hash_table(w, self.table_sizes[0], &self.ints, |w, v| w.i32(*v));
        }
        if self.header & bit::BOOL != 0 {
            write_hash_table(w, self.table_sizes[1], &self.bools, |w, v| w.i32(*v));
        }
        if self.header & bit::FLOAT != 0 {
            write_hash_table(w, self.table_sizes[2], &self.floats, |w, v| w.f64(*v));
        }
        if self.header & bit::STRING != 0 {
            write_hash_table(w, self.table_sizes[3], &self.strings, |w, v| w.pstring(v));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::Writer;

    fn skill_bytes(w: &mut Writer, ranks: u16, version: u16, training: u32) {
        w.u32((u32::from(version) << 16) | u32::from(ranks));
        w.u32(training);
        w.u32(100); // xp_spent
        w.u32(10); // init_level
        w.i32(-1); // resistance_of_last_check
        w.f64(1234.5);
    }

    #[test]
    fn skill_is_28_bytes_with_a_packed_version_half_word() {
        let mut w = Writer::new();
        skill_bytes(&mut w, 208, 1, 3);
        let buf = w.into_inner();
        assert_eq!(buf.len(), min_size::SKILL);
        let mut r = Reader::new(&buf);
        let s = Skill::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(s.ranks, 208);
        assert_eq!(s.version, 1);
        assert!(!s.is_legacy());
        assert_eq!(s.training, SkillAdvancementClass::Specialized);
        // The stored time is the clock minus the wire value, not the wire value (the
        // store's rebase, item OL1).
        let mut s = s;
        s.rebase(2000.0);
        assert_eq!(s.last_used_time, 2000.0 - 1234.5);
    }

    #[test]
    fn skill_version_zero_is_legacy_and_a_bad_training_state_is_refused() {
        let mut w = Writer::new();
        skill_bytes(&mut w, 5, 0, 1);
        let buf = w.into_inner();
        assert!(Skill::read(&mut Reader::new(&buf)).unwrap().is_legacy());

        let mut w = Writer::new();
        skill_bytes(&mut w, 5, 1, 4); // one past Specialized
        let buf = w.into_inner();
        assert!(matches!(
            Skill::read(&mut Reader::new(&buf)),
            Err(ObjectError::BadEnum { got: 4, .. })
        ));
    }

    /// Every `SKILL_ADVANCEMENT_CLASS` value the wire can carry — including
    /// `Undef`, which `updates.md` §4.6 observed 59 times.
    #[test]
    fn every_training_state_decodes() {
        for (v, want) in [
            (0, SkillAdvancementClass::Undef),
            (1, SkillAdvancementClass::Untrained),
            (2, SkillAdvancementClass::Trained),
            (3, SkillAdvancementClass::Specialized),
        ] {
            let mut w = Writer::new();
            skill_bytes(&mut w, 1, 1, v);
            let buf = w.into_inner();
            assert_eq!(Skill::read(&mut Reader::new(&buf)).unwrap().training, want);
        }
    }

    #[test]
    fn a_short_skill_is_truncated_not_misread() {
        let mut w = Writer::new();
        skill_bytes(&mut w, 1, 1, 1);
        let buf = w.into_inner();
        for n in 0..min_size::SKILL {
            assert!(
                Skill::read(&mut Reader::new(&buf[..n])).is_err(),
                "{n} bytes"
            );
        }
    }

    /// The spell book's selector: `>= 2.0` is the 4-byte retail form, `< 2.0` the
    /// 12-byte legacy one. `2.0` itself is the retail branch.
    #[test]
    fn spell_book_page_selects_on_2_0() {
        let mut w = Writer::new();
        w.f32(2.0);
        let buf = w.into_inner();
        assert_eq!(buf.len(), min_size::SPELL_BOOK_PAGE);
        let mut r = Reader::new(&buf);
        assert_eq!(
            SpellBookPage::read(&mut r).unwrap(),
            SpellBookPage::Retail {
                casting_likelihood: 0.0
            }
        );
        r.finish().unwrap();

        let mut w = Writer::new();
        w.f32(2.5);
        let buf = w.into_inner();
        assert_eq!(
            SpellBookPage::read(&mut Reader::new(&buf)).unwrap(),
            SpellBookPage::Retail {
                casting_likelihood: 0.5
            }
        );

        let mut w = Writer::new();
        w.f32(1.0);
        w.u32(0xDEAD_BEEF); // skipped entirely
        w.u32(0x1234);
        let buf = w.into_inner();
        assert_eq!(buf.len(), 12);
        let mut r = Reader::new(&buf);
        assert_eq!(
            SpellBookPage::read(&mut r).unwrap(),
            SpellBookPage::Legacy {
                marker: 1.0,
                raw: 0x1234
            }
        );
        r.finish().unwrap();
    }

    fn enchantment_bytes(w: &mut Writer, version: u16) {
        w.u32(1234); // spell id
        w.u32((u32::from(version) << 16) | 7); // category | version
        w.i32(3); // power level
        w.f64(-60.0); // start time offset: started 60 s ago
        w.f64(300.0); // duration
        w.u32(0x8000_0001); // caster
        w.f32(0.0);
        w.f32(0.0);
        w.f64(-30.0); // last degraded
        w.u32(0x0100_0001); // stat mod type
        w.u32(6); // stat mod key
        w.f32(2.5); // stat mod value
        if version >= 1 {
            w.u32(99); // spell set id
        }
    }

    /// 60 bytes at `version == 0`, 64 at `version >= 1` — the one flag-gated field
    /// in the struct.
    #[test]
    fn enchantment_length_is_version_gated() {
        for (version, len) in [(0u16, 60usize), (1, 64), (2, 64)] {
            let mut w = Writer::new();
            enchantment_bytes(&mut w, version);
            let buf = w.into_inner();
            assert_eq!(buf.len(), len, "version {version}");
            let mut r = Reader::new(&buf);
            let e = Enchantment::read(&mut r).unwrap();
            r.finish().unwrap();
            assert_eq!(e.version, version);
            assert_eq!(e.spell_set_id.is_some(), version >= 1);
            assert_eq!(e.category, 7);
            // Both enchantment times are *added* to the clock, unlike the skill.
            assert_eq!(e.start_time_at(1000.0), 940.0);
            assert_eq!(e.last_time_degraded_at(1000.0), 970.0);
        }
    }

    /// The registry's wire order is `0x1, 0x2, 0x8, 0x4`: vitae last, after the
    /// cooldown list. Decoding it in bit order would read the vitae bytes as a
    /// cooldown count and leave the message short.
    #[test]
    fn enchantment_registry_packs_vitae_last() {
        let mut w = Writer::new();
        w.u32(0xF); // all four present
        w.i32(1);
        enchantment_bytes(&mut w, 1); // multiplicative
        w.i32(0); // additive: empty list
        w.i32(2);
        enchantment_bytes(&mut w, 1); // cooldown
        enchantment_bytes(&mut w, 1);
        enchantment_bytes(&mut w, 1); // vitae, a bare struct
        let buf = w.into_inner();

        let mut r = Reader::new(&buf);
        let reg = EnchantmentRegistry::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(reg.multiplicative.len(), 1);
        assert!(reg.additive.is_empty());
        assert_eq!(reg.cooldown.len(), 2);
        assert!(reg.vitae.is_some());
        assert_eq!(reg.all().count(), 4);
    }

    #[test]
    fn attribute_cache_mask_gates_each_slot() {
        // Only Strength (0x001) and Mana (0x100).
        let mut w = Writer::new();
        w.u32(0x101);
        w.u32(100);
        w.u32(10);
        w.u32(0); // Strength
        w.u32(50);
        w.u32(5);
        w.u32(0);
        w.u32(42); // Mana + current
        let buf = w.into_inner();
        let mut r = Reader::new(&buf);
        let c = AttributeCache::read(&mut r).unwrap();
        r.finish().unwrap();
        assert!(c.attributes[0].is_some());
        assert!(c.attributes[1..].iter().all(Option::is_none));
        assert_eq!(c.vitals[2].unwrap().current, 42);
        assert!(c.vitals[0].is_none() && c.vitals[1].is_none());

        // A mask bit outside 0x1FF is refused rather than silently ignored.
        let mut w = Writer::new();
        w.u32(0x200);
        let buf = w.into_inner();
        assert!(matches!(
            AttributeCache::read(&mut Reader::new(&buf)),
            Err(ObjectError::UndefinedHeaderBits { .. })
        ));
    }

    /// `CBaseQualities` packs Int64 **second**. Building a blob with an Int and an
    /// Int64 and decoding it proves the order: with the bits walked numerically the
    /// Int64 table would be read as a Position table and the parse would not land.
    #[test]
    fn base_qualities_packs_int64_second() {
        let mut w = Writer::new();
        w.u32(0x01 | 0x80 | 0x02); // Int, Int64, Bool
        w.u32(10); // weenie type: Creature
        w.u32((4 << 16) | 1); // Int table
        w.u32(25);
        w.i32(275);
        w.u32((4 << 16) | 1); // Int64 table -- second
        w.u32(1);
        w.i64(191_226_112_345);
        w.u32((4 << 16) | 1); // Bool table
        w.u32(44);
        w.i32(0);
        let buf = w.into_inner();

        let mut r = Reader::new(&buf);
        let q = BaseQualities::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(q.weenie_type, 10);
        assert_eq!(q.props.ints[&25], 275);
        assert_eq!(q.props.int64s[&1], 191_226_112_345);
        assert_eq!(q.props.bools[&44], 0);
        assert_eq!(q.props.len(), 3);
    }

    #[test]
    fn base_qualities_refuses_undefined_header_bits() {
        let mut w = Writer::new();
        w.u32(0x0100);
        w.u32(10);
        let buf = w.into_inner();
        assert!(matches!(
            BaseQualities::read(&mut Reader::new(&buf)),
            Err(ObjectError::UndefinedHeaderBits { bad: 0x0100, .. })
        ));
    }

    fn empty_base(w: &mut Writer) {
        w.u32(0); // no tables
        w.u32(10);
    }

    /// The sub-objects retail never sends are refused, not guessed (§3.6.6).
    #[test]
    fn unspecified_sub_objects_raise() {
        for (bit, what) in [
            (ac_header::BODY, "Body"),
            (ac_header::EMOTE_TABLE, "CEmoteTable"),
            (ac_header::PAGE_DATA, "PageDataList"),
            (ac_header::GENERATOR_TABLE, "GeneratorTable"),
            (ac_header::GENERATOR_REGISTRY, "GeneratorRegistry"),
            (ac_header::GENERATOR_QUEUE, "GeneratorQueue"),
        ] {
            let mut w = Writer::new();
            empty_base(&mut w);
            w.u32(bit);
            w.u32(1);
            let buf = w.into_inner();
            match AcQualities::read(&mut Reader::new(&buf)) {
                Err(ObjectError::Unspecified { what: got }) => assert_eq!(got, what),
                other => panic!("{what}: expected a refusal, got {other:?}"),
            }
        }
    }

    /// `0x100`/`0x200` are packed *before* `0x008` — the second place in this file
    /// where wire order and bit order disagree.
    #[test]
    fn ac_qualities_packs_spellbook_and_enchantments_before_the_event_filter() {
        let mut w = Writer::new();
        empty_base(&mut w);
        w.u32(ac_header::SPELL_BOOK | ac_header::ENCHANTMENTS | ac_header::EVENT_FILTER);
        w.u32(1); // dbo_did
        w.u32((1 << 16) | 1); // spell book: one page
        w.u32(157);
        w.f32(2.0);
        w.u32(0); // enchantment registry: nothing present
        w.u32(2); // event filter: two ids
        w.u32(11);
        w.u32(12);
        let buf = w.into_inner();

        let mut r = Reader::new(&buf);
        let q = AcQualities::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(q.dbo_did, 1);
        assert_eq!(q.spell_book.unwrap().len(), 1);
        assert_eq!(q.enchantments.unwrap().all().count(), 0);
        assert_eq!(q.event_filter.unwrap(), vec![11, 12]);
        assert!(q.attributes.is_none() && q.skills.is_none());
    }

    /// The `dbo_did` slot holds values no boolean could (§3.5).
    #[test]
    fn dbo_did_is_not_validated_as_a_boolean() {
        for did in [0u32, 1, 43480, 43481, 0xFFFF_FFFF] {
            let mut w = Writer::new();
            empty_base(&mut w);
            w.u32(0);
            w.u32(did);
            let buf = w.into_inner();
            let mut r = Reader::new(&buf);
            assert_eq!(AcQualities::read(&mut r).unwrap().dbo_did, did);
            r.finish().unwrap();
        }
    }

    #[test]
    fn generic_qualities_packs_in_bit_order() {
        let mut w = Writer::new();
        w.u32(0x1 | 0x8); // Int and String only
        w.u32((2 << 16) | 1);
        w.u32(1);
        w.i32(-5);
        w.u32((2 << 16) | 1);
        w.u32(2);
        w.pstring(&PString::new("hh:mm"));
        let buf = w.into_inner();
        let mut r = Reader::new(&buf);
        let g = GenericQualities::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(g.ints[&1], -5);
        assert_eq!(g.strings[&2].text(), "hh:mm");
        assert!(g.bools.is_empty() && g.floats.is_empty());
    }
}

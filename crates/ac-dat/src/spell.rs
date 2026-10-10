//! SPELL_TABLE (`0x0E00000E`) and SPELLCOMPONENT_TABLE (`0x0E00000F`): the two
//! singleton portal records behind the magic system — every spell's stats,
//! effect and (obfuscated) component list, and the component/scarab table the
//! list resolves against.
//!
//! Implemented from `specs/dat/spell.md` (§ references below). Scope is the
//! **stored bytes**: this module parses and re-encodes, and deliberately does
//! not interpret. In particular it does **not** un-swap the obfuscated strings
//! and does **not** decrypt the formula slots — that is `ac-magic`'s job
//! (§3.8), exactly as the client keeps the raw members private behind
//! `CSpellBase::InqName` / `InqSpellFormula`. A caller reading `SpellBase::name`
//! directly gets mojibake, and that is the format, not a bug.
//!
//! Format properties that shape this module's contract:
//! - **Strings are stored verbatim, pads included** (§3.2). The client's
//!   `UnPack` appends its own NUL and drops one if the packed data already
//!   ended in NUL — a transform that does **not** round-trip through `Pack`.
//!   No retail string exercises it, so this parser stores the on-disk bytes as
//!   they are and leaves the NUL rule to the text layer; that is what makes
//!   [`SpellTable::encode`] byte-exact. `ALIGN_PTR` *writes* the 0-3 pad bytes,
//!   so a non-zero pad is a parse error rather than skipped filler.
//! - **`MetaSpell` is a tagged union**, so a spell record is variable-size in
//!   the middle (§3.5/§4). A reader that assumes a fixed stride drifts after
//!   the first Enchantment spell — two thirds of the table. `SpellType` 0 or
//!   > 15 has no `Spell::BuildSpell` case and fails the record.
//! - **The field order is not the struct order** (§4): `_formula_version` is
//!   serialized *before* the MetaSpell while the formula it versions comes
//!   *after* it, and `_mana_mod` is serialized **last**, thirteen fields after
//!   `_base_mana`.
//! - **The record holds two different hash-table wire forms.** The spell and
//!   component tables are `PackableHashTable`, header split at **16** bits; the
//!   spell-set tail is a `PHashTable`, header split at **24** bits (§3.7/§4).
//! - **A duplicate key aborts the load** — both tables are built with
//!   `m_fThrowawayDuplicateKeysOnUnPack == 0` (§3.2/§4), so it is an error here
//!   and not a silent drop.
//! - Both records must be consumed **exactly**; short or surplus bytes are
//!   errors (§3.3/§3.6/§6).

use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// §3.3: the SPELL_TABLE singleton's DataId (and its own leading word).
pub const SPELL_TABLE_DID: DataId = DataId(0x0E00_000E);
/// §3.6: the SPELLCOMPONENT_TABLE singleton's DataId.
pub const SPELL_COMPONENT_TABLE_DID: DataId = DataId(0x0E00_000F);

/// §3.4: the fixed part of a `CSpellBase` — 44 bytes before the MetaSpell plus
/// 36 after the formula. `CSpellBase::packed_size` computes
/// `name + desc + formula + metaspell + 0x50`, which is the arithmetic check on
/// the field table.
pub const SPELL_FIXED_SIZE: usize = 0x50;
/// §3.6: the fixed part of a `SpellComponentBase`, the constant its `UnPack`
/// uses for its own minimum-size check.
pub const COMPONENT_FIXED_SIZE: usize = 0x18;

/// §3.4: a formula is always eight slots wide, occupied or not.
pub const FORMULA_SLOTS: usize = 8;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SpellError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- the record is consumed exactly (§3.3/§3.6/§6)")]
    Surplus { consumed: usize, have: usize },
    #[error("record's leading DataId is {found}, expected {expected} (§3.1)")]
    WrongDataId { found: DataId, expected: DataId },
    #[error("hash-table header {header:#010X} at offset {off}: table_size {table_size} / count {count}, both must be <= 0x10000 (§3.2)")]
    BadTableHeader {
        off: usize,
        header: u32,
        table_size: u32,
        count: u32,
    },
    #[error("hash-table header at offset {off}: table_size 0 with count {count}, only count 0 is legal (§3.2)")]
    EmptyTableWithEntries { off: usize, count: u32 },
    #[error("duplicate key {key:#X} at offset {off} -- the client aborts the unpack, it does not drop it (§3.2/§4)")]
    DuplicateKey { off: usize, key: u32 },
    #[error("SpellType {spell_type} at offset {off}: Spell::BuildSpell has no case for 0 or >15 and the record fails to load (§3.5)")]
    BadSpellType { off: usize, spell_type: u32 },
    #[error("string at offset {off}: pad byte {pad:#04X} is not zero -- ALIGN_PTR writes zeros (§3.2/§4)")]
    NonZeroPad { off: usize, pad: u8 },
}

type Result<T> = std::result::Result<T, SpellError>;

impl From<Short> for SpellError {
    fn from(s: Short) -> Self {
        SpellError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.5: `MetaSpell`'s subclass tail, selected by the `SpellType` tag. Twelve
/// of the fifteen loadable types carry no tail at all.
///
/// The field *meanings* are `specs/dat/spell.md`'s DERIVED reading of the
/// decompilation and their semantics are 8.3/8.4's; what is CONFIRMED here is
/// the size and position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MetaSpellTail {
    /// Twelve types: Projectile, Boost, Transfer, PortalLink, PortalRecall,
    /// PortalSending, Dispel, LifeProjectile, FellowBoost, FellowPortalSending,
    /// FellowDispel, EnchantmentProjectile.
    None,
    /// `SpellType` 1 `Enchantment` and 12 `FellowEnchantment` — 16 bytes.
    Enchantment {
        duration: f64,
        degrade_modifier: f32,
        degrade_limit: f32,
    },
    /// `SpellType` 7 `PortalSummon` — 8 bytes.
    PortalSummon { portal_lifetime: f64 },
}

/// §3.5: the tagged union that makes a spell record variable-size in the middle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetaSpell {
    /// 1..15. The client's `SpellType` enum; `types/enums.md` §7.2 names them.
    pub spell_type: u32,
    /// The base `Spell` payload. Equal to the spell's own table key on every
    /// record of both retail builds — a redundancy the client never checks
    /// (§3.5), and therefore an integrity assertion a reader can afford.
    pub spell_id: u32,
    pub tail: MetaSpellTail,
}

impl MetaSpell {
    fn parse(c: &mut Cur) -> Result<MetaSpell> {
        let off = c.off;
        let spell_type = c.u32()?;
        let spell_id = c.u32()?;
        let tail = match spell_type {
            1 | 12 => MetaSpellTail::Enchantment {
                duration: c.f64()?,
                degrade_modifier: c.f32()?,
                degrade_limit: c.f32()?,
            },
            7 => MetaSpellTail::PortalSummon {
                portal_lifetime: c.f64()?,
            },
            2..=6 | 8..=11 | 13..=15 => MetaSpellTail::None,
            _ => return Err(SpellError::BadSpellType { off, spell_type }),
        };
        Ok(MetaSpell {
            spell_type,
            spell_id,
            tail,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.spell_type.to_le_bytes());
        out.extend_from_slice(&self.spell_id.to_le_bytes());
        match self.tail {
            MetaSpellTail::None => {}
            MetaSpellTail::Enchantment {
                duration,
                degrade_modifier,
                degrade_limit,
            } => {
                out.extend_from_slice(&duration.to_bits().to_le_bytes());
                out.extend_from_slice(&degrade_modifier.to_bits().to_le_bytes());
                out.extend_from_slice(&degrade_limit.to_bits().to_le_bytes());
            }
            MetaSpellTail::PortalSummon { portal_lifetime } => {
                out.extend_from_slice(&portal_lifetime.to_bits().to_le_bytes());
            }
        }
    }
}

/// §3.4: one spell, in **disk order**.
///
/// `name` and `desc` are the bytes as stored: **nibble-swapped**, never the
/// display text (§3.8). `comps` are the **obfuscated** slots, `id + key`.
/// `ac-magic` owns both transforms.
#[derive(Debug, Clone, PartialEq)]
pub struct SpellBase {
    /// Stored (nibble-swapped) display name — see the module note.
    pub name: Vec<u8>,
    /// Stored (nibble-swapped) description.
    pub desc: Vec<u8>,
    /// 1 War, 2 Life, 3 Item, 4 Creature, 5 Void (`types/enums.md` §7.1).
    pub school: u32,
    pub icon_id: DataId,
    /// The enchantment stacking family (8.4). 1..733 in retail, never 0.
    pub category: u32,
    /// `SpellIndex` flags (`types/enums.md` §7.2).
    pub bitfield: u32,
    pub base_mana: i32,
    /// range = `base_range_constant + base_range_mod * level`.
    pub base_range_constant: f32,
    pub base_range_mod: f32,
    /// The spell's difficulty.
    pub power: i32,
    pub spell_economy_mod: f32,
    /// 1, 2 or 3 — selects the per-caster re-roll (§3.9, not implemented here).
    /// Serialized **before** the MetaSpell, ahead of the formula it versions.
    pub formula_version: u32,
    /// Per-component burn probability.
    pub component_loss: f32,
    pub meta_spell: MetaSpell,
    /// The eight **obfuscated** formula slots (§3.8). A stored 0 is an empty
    /// slot and is never decremented.
    pub comps: [u32; FORMULA_SLOTS],
    /// PScript id, 0 = none.
    pub caster_effect: u32,
    pub target_effect: u32,
    /// 0 on every record of both retail builds.
    pub fizzle_effect: u32,
    /// 0.0 on every record of both retail builds.
    pub recovery_interval: f64,
    pub recovery_amount: f32,
    /// Spellbook sort key.
    pub display_order: i32,
    /// `ITEM_TYPE` mask used when the formula is not `Complete`.
    pub non_component_target_type: u32,
    /// Mana added per spell level. Serialized **last** (§4).
    pub mana_mod: i32,
}

impl SpellBase {
    fn parse(c: &mut Cur) -> Result<SpellBase> {
        let name = pstring(c)?;
        let desc = pstring(c)?;
        let school = c.u32()?;
        let icon_id = DataId(c.u32()?);
        let category = c.u32()?;
        let bitfield = c.u32()?;
        let base_mana = c.u32()? as i32;
        let base_range_constant = c.f32()?;
        let base_range_mod = c.f32()?;
        let power = c.u32()? as i32;
        let spell_economy_mod = c.f32()?;
        let formula_version = c.u32()?;
        let component_loss = c.f32()?;
        let meta_spell = MetaSpell::parse(c)?;
        let mut comps = [0u32; FORMULA_SLOTS];
        for slot in comps.iter_mut() {
            *slot = c.u32()?;
        }
        let caster_effect = c.u32()?;
        let target_effect = c.u32()?;
        let fizzle_effect = c.u32()?;
        let recovery_interval = c.f64()?;
        let recovery_amount = c.f32()?;
        let display_order = c.u32()? as i32;
        let non_component_target_type = c.u32()?;
        let mana_mod = c.u32()? as i32;
        Ok(SpellBase {
            name,
            desc,
            school,
            icon_id,
            category,
            bitfield,
            base_mana,
            base_range_constant,
            base_range_mod,
            power,
            spell_economy_mod,
            formula_version,
            component_loss,
            meta_spell,
            comps,
            caster_effect,
            target_effect,
            fizzle_effect,
            recovery_interval,
            recovery_amount,
            display_order,
            non_component_target_type,
            mana_mod,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        encode_pstring(&self.name, out);
        encode_pstring(&self.desc, out);
        out.extend_from_slice(&self.school.to_le_bytes());
        out.extend_from_slice(&self.icon_id.raw().to_le_bytes());
        out.extend_from_slice(&self.category.to_le_bytes());
        out.extend_from_slice(&self.bitfield.to_le_bytes());
        out.extend_from_slice(&self.base_mana.to_le_bytes());
        out.extend_from_slice(&self.base_range_constant.to_bits().to_le_bytes());
        out.extend_from_slice(&self.base_range_mod.to_bits().to_le_bytes());
        out.extend_from_slice(&self.power.to_le_bytes());
        out.extend_from_slice(&self.spell_economy_mod.to_bits().to_le_bytes());
        out.extend_from_slice(&self.formula_version.to_le_bytes());
        out.extend_from_slice(&self.component_loss.to_bits().to_le_bytes());
        self.meta_spell.encode(out);
        for slot in self.comps {
            out.extend_from_slice(&slot.to_le_bytes());
        }
        out.extend_from_slice(&self.caster_effect.to_le_bytes());
        out.extend_from_slice(&self.target_effect.to_le_bytes());
        out.extend_from_slice(&self.fizzle_effect.to_le_bytes());
        out.extend_from_slice(&self.recovery_interval.to_bits().to_le_bytes());
        out.extend_from_slice(&self.recovery_amount.to_bits().to_le_bytes());
        out.extend_from_slice(&self.display_order.to_le_bytes());
        out.extend_from_slice(&self.non_component_target_type.to_le_bytes());
        out.extend_from_slice(&self.mana_mod.to_le_bytes());
    }

    /// §3.4: `CSpellBase::packed_size` — `name + desc + formula + metaspell +
    /// 0x50`. Exposed because it is the arithmetic check on the field table,
    /// not because the parser needs it.
    pub fn packed_size(&self) -> usize {
        let meta = 8 + match self.meta_spell.tail {
            MetaSpellTail::None => 0,
            MetaSpellTail::Enchantment { .. } => 16,
            MetaSpellTail::PortalSummon { .. } => 8,
        };
        pstring_size(&self.name)
            + pstring_size(&self.desc)
            + 4 * FORMULA_SLOTS
            + meta
            + SPELL_FIXED_SIZE
    }
}

/// §3.6: one spell component ("Lead Scarab", "Poplar Talisman"), in disk order.
/// `name` and `text` are stored **nibble-swapped** like a spell's.
#[derive(Debug, Clone, PartialEq)]
pub struct SpellComponentBase {
    /// Stored (nibble-swapped) name.
    pub name: Vec<u8>,
    /// `SpellComponentCategory` 0..6 (`types/enums.md` §7.3).
    pub category: u32,
    pub icon_id: DataId,
    /// `SpellComponentType` 0..7.
    pub comp_type: u32,
    /// Motion-command id; `0x80000000` = none.
    pub gesture: u32,
    /// Gesture duration, seconds.
    pub time: f32,
    /// Stored (nibble-swapped) spell word ("Malar").
    pub text: Vec<u8>,
    /// Component-destruction modifier.
    pub cdm: f32,
}

/// §3.6: the sentinel `_gesture` for "this component has no gesture".
pub const GESTURE_NONE: u32 = 0x8000_0000;

impl SpellComponentBase {
    fn parse(c: &mut Cur) -> Result<SpellComponentBase> {
        let name = pstring(c)?;
        let category = c.u32()?;
        let icon_id = DataId(c.u32()?);
        let comp_type = c.u32()?;
        let gesture = c.u32()?;
        let time = c.f32()?;
        let text = pstring(c)?;
        let cdm = c.f32()?;
        Ok(SpellComponentBase {
            name,
            category,
            icon_id,
            comp_type,
            gesture,
            time,
            text,
            cdm,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        encode_pstring(&self.name, out);
        out.extend_from_slice(&self.category.to_le_bytes());
        out.extend_from_slice(&self.icon_id.raw().to_le_bytes());
        out.extend_from_slice(&self.comp_type.to_le_bytes());
        out.extend_from_slice(&self.gesture.to_le_bytes());
        out.extend_from_slice(&self.time.to_bits().to_le_bytes());
        encode_pstring(&self.text, out);
        out.extend_from_slice(&self.cdm.to_bits().to_le_bytes());
    }
}

/// §3.7: one tier of an equipment set — "wearing `piece_count` pieces grants
/// these spells".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpellSetTier {
    pub piece_count: u32,
    pub spells: Vec<u32>,
}

/// §3.7: the tiers for one equipment set, in stored order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpellSet {
    pub tiers: Vec<SpellSetTier>,
}

/// §3.3 + §3.7: the whole SPELL_TABLE record — the spell hash and the
/// equipment-set hash that follows it.
#[derive(Debug, Clone, PartialEq)]
pub struct SpellTable {
    /// §3.2: the bucket count the client rebuilds the table at. 0x2000 in both
    /// retail builds.
    pub table_size: u32,
    /// Spells in **stored** order, which the `Pack` bucket walk makes
    /// non-decreasing in `key % table_size` (§3.2).
    pub spells: Vec<(u32, SpellBase)>,
    /// §3.7: a *hint* into the engine's global bucket-size table, not a count.
    /// 1 in both retail builds; a reader may ignore it.
    pub set_bucket_size_index: u32,
    /// Equipment sets in stored order, keyed by equipment-set id.
    pub sets: Vec<(u32, SpellSet)>,
}

impl SpellTable {
    /// Parses the container's stored bytes for `0x0E00000E`. The record must be
    /// consumed exactly.
    pub fn parse(b: &[u8]) -> Result<SpellTable> {
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32()?);
        if did != SPELL_TABLE_DID {
            return Err(SpellError::WrongDataId {
                found: did,
                expected: SPELL_TABLE_DID,
            });
        }
        let (table_size, count) = packable_hash_header(&mut c)?;
        let mut spells = Vec::with_capacity(count as usize);
        let mut seen = std::collections::HashSet::with_capacity(count as usize);
        for _ in 0..count {
            let off = c.off;
            let key = c.u32()?;
            if !seen.insert(key) {
                return Err(SpellError::DuplicateKey { off, key });
            }
            spells.push((key, SpellBase::parse(&mut c)?));
        }

        // §3.7: a *different* hash-table wire form -- header split at 24 bits.
        let off = c.off;
        let header = c.u32()?;
        let set_bucket_size_index = header >> 24;
        let set_count = header & 0x00FF_FFFF;
        let mut sets = Vec::with_capacity(set_count as usize);
        let mut seen_sets = std::collections::HashSet::with_capacity(set_count as usize);
        for _ in 0..set_count {
            let entry_off = c.off;
            let key = c.u32()?;
            if !seen_sets.insert(key) {
                return Err(SpellError::DuplicateKey {
                    off: entry_off,
                    key,
                });
            }
            let n_tiers = c.u32()? as usize;
            let mut tiers = Vec::with_capacity(n_tiers.min(b.len() - c.off));
            for _ in 0..n_tiers {
                let piece_count = c.u32()?;
                let n_spells = c.u32()? as usize;
                let mut ids = Vec::with_capacity(n_spells.min(b.len() - c.off));
                for _ in 0..n_spells {
                    ids.push(c.u32()?);
                }
                tiers.push(SpellSetTier {
                    piece_count,
                    spells: ids,
                });
            }
            sets.push((key, SpellSet { tiers }));
        }
        let _ = off;

        if c.left() != 0 {
            return Err(SpellError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(SpellTable {
            table_size,
            spells,
            set_bucket_size_index,
            sets,
        })
    }

    /// Re-encodes the record through the §3.2/§3.7 writer law. Byte-exact
    /// against the retail bytes it was parsed from.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&SPELL_TABLE_DID.raw().to_le_bytes());
        out.extend_from_slice(
            &(((self.table_size & 0xFFFF) << 16) | (self.spells.len() as u32 & 0xFFFF))
                .to_le_bytes(),
        );
        for (key, spell) in &self.spells {
            out.extend_from_slice(&key.to_le_bytes());
            spell.encode(&mut out);
        }
        out.extend_from_slice(
            &((self.set_bucket_size_index << 24) | (self.sets.len() as u32 & 0x00FF_FFFF))
                .to_le_bytes(),
        );
        for (key, set) in &self.sets {
            out.extend_from_slice(&key.to_le_bytes());
            out.extend_from_slice(&(set.tiers.len() as u32).to_le_bytes());
            for tier in &set.tiers {
                out.extend_from_slice(&tier.piece_count.to_le_bytes());
                out.extend_from_slice(&(tier.spells.len() as u32).to_le_bytes());
                for id in &tier.spells {
                    out.extend_from_slice(&id.to_le_bytes());
                }
            }
        }
        out
    }
}

/// §3.6: the whole SPELLCOMPONENT_TABLE record — one `PackableHashTable` and
/// nothing after it.
#[derive(Debug, Clone, PartialEq)]
pub struct SpellComponentTable {
    /// 0x100 in both retail builds.
    pub table_size: u32,
    /// Components in stored order, keyed by SCID.
    pub components: Vec<(u32, SpellComponentBase)>,
}

impl SpellComponentTable {
    /// Parses the container's stored bytes for `0x0E00000F`. Consumed exactly.
    pub fn parse(b: &[u8]) -> Result<SpellComponentTable> {
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32()?);
        if did != SPELL_COMPONENT_TABLE_DID {
            return Err(SpellError::WrongDataId {
                found: did,
                expected: SPELL_COMPONENT_TABLE_DID,
            });
        }
        let (table_size, count) = packable_hash_header(&mut c)?;
        let mut components = Vec::with_capacity(count as usize);
        let mut seen = std::collections::HashSet::with_capacity(count as usize);
        for _ in 0..count {
            let off = c.off;
            let key = c.u32()?;
            if !seen.insert(key) {
                return Err(SpellError::DuplicateKey { off, key });
            }
            components.push((key, SpellComponentBase::parse(&mut c)?));
        }
        if c.left() != 0 {
            return Err(SpellError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(SpellComponentTable {
            table_size,
            components,
        })
    }

    /// Re-encodes the record. Byte-exact against retail.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&SPELL_COMPONENT_TABLE_DID.raw().to_le_bytes());
        out.extend_from_slice(
            &(((self.table_size & 0xFFFF) << 16) | (self.components.len() as u32 & 0xFFFF))
                .to_le_bytes(),
        );
        for (key, comp) in &self.components {
            out.extend_from_slice(&key.to_le_bytes());
            comp.encode(&mut out);
        }
        out
    }
}

/// §3.2: `table_size << 16 | count`, both halves bounded, `table_size == 0`
/// legal only when empty.
fn packable_hash_header(c: &mut Cur) -> Result<(u32, u32)> {
    let off = c.off;
    let header = c.u32()?;
    let table_size = header >> 16;
    let count = header & 0xFFFF;
    if table_size > 0x1_0000 || count > 0x1_0000 {
        return Err(SpellError::BadTableHeader {
            off,
            header,
            table_size,
            count,
        });
    }
    if table_size == 0 && count != 0 {
        return Err(SpellError::EmptyTableWithEntries { off, count });
    }
    Ok((table_size, count))
}

/// §3.2: u16 length (`0xFFFF` escapes to a u32 length), then that many bytes,
/// then a zero pad to the next 4-byte boundary.
///
/// Unlike `region::pstring` this returns the bytes **verbatim** — no NUL strip,
/// no UTF-8 decode. Spell strings are nibble-swapped and are therefore not
/// valid UTF-8 on disk (§3.8); keeping them raw is also what makes the writer
/// byte-exact, since the client's NUL-drop does not round-trip (§3.2/§4).
fn pstring(c: &mut Cur) -> Result<Vec<u8>> {
    let start = c.off;
    let short = c.u16()?;
    let len = if short == 0xFFFF {
        c.u32()? as usize
    } else {
        short as usize
    };
    let bytes = c.take(len)?.to_vec();
    let pad = (4 - c.off % 4) % 4;
    for &b in c.take(pad)? {
        if b != 0 {
            return Err(SpellError::NonZeroPad { off: start, pad: b });
        }
    }
    Ok(bytes)
}

fn encode_pstring(bytes: &[u8], out: &mut Vec<u8>) {
    if bytes.len() >= 0xFFFF {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    } else {
        out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    }
    out.extend_from_slice(bytes);
    let pad = (4 - out.len() % 4) % 4;
    out.resize(out.len() + pad, 0);
}

/// Stored size of a pstring, pads included — only meaningful at a 4-aligned
/// start, which is where every one of them sits.
fn pstring_size(bytes: &[u8]) -> usize {
    let head = if bytes.len() >= 0xFFFF { 6 } else { 2 };
    let n = head + bytes.len();
    n + (4 - n % 4) % 4
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_header(table_size: u32, count: u32) -> [u8; 4] {
        ((table_size << 16) | count).to_le_bytes()
    }

    /// §3.2: the pad is written, and it is written as zero.
    #[test]
    fn pstring_reads_bytes_verbatim_and_demands_a_zero_pad() {
        let mut b = vec![5u8, 0];
        b.extend_from_slice(&[0x35, 0x47, 0x27, 0x56, 0x76]); // swapped "Straw"
        b.push(0); // 2 + 5 = 7 -> one pad byte
        let mut c = Cur { b: &b, off: 0 };
        assert_eq!(pstring(&mut c).unwrap(), vec![0x35, 0x47, 0x27, 0x56, 0x76]);
        assert_eq!(c.off, 8);

        b[7] = 1;
        let mut c = Cur { b: &b, off: 0 };
        assert!(matches!(
            pstring(&mut c),
            Err(SpellError::NonZeroPad { pad: 1, .. })
        ));
    }

    /// A stored string ending in NUL is kept as-is: the client's UnPack would
    /// drop it and Pack would not put it back, so a reader that "helpfully"
    /// strips loses the bytes it needs to re-encode (§3.2/§4).
    #[test]
    fn pstring_keeps_a_trailing_nul() {
        let b = [2u8, 0, b'A', 0, 0, 0];
        let mut c = Cur { b: &b, off: 0 };
        assert_eq!(pstring(&mut c).unwrap(), vec![b'A', 0]);
    }

    #[test]
    fn pstring_round_trips_through_the_writer() {
        for len in 0..12usize {
            let bytes: Vec<u8> = (0..len).map(|i| (i as u8) | 0x11).collect();
            let mut enc = Vec::new();
            encode_pstring(&bytes, &mut enc);
            assert_eq!(enc.len() % 4, 0, "len {len} not padded");
            assert_eq!(enc.len(), pstring_size(&bytes));
            let mut c = Cur { b: &enc, off: 0 };
            assert_eq!(pstring(&mut c).unwrap(), bytes);
            assert_eq!(c.left(), 0);
        }
    }

    /// §3.2: the load aborts on a duplicate key, it does not drop the entry.
    #[test]
    fn duplicate_component_key_aborts() {
        let mut b = SPELL_COMPONENT_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend_from_slice(&hash_header(0x100, 2));
        for _ in 0..2 {
            b.extend_from_slice(&7u32.to_le_bytes());
            b.extend_from_slice(&[0, 0, 0, 0]); // empty name + pad
            b.extend_from_slice(&[0u8; 20]); // category..time
            b.extend_from_slice(&[0, 0, 0, 0]); // empty text + pad
            b.extend_from_slice(&[0u8; 4]); // cdm
        }
        assert!(matches!(
            SpellComponentTable::parse(&b),
            Err(SpellError::DuplicateKey { key: 7, .. })
        ));
    }

    /// §3.5: `SpellType` 0 has no `BuildSpell` case, so it fails the record —
    /// and an unknown tag is not silently treated as tail-less.
    #[test]
    fn spell_type_zero_and_sixteen_fail_the_record() {
        for bad in [0u32, 16, 0xFFFF_FFFF] {
            let mut b = bad.to_le_bytes().to_vec();
            b.extend_from_slice(&1u32.to_le_bytes());
            let mut c = Cur { b: &b, off: 0 };
            assert!(matches!(
                MetaSpell::parse(&mut c),
                Err(SpellError::BadSpellType { .. })
            ));
        }
    }

    /// §3.5: the three tail shapes, and the byte cost of each.
    #[test]
    fn meta_spell_tails_are_zero_eight_or_sixteen_bytes() {
        for (ty, want) in [(2u32, 8usize), (7, 16), (1, 24), (12, 24), (15, 8)] {
            let mut b = ty.to_le_bytes().to_vec();
            b.extend_from_slice(&0x1234u32.to_le_bytes());
            b.extend_from_slice(&[0u8; 16]);
            let mut c = Cur { b: &b, off: 0 };
            let m = MetaSpell::parse(&mut c).unwrap();
            assert_eq!(m.spell_id, 0x1234);
            assert_eq!(c.off, want, "SpellType {ty}");
            let mut enc = Vec::new();
            m.encode(&mut enc);
            assert_eq!(enc, b[..want]);
        }
    }

    /// §3.4: the fixed part is 0x50 and `packed_size` is the identity that says
    /// so. Built here as bytes so the field *count* is checked, not asserted.
    #[test]
    fn a_spell_record_is_fixed_eighty_plus_strings_formula_and_metaspell() {
        let mut b = Vec::new();
        b.extend_from_slice(&[0, 0, 0, 0]); // name: empty
        b.extend_from_slice(&[0, 0, 0, 0]); // desc: empty
        b.extend_from_slice(&[0u8; 44]); // school .. component_loss
        b.extend_from_slice(&2u32.to_le_bytes()); // SpellType 2, tail-less
        b.extend_from_slice(&9u32.to_le_bytes()); // _spell_id
        b.extend_from_slice(&[0u8; 32]); // the eight slots
        b.extend_from_slice(&[0u8; 36]); // caster_effect .. mana_mod
        let mut c = Cur { b: &b, off: 0 };
        let s = SpellBase::parse(&mut c).unwrap();
        assert_eq!(c.left(), 0);
        assert_eq!(c.off, 8 + 44 + 8 + 32 + 36);
        assert_eq!(s.packed_size(), c.off);
        assert_eq!(s.meta_spell.spell_id, 9);
        let mut enc = Vec::new();
        s.encode(&mut enc);
        assert_eq!(enc, b);
    }

    /// §4: `_mana_mod` is last and `_formula_version` is before the MetaSpell.
    /// A reader that keeps the in-memory struct order reads both wrong, and
    /// only a field-order test catches it.
    #[test]
    fn field_order_puts_mana_mod_last_and_formula_version_before_the_union() {
        let mut b = Vec::new();
        b.extend_from_slice(&[0, 0, 0, 0]);
        b.extend_from_slice(&[0, 0, 0, 0]);
        b.extend_from_slice(&[0u8; 36]); // school .. spell_economy_mod
        b.extend_from_slice(&3u32.to_le_bytes()); // _formula_version
        b.extend_from_slice(&[0u8; 4]); // _component_loss
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&[0u8; 4]);
        b.extend_from_slice(&[0u8; 32]);
        b.extend_from_slice(&[0u8; 32]); // caster_effect .. non_component_target_type
        b.extend_from_slice(&(-7i32).to_le_bytes()); // _mana_mod
        let mut c = Cur { b: &b, off: 0 };
        let s = SpellBase::parse(&mut c).unwrap();
        assert_eq!(s.formula_version, 3);
        assert_eq!(s.mana_mod, -7);
        assert_eq!(s.base_mana, 0);
    }

    /// §3.7: the spell-set header splits at 24 bits. Reading it with §3.2's
    /// 16-bit split yields a wildly wrong count, so the test pins a value the
    /// two splits disagree about.
    #[test]
    fn spell_set_header_splits_at_twenty_four_bits() {
        let mut b = SPELL_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend_from_slice(&hash_header(0x2000, 0));
        b.extend_from_slice(&((1u32 << 24) | 2).to_le_bytes());
        for key in [10u32, 11] {
            b.extend_from_slice(&key.to_le_bytes());
            b.extend_from_slice(&1u32.to_le_bytes()); // one tier
            b.extend_from_slice(&3u32.to_le_bytes()); // piece_count
            b.extend_from_slice(&2u32.to_le_bytes()); // two spells
            b.extend_from_slice(&100u32.to_le_bytes());
            b.extend_from_slice(&200u32.to_le_bytes());
        }
        let t = SpellTable::parse(&b).unwrap();
        assert_eq!(t.set_bucket_size_index, 1);
        assert_eq!(t.sets.len(), 2);
        assert_eq!(t.sets[0].1.tiers[0].piece_count, 3);
        assert_eq!(t.sets[0].1.tiers[0].spells, vec![100, 200]);
        assert_eq!(t.encode(), b);
    }

    /// The record is consumed exactly: a trailing byte is an error, not slack.
    #[test]
    fn surplus_bytes_fail() {
        let mut b = SPELL_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend_from_slice(&hash_header(0x2000, 0));
        b.extend_from_slice(&0u32.to_le_bytes());
        assert!(SpellTable::parse(&b).is_ok());
        b.push(0);
        assert!(matches!(
            SpellTable::parse(&b),
            Err(SpellError::Surplus { .. })
        ));
    }

    #[test]
    fn wrong_leading_data_id_fails() {
        let mut b = SPELL_COMPONENT_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend_from_slice(&hash_header(0x2000, 0));
        b.extend_from_slice(&0u32.to_le_bytes());
        assert!(matches!(
            SpellTable::parse(&b),
            Err(SpellError::WrongDataId { .. })
        ));
    }
}

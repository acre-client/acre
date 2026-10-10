//! The three character-sheet tables: `ATTRIBUTE_2ND_TABLE` (`0x0E000003`),
//! `SKILL_TABLE` (`0x0E000004`) and `XP_TABLE` (`0x0E000018`).
//!
//! Implemented from `specs/types/character.md` §3.3 and §3.9 (the layouts) — the
//! three portal singletons the sheet reads. Like `spell`, this module owns the
//! **stored bytes** and nothing above them: it parses to exact consumption and
//! answers table lookups. What a value *means* to the sheet — that a vital's
//! maximum is the formula plus the record's own ranks, that a skill's rank is the
//! curve's index at its spent XP — is `ac-character`'s, exactly as the spell
//! table's obfuscation is `ac-magic`'s.
//!
//! Three properties shape the module:
//!
//! - **The vital formulas are keyed by the ODD `Attribute_2nd` ids** (§3.2/§3.3).
//!   The record holds three `SkillFormula`s in slot order and the client's
//!   `Attribute2ndTable::InqAttribute2ndBase` selects them for ids 1, 3 and 5 —
//!   the maxima. [`Attribute2ndTable::formula`] answers only those three ids for
//!   that reason: a table that answered for 2/4/6 would quietly make every
//!   *current* vital look like a maximum.
//! - **`SkillFormula::Calculate` fails rather than returning zero when `_z` is 0**,
//!   and its numerator is a 32-bit multiply-add that wraps mod 2³² and is then
//!   widened to double as **UNSIGNED**, as is `_z` (§3.3/§4.5, CORRECTED 2026-09-10
//!   by A·R105). An absurd attribute produces a **huge** result, not a negative one.
//! - **`XP_TABLE` has five maximum words and six arrays** (§3.9). The sixth — the
//!   per-level skill-credit award — has no maximum of its own and is the *level*
//!   curve's length; the record's 6,632 bytes consume exactly on that reading and
//!   on no other.

use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// §3.9: the singleton holding the three vital base formulas.
pub const ATTRIBUTE_2ND_TABLE_DID: DataId = DataId(0x0E00_0003);
/// §3.9: the singleton holding every `SkillBase`.
pub const SKILL_TABLE_DID: DataId = DataId(0x0E00_0004);
/// §3.9: the singleton holding the five maxima and six XP curves.
pub const XP_TABLE_DID: DataId = DataId(0x0E00_0018);

/// §3.3: a formula is six `u32`.
pub const SKILL_FORMULA_SIZE: usize = 24;
/// §3.9: attribute, vital, trained skill, specialized skill, character level.
pub const XP_MAXIMA_WORDS: usize = 5;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SheetTableError {
    #[error("{what}: record is {found}, expected {expected}")]
    WrongDataId {
        what: &'static str,
        found: DataId,
        expected: DataId,
    },
    #[error("{what}: short record -- {need} bytes at {off} of {have}")]
    Short {
        what: &'static str,
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("{what}: {consumed} bytes consumed of {have} -- the record must be exact")]
    Surplus {
        what: &'static str,
        consumed: usize,
        have: usize,
    },
    #[error("SKILL_TABLE: PackableHashTable header {header:#010x} is out of bounds")]
    BadTableHeader { header: u32 },
    #[error("SKILL_TABLE: duplicate key {key}")]
    DuplicateKey { key: u32 },
    #[error("SKILL_TABLE: string at {off} has a non-zero pad byte {pad:#04x}")]
    NonZeroPad { off: usize, pad: u8 },
    #[error("XP_TABLE: maximum {what} is {got}, which does not fit the record")]
    ImplausibleMaximum { what: &'static str, got: u32 },
}

type Result<T> = std::result::Result<T, SheetTableError>;

/// Adapts the shared cursor's short-read into this module's error.
fn short(what: &'static str) -> impl Fn(Short) -> SheetTableError {
    move |s| SheetTableError::Short {
        what,
        off: s.off,
        need: s.need,
        have: s.have,
    }
}

/// `SkillFormula` — six `u32` in stored order (§3.3).
///
/// The two `_attr` words are **primary attribute ids** (1 Strength … 6 Self), 0
/// meaning "no second term". Both the vital table and every `SkillBase` hold one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SkillFormula {
    pub w: u32,
    pub x: u32,
    pub y: u32,
    pub z: u32,
    pub attr1: u32,
    pub attr2: u32,
}

impl SkillFormula {
    fn read(c: &mut Cur, what: &'static str) -> Result<SkillFormula> {
        let e = short(what);
        Ok(SkillFormula {
            w: c.u32().map_err(&e)?,
            x: c.u32().map_err(&e)?,
            y: c.u32().map_err(&e)?,
            z: c.u32().map_err(&e)?,
            attr1: c.u32().map_err(&e)?,
            attr2: c.u32().map_err(&e)?,
        })
    }

    /// `SkillFormula::Calculate(a1, a2) = floor((_x*a1 + _y*a2 + _w) / _z + 0.5)`
    /// (§3.3).
    ///
    /// `None` is the client's *failure* return, not a zero: `_z == 0` makes the
    /// formula undefined (§4.5). What the caller does with that failure is the
    /// caller's: the character sheet renders `???`, and the creator's
    /// `GetSkillScore` (`ui/frontend.md` §6.9.1.1 step 4) makes it a **0**.
    ///
    /// **The widening is UNSIGNED** — the numerator is a two-operand `IMUL`
    /// chain that wraps mod 2³², and both it and `_z` go to double through the
    /// `FILD` / `JGE` / `FADD 4294967296.0` idiom (§3.3, addresses there;
    /// CORRECTED 2026-09-10 by A·R105 — the previous reading said signed, which
    /// inverts the overflow). So an absurd attribute yields a **huge** value,
    /// not a negative one. The `+ 0.5` is a real `FADD` of `0x3F000000` ahead
    /// of an imported `floor`, so the rounding is genuinely half-up.
    ///
    /// [DERIVED] **Past the wrap the return type is the divergence, and it is named
    /// rather than hidden**: retail's tail is `__ftol2` into an `int`, and what
    /// that yields for a double outside `i32` is not in the spec — this
    /// saturates (Rust's `as`), which keeps the spec's stated *sense* (huge,
    /// not negative). No legal character reaches it: the largest attribute is
    /// 100 and the largest `_x` in the shipped `SKILL_TABLE` is small.
    pub fn calculate(&self, a1: u32, a2: u32) -> Option<i32> {
        if self.z == 0 {
            return None;
        }
        let num = self
            .x
            .wrapping_mul(a1)
            .wrapping_add(self.y.wrapping_mul(a2))
            .wrapping_add(self.w);
        Some((f64::from(num) / f64::from(self.z) + 0.5).floor() as i32)
    }
}

/// `ATTRIBUTE_2ND_TABLE` — the three vital base formulas (§3.3).
///
/// 76 bytes: the own DataID and three formulas, in slot order (max health, max
/// stamina, max mana), which is to say keyed by `Attribute_2nd` ids **1, 3, 5**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute2ndTable {
    /// Indexed by slot: 0 health, 1 stamina, 2 mana.
    pub formulas: [SkillFormula; 3],
}

impl Attribute2ndTable {
    pub fn parse(b: &[u8]) -> Result<Attribute2ndTable> {
        const WHAT: &str = "ATTRIBUTE_2ND_TABLE";
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32().map_err(short(WHAT))?);
        if did != ATTRIBUTE_2ND_TABLE_DID {
            return Err(SheetTableError::WrongDataId {
                what: WHAT,
                found: did,
                expected: ATTRIBUTE_2ND_TABLE_DID,
            });
        }
        let formulas = [
            SkillFormula::read(&mut c, WHAT)?,
            SkillFormula::read(&mut c, WHAT)?,
            SkillFormula::read(&mut c, WHAT)?,
        ];
        if c.left() != 0 {
            return Err(SheetTableError::Surplus {
                what: WHAT,
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Attribute2ndTable { formulas })
    }

    /// The base formula for an `Attribute_2nd` id, which exists **only for the odd
    /// (maximum) ids** 1, 3 and 5 (§3.2/§3.3). An even id has no formula: it is a
    /// current value, stored rather than computed.
    pub fn formula(&self, vital_id: u32) -> Option<&SkillFormula> {
        match vital_id {
            1 => Some(&self.formulas[0]),
            3 => Some(&self.formulas[1]),
            5 => Some(&self.formulas[2]),
            _ => None,
        }
    }

    /// The formula for a vital **slot** (0 health, 1 stamina, 2 mana).
    pub fn slot_formula(&self, slot: usize) -> Option<&SkillFormula> {
        self.formulas.get(slot)
    }
}

/// One `SkillBase` — everything the DAT says about a skill (§3.9).
///
/// The two strings are stored ANSI `PStringBase`s and are kept as bytes: this
/// crate does not decide an encoding. [`SkillBase::name_lossy`] is the convenience
/// for display, and the client's own skill *page* sorts on it (`character.md`
/// §3.8).
#[derive(Debug, Clone, PartialEq)]
pub struct SkillBase {
    pub description: Vec<u8>,
    pub name: Vec<u8>,
    /// Icon `DataID`, resolved in the same portal.
    pub icon: u32,
    pub trained_cost: u32,
    pub specialized_cost: u32,
    /// `SKILL_CATEGORY`. Nothing in the sheet reads it — the skill page is keyed by
    /// the advancement class, not this (`character.md` §5).
    pub category: u32,
    /// Non-zero when the skill can be picked at character creation.
    pub chargen_use: u32,
    /// A `SKILL_ADVANCEMENT_CLASS`, **not** a character level (§4.9): the class a
    /// character must reach before the skill is usable at all.
    pub min_level: u32,
    pub formula: SkillFormula,
    pub upper_bound: f64,
    pub lower_bound: f64,
    pub learn_mod: f64,
}

impl SkillBase {
    fn read(c: &mut Cur) -> Result<SkillBase> {
        const WHAT: &str = "SkillBase";
        let e = short(WHAT);
        let description = pstring(c)?;
        let name = pstring(c)?;
        Ok(SkillBase {
            description,
            name,
            icon: c.u32().map_err(&e)?,
            trained_cost: c.u32().map_err(&e)?,
            specialized_cost: c.u32().map_err(&e)?,
            category: c.u32().map_err(&e)?,
            chargen_use: c.u32().map_err(&e)?,
            min_level: c.u32().map_err(&e)?,
            formula: SkillFormula::read(c, WHAT)?,
            upper_bound: c.f64().map_err(&e)?,
            lower_bound: c.f64().map_err(&e)?,
            learn_mod: c.f64().map_err(&e)?,
        })
    }

    /// The stored name, for display and for the skill page's alphabetical sort — an
    /// 8-bit `PString`, widened as CP-1252 (`dat/stringtable.md` §3.6, item TX2).
    pub fn name_lossy(&self) -> String {
        ac_types::cp1252::decode(trim_nul(&self.name)).into_owned()
    }

    /// The description, widened as CP-1252 (`dat/stringtable.md` §3.6).
    pub fn description_lossy(&self) -> String {
        ac_types::cp1252::decode(trim_nul(&self.description)).into_owned()
    }
}

fn trim_nul(b: &[u8]) -> &[u8] {
    match b.iter().position(|&x| x == 0) {
        Some(i) => &b[..i],
        None => b,
    }
}

/// `SKILL_TABLE` — every skill in the game (§3.9).
///
/// The sheet's skill **page** iterates this, not the character's own skill table,
/// which is why a character gets a row for a skill it has never trained (§3.8).
#[derive(Debug, Clone, PartialEq)]
pub struct SkillTable {
    /// The bucket count the client rebuilds the hash at.
    pub table_size: u32,
    /// Skills in **stored** order, keyed by skill id.
    pub skills: Vec<(u32, SkillBase)>,
}

impl SkillTable {
    pub fn parse(b: &[u8]) -> Result<SkillTable> {
        const WHAT: &str = "SKILL_TABLE";
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32().map_err(short(WHAT))?);
        if did != SKILL_TABLE_DID {
            return Err(SheetTableError::WrongDataId {
                what: WHAT,
                found: did,
                expected: SKILL_TABLE_DID,
            });
        }
        let header = c.u32().map_err(short(WHAT))?;
        let table_size = header >> 16;
        let count = header & 0xFFFF;
        if table_size > 0x1_0000 || (table_size == 0 && count != 0) {
            return Err(SheetTableError::BadTableHeader { header });
        }
        let mut skills = Vec::with_capacity(count as usize);
        let mut seen = std::collections::HashSet::with_capacity(count as usize);
        for _ in 0..count {
            let key = c.u32().map_err(short(WHAT))?;
            if !seen.insert(key) {
                return Err(SheetTableError::DuplicateKey { key });
            }
            skills.push((key, SkillBase::read(&mut c)?));
        }
        if c.left() != 0 {
            return Err(SheetTableError::Surplus {
                what: WHAT,
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(SkillTable { table_size, skills })
    }

    /// The `SkillBase` for a skill id, if the DAT names it. **The wire carries ids
    /// the DAT does not name** — a client must handle the absence rather than
    /// assume the table is total.
    pub fn get(&self, id: u32) -> Option<&SkillBase> {
        self.skills.iter().find(|(k, _)| *k == id).map(|(_, v)| v)
    }
}

/// `XP_TABLE` — the five maxima and the six ascending curves (§3.9).
///
/// Every curve is "XP required to reach index *n*", ascending from 0, so a rank is
/// **the largest index whose entry is `<=` the XP spent** — see
/// [`ExperienceTable::attribute_rank`] and friends. That is the whole of §3.5's
/// derived-field law, which is why the lookups live on the table rather than in
/// each caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExperienceTable {
    pub max_attribute: u32,
    pub max_attribute_2nd: u32,
    pub max_trained: u32,
    pub max_specialized: u32,
    pub max_level: u32,
    /// `max_attribute + 1` entries.
    pub attribute: Vec<u32>,
    /// `max_attribute_2nd + 1` entries.
    pub attribute_2nd: Vec<u32>,
    /// `max_trained + 1` entries.
    pub trained: Vec<u32>,
    /// `max_specialized + 1` entries.
    pub specialized: Vec<u32>,
    /// `max_level + 1` entries, and the only `u64` curve.
    pub level: Vec<u64>,
    /// The per-level skill-credit award: `max_level + 1` entries, and the one
    /// curve with no maximum word of its own (§3.9).
    pub credit: Vec<u32>,
}

impl ExperienceTable {
    pub fn parse(b: &[u8]) -> Result<ExperienceTable> {
        const WHAT: &str = "XP_TABLE";
        let e = short(WHAT);
        let mut c = Cur { b, off: 0 };
        let did = DataId(c.u32().map_err(&e)?);
        if did != XP_TABLE_DID {
            return Err(SheetTableError::WrongDataId {
                what: WHAT,
                found: did,
                expected: XP_TABLE_DID,
            });
        }
        let mut maxima = [0u32; XP_MAXIMA_WORDS];
        for (m, what) in maxima.iter_mut().zip([
            "attribute",
            "attribute2nd",
            "trained",
            "specialized",
            "level",
        ]) {
            *m = c.u32().map_err(&e)?;
            // A count is one word per entry at best, so a maximum past the record
            // itself is a layout mistake, not a table.
            if *m as usize + 1 > b.len() / 4 {
                return Err(SheetTableError::ImplausibleMaximum { what, got: *m });
            }
        }
        let [max_attribute, max_attribute_2nd, max_trained, max_specialized, max_level] = maxima;

        fn u32s(c: &mut Cur, n: u32) -> Result<Vec<u32>> {
            let e = short("XP_TABLE");
            let mut v = Vec::with_capacity(n as usize + 1);
            for _ in 0..=n {
                v.push(c.u32().map_err(&e)?);
            }
            Ok(v)
        }
        let attribute = u32s(&mut c, max_attribute)?;
        let attribute_2nd = u32s(&mut c, max_attribute_2nd)?;
        let trained = u32s(&mut c, max_trained)?;
        let specialized = u32s(&mut c, max_specialized)?;
        let mut level = Vec::with_capacity(max_level as usize + 1);
        for _ in 0..=max_level {
            level.push(c.u64().map_err(&e)?);
        }
        let credit = u32s(&mut c, max_level)?;

        if c.left() != 0 {
            return Err(SheetTableError::Surplus {
                what: WHAT,
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(ExperienceTable {
            max_attribute,
            max_attribute_2nd,
            max_trained,
            max_specialized,
            max_level,
            attribute,
            attribute_2nd,
            trained,
            specialized,
            level,
            credit,
        })
    }

    /// `Attribute::_level_from_cp` for a given `_cp_spent` (§3.5).
    pub fn attribute_rank(&self, xp_spent: u32) -> u32 {
        index_for(&self.attribute, u64::from(xp_spent))
    }

    /// `SecondaryAttribute::_level_from_cp` for a given `_cp_spent` (§3.5).
    pub fn vital_rank(&self, xp_spent: u32) -> u32 {
        index_for(&self.attribute_2nd, u64::from(xp_spent))
    }

    /// `Skill::_level_from_pp` for a **trained** skill's `_pp` (§3.5).
    pub fn trained_rank(&self, xp_spent: u32) -> u32 {
        index_for(&self.trained, u64::from(xp_spent))
    }

    /// `Skill::_level_from_pp` for a **specialized** skill's `_pp` (§3.5).
    pub fn specialized_rank(&self, xp_spent: u32) -> u32 {
        index_for(&self.specialized, u64::from(xp_spent))
    }

    /// `ExperienceTable::GetLevelForExperience` (§3.6). A negative total is below
    /// the curve's first entry and is level 0, the same as zero XP.
    pub fn level_for_experience(&self, total: i64) -> u32 {
        index_for_u64(&self.level, u64::try_from(total).unwrap_or(0))
    }

    /// The XP the curve requires to *be* level `n`; `None` past `max_level`.
    pub fn experience_for_level(&self, level: u32) -> Option<u64> {
        self.level.get(level as usize).copied()
    }

    /// The skill credits awarded on reaching level `n` (§5: parsed and gated, and
    /// read by the advancement footers rather than by the sheet).
    pub fn credits_for_level(&self, level: u32) -> Option<u32> {
        self.credit.get(level as usize).copied()
    }
}

/// The largest index whose entry is `<= xp`. The curves ascend and start at 0, so
/// index 0 always qualifies.
fn index_for(curve: &[u32], xp: u64) -> u32 {
    let mut rank = 0u32;
    for (i, need) in curve.iter().enumerate() {
        if u64::from(*need) <= xp {
            rank = i as u32;
        } else {
            break;
        }
    }
    rank
}

fn index_for_u64(curve: &[u64], xp: u64) -> u32 {
    let mut rank = 0u32;
    for (i, need) in curve.iter().enumerate() {
        if *need <= xp {
            rank = i as u32;
        } else {
            break;
        }
    }
    rank
}

/// §3.9's `PStringBase`: a `u16` length (`0xFFFF` escaping to a `u32`), the bytes,
/// then a zero pad to the next 4-byte boundary. The bytes are returned verbatim —
/// `ALIGN_PTR` *writes* the pad, so a non-zero one is a parse error rather than
/// filler to skip.
fn pstring(c: &mut Cur) -> Result<Vec<u8>> {
    let e = short("SkillBase");
    let start = c.off;
    let short_len = c.u16().map_err(&e)?;
    let len = if short_len == 0xFFFF {
        c.u32().map_err(&e)? as usize
    } else {
        short_len as usize
    };
    let bytes = c.take(len).map_err(&e)?.to_vec();
    let pad = (4 - c.off % 4) % 4;
    for &b in c.take(pad).map_err(&e)? {
        if b != 0 {
            return Err(SheetTableError::NonZeroPad { off: start, pad: b });
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formula_bytes(f: [u32; 6]) -> Vec<u8> {
        f.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// §3.3's own worked example: the 2015 portal's three formulas.
    #[test]
    fn the_vital_table_is_keyed_by_the_odd_ids() {
        let mut b = ATTRIBUTE_2ND_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend(formula_bytes([0, 1, 0, 2, 2, 0])); // max health: Endurance / 2
        b.extend(formula_bytes([0, 1, 0, 1, 2, 0])); // max stamina: Endurance
        b.extend(formula_bytes([0, 1, 0, 1, 6, 0])); // max mana: Self
        assert_eq!(b.len(), 76);
        let t = Attribute2ndTable::parse(&b).unwrap();

        assert_eq!(t.formula(1).unwrap().z, 2);
        assert_eq!(t.formula(3).unwrap().attr1, 2);
        assert_eq!(t.formula(5).unwrap().attr1, 6);
        // The even ids are current values: there is no formula for them at all.
        for id in [0u32, 2, 4, 6, 7] {
            assert!(t.formula(id).is_none(), "id {id} answered");
        }
        // Endurance 200 -> 100 health, 200 stamina; Self 150 -> 150 mana.
        assert_eq!(t.formula(1).unwrap().calculate(200, 0), Some(100));
        assert_eq!(t.formula(3).unwrap().calculate(200, 0), Some(200));
        assert_eq!(t.formula(5).unwrap().calculate(150, 0), Some(150));
    }

    /// A short or long record is a parse error, not a truncated table.
    #[test]
    fn the_vital_table_must_consume_exactly() {
        let mut b = ATTRIBUTE_2ND_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend(formula_bytes([0, 1, 0, 2, 2, 0]));
        assert!(matches!(
            Attribute2ndTable::parse(&b),
            Err(SheetTableError::Short { .. })
        ));
        b.extend(formula_bytes([0, 1, 0, 1, 2, 0]));
        b.extend(formula_bytes([0, 1, 0, 1, 6, 0]));
        b.push(0);
        assert!(matches!(
            Attribute2ndTable::parse(&b),
            Err(SheetTableError::Surplus { .. })
        ));
    }

    /// §3.3/§4.5 as A·R105 corrected them: `_z == 0` is a *failure*, not a
    /// zero, and the numerator wraps mod 2³² and widens **unsigned**, so an
    /// absurd attribute goes huge rather than negative.
    #[test]
    fn a_zero_divisor_fails_and_the_numerator_wraps() {
        let f = SkillFormula {
            w: 0,
            x: 1,
            y: 0,
            z: 0,
            attr1: 2,
            attr2: 0,
        };
        assert_eq!(f.calculate(200, 0), None);
        let big = SkillFormula {
            w: 0,
            x: 0x4000_0000,
            y: 0,
            z: 1,
            attr1: 2,
            attr2: 0,
        };
        // 0x40000000 * 3 wraps to 0xC0000000. Widened UNSIGNED that is
        // 3_221_225_472, past `i32`; signed it would be -1_073_741_824. The
        // sign is the whole of A·R105's correction, so pin the sign, and pin
        // that a value inside the wrap is untouched by it.
        assert!(
            big.calculate(3, 0).unwrap() > 0,
            "the widening is unsigned: a wrapped numerator is huge, not negative"
        );
        assert_eq!(big.calculate(1, 0), Some(0x4000_0000));
    }

    /// Both terms, and the round-half-up the client's `+ 0.5` floor gives.
    #[test]
    fn calculate_rounds_half_up_over_both_attributes() {
        let f = SkillFormula {
            w: 5,
            x: 1,
            y: 1,
            z: 2,
            attr1: 1,
            attr2: 2,
        };
        // (10 + 10 + 5) / 2 = 12.5 -> 13
        assert_eq!(f.calculate(10, 10), Some(13));
        // (10 + 9 + 5) / 2 = 12 -> 12
        assert_eq!(f.calculate(10, 9), Some(12));
    }

    fn xp_bytes(maxima: [u32; 5], curves: [&[u32]; 4], level: &[u64], credit: &[u32]) -> Vec<u8> {
        let mut b = XP_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend(maxima.iter().flat_map(|v| v.to_le_bytes()));
        for c in curves {
            b.extend(c.iter().flat_map(|v| v.to_le_bytes()));
        }
        b.extend(level.iter().flat_map(|v| v.to_le_bytes()));
        b.extend(credit.iter().flat_map(|v| v.to_le_bytes()));
        b
    }

    /// §3.9's shape, and §3.5's "largest index whose entry is <= xp".
    #[test]
    fn the_xp_table_consumes_exactly_and_indexes_by_floor() {
        let curve = [0u32, 10, 30, 60];
        let level = [0u64, 100, 500];
        let credit = [0u32, 1, 2];
        let b = xp_bytes([3, 3, 3, 3, 2], [&curve; 4], &level, &credit);
        let t = ExperienceTable::parse(&b).unwrap();
        assert_eq!(t.max_level, 2);
        assert_eq!(
            t.credit.len(),
            3,
            "the credit curve is the LEVEL curve's length"
        );

        assert_eq!(t.attribute_rank(0), 0);
        assert_eq!(t.attribute_rank(9), 0);
        assert_eq!(t.attribute_rank(10), 1);
        assert_eq!(t.attribute_rank(59), 2);
        assert_eq!(
            t.attribute_rank(1_000),
            3,
            "past the end clamps to the maximum"
        );
        assert_eq!(t.level_for_experience(499), 1);
        assert_eq!(t.level_for_experience(-1), 0, "a negative total is level 0");
        assert_eq!(t.experience_for_level(2), Some(500));
        assert_eq!(t.experience_for_level(3), None);

        let mut long = b.clone();
        long.push(0);
        assert!(matches!(
            ExperienceTable::parse(&long),
            Err(SheetTableError::Surplus { .. })
        ));
    }

    /// A record that names itself wrongly is refused before anything is read out
    /// of it.
    #[test]
    fn a_record_must_name_itself() {
        let mut b = 0x0E00_0099u32.to_le_bytes().to_vec();
        b.extend([0u8; 72]);
        assert!(matches!(
            Attribute2ndTable::parse(&b),
            Err(SheetTableError::WrongDataId { .. })
        ));
    }

    fn skill_bytes(entries: &[(u32, &str, u32)]) -> Vec<u8> {
        let mut b = SKILL_TABLE_DID.raw().to_le_bytes().to_vec();
        b.extend((((0x40u32) << 16) | entries.len() as u32).to_le_bytes());
        for (id, name, min_level) in entries {
            b.extend(id.to_le_bytes());
            for s in ["d".as_bytes(), name.as_bytes()] {
                b.extend((s.len() as u16).to_le_bytes());
                b.extend(s);
                let pad = (4 - b.len() % 4) % 4;
                b.extend(std::iter::repeat(0u8).take(pad));
            }
            for v in [0u32, 4, 8, 1, 1, *min_level] {
                b.extend(v.to_le_bytes());
            }
            b.extend([0u8; SKILL_FORMULA_SIZE]);
            for v in [1.0f64, 0.0, 1.0] {
                b.extend(v.to_le_bytes());
            }
        }
        b
    }

    #[test]
    fn the_skill_table_reads_its_hash_and_its_strings() {
        let b = skill_bytes(&[(6, "Melee Defense", 1), (14, "Alchemy", 2)]);
        let t = SkillTable::parse(&b).unwrap();
        assert_eq!(t.table_size, 0x40);
        assert_eq!(t.skills.len(), 2);
        assert_eq!(t.get(6).unwrap().name_lossy(), "Melee Defense");
        assert_eq!(t.get(14).unwrap().min_level, 2);
        assert_eq!(t.get(14).unwrap().trained_cost, 4);
        assert_eq!(t.get(14).unwrap().specialized_cost, 8);
        // The wire carries ids the DAT does not name (`enums.md` §8): absence is a
        // legitimate answer, not an error.
        assert!(t.get(9).is_none());
    }

    #[test]
    fn a_duplicate_skill_key_aborts_the_load() {
        let b = skill_bytes(&[(6, "Melee Defense", 1), (6, "Melee Defense", 1)]);
        assert!(matches!(
            SkillTable::parse(&b),
            Err(SheetTableError::DuplicateKey { key: 6 })
        ));
    }

    /// The pad is written and it is written as zero.
    #[test]
    fn a_non_zero_string_pad_is_an_error() {
        let mut b = skill_bytes(&[(6, "Melee", 1)]);
        // "Melee" is 5 bytes at a 4-aligned start + 2 length bytes -> one pad byte.
        let i = b
            .windows(5)
            .position(|w| w == b"Melee")
            .expect("the name is in there")
            + 5;
        b[i] = 1;
        assert!(matches!(
            SkillTable::parse(&b),
            Err(SheetTableError::NonZeroPad { .. })
        ));
    }
}

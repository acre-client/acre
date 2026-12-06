//! STRING_TABLE + STRING_STATE — the localization records and
//! `compute_str_hash`.
//!
//! Implemented from `specs/dat/stringtable.md` (§ references below). STRICT:
//! exact consumption and byte-exact re-encoding. STRING_STATE is the one
//! interface record with NO leading-DID envelope (§4) — its bytes begin at
//! the version word.

use crate::cursor::Cur;
use crate::stringmeta as meta;
use crate::uiprims::{bool8, done, parse_ihash, pstr_w, put_bool8, put_ihash, put_pstr_w};
pub use crate::uiprims::{IHash, UiDatError};

type Result<T> = std::result::Result<T, UiDatError>;

/// §3.4: the key function — signed-char ELF-fold with the `0xFFFFFFFF`
/// sentinel remap. This is the key of every `strings` entry, of
/// `StringInfo::string_id`, and of M9's title second hop.
pub fn compute_str_hash(token: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in token {
        let c = i32::from(b as i8); // signed: bytes >= 0x80 subtract 256
        h = h.wrapping_mul(16).wrapping_add(c as u32);
        let top = h & 0xF000_0000;
        if top != 0 {
            h = (h ^ (top >> 24)) & 0x0FFF_FFFF;
        }
    }
    if h == 0xFFFF_FFFF {
        0xFFFF_FFFE
    } else {
        h
    }
}

/// §3.2: one table entry — N fragments interleaved with up to N variable
/// slots, and the write-side var-name pack behind its stored flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableString {
    /// 0, or a STRING_TABLE DID this key redirects to (retail: none).
    pub redirect: u32,
    /// The fixed text fragments (UTF-16 units as stored).
    pub strings: Vec<Vec<u16>>,
    /// Variable ids interleaved between fragments, paired by index (§3.3).
    pub variables: Vec<u32>,
    /// The stored flag is authoritative on read (§4: its truth is a
    /// write-side heuristic — treat it as data, not derivable).
    pub var_names_flag: bool,
    pub var_names: Vec<Vec<u16>>,
    /// The key this entry was read under and its table's DID — not stored in the entry (the
    /// key is the hash's, the DID the record's), stamped at parse. They are the
    /// `m_stringID` / `m_tableID` a `StringInfo` asks with, which `dat/stringmeta.md`
    /// §3.1.1's failure placeholder prints (item SM1).
    pub key: u32,
    pub table_did: u32,
}

impl TableString {
    fn parse(c: &mut Cur, key: u32, table_did: u32) -> Result<Self> {
        let redirect = c.u32()?;
        // §3.1.4: sarray counts are PLAIN u32.
        let n = c.u32()? as usize;
        let mut strings = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            strings.push(pstr_w(c)?);
        }
        let n = c.u32()? as usize;
        let mut variables = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            variables.push(c.u32()?);
        }
        let var_names_flag = bool8(c)?;
        let mut var_names = Vec::new();
        if var_names_flag {
            let n = c.u32()? as usize;
            for _ in 0..n {
                var_names.push(pstr_w(c)?);
            }
        }
        Ok(TableString {
            redirect,
            strings,
            variables,
            var_names_flag,
            var_names,
            key,
            table_did,
        })
    }

    fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.redirect.to_le_bytes());
        out.extend_from_slice(&(self.strings.len() as u32).to_le_bytes());
        for s in &self.strings {
            put_pstr_w(out, s);
        }
        out.extend_from_slice(&(self.variables.len() as u32).to_le_bytes());
        for v in &self.variables {
            out.extend_from_slice(&v.to_le_bytes());
        }
        put_bool8(out, self.var_names_flag);
        if self.var_names_flag {
            out.extend_from_slice(&(self.var_names.len() as u32).to_le_bytes());
            for s in &self.var_names {
                put_pstr_w(out, s);
            }
        }
    }

    /// `StringTableMetaLanguage::UnescapeString` (`dat/stringmeta.md` §3.9), the LAST stage of
    /// the display pipeline — *meta-render → strip trailing `[...]` → unescape* — over a
    /// `&str` ([`crate::stringmeta::unescape_string`] is the one body).
    ///
    /// `IsEscapeChar` is true for the ten punctuation characters `` [ ] ! { } # \ | ^ $ ``,
    /// and four control codes additionally have escape LETTERS: `\t` tab, `\n` LF, `\r` CR,
    /// `\q` `"`. **A `\` followed by anything else is left alone** — both characters are
    /// copied (§3.9's census: one bare `\A` shipped, copied through).
    pub fn unescape(s: &str) -> String {
        let u: Vec<u16> = s.encode_utf16().collect();
        String::from_utf16_lossy(&meta::unescape_string(&u))
    }

    /// **`StringInfo::InqStringInternal`'s table half** (`dat/stringmeta.md` §3.1, §3.1.1) for
    /// this entry, the key and table already found: the buffer first holds the
    /// `<string table error; …>` placeholder; the values are collected in `m_variables` order
    /// (`StringTable::GetString`'s meta path) — any one missing returns `gsMissingVariable`
    /// with the placeholder untouched; `RenderString` (§3.2) replaces it with the render, or
    /// with the partial render of a pass-2 failure, or leaves it on any earlier failure
    /// (`gsMetaLanguageError`); then `StripMetaLetters` unless `keep_meta`, whatever the code.
    /// `lang` is the STRING_STATE record (`None`: the shims' fallbacks, §3.6 / §3.13).
    pub fn inq_internal(
        &self,
        mut value: impl FnMut(u32) -> Option<Vec<u16>>,
        lang: Option<&LanguageInfo>,
        keep_meta: bool,
    ) -> (Vec<u16>, meta::GetStringErrorCode) {
        use meta::{GetStringErrorCode as G, RenderOutcome as R};
        let mut out: Vec<u16> = meta::error_placeholder(self.key, self.table_did)
            .encode_utf16()
            .collect();
        // Every id is looked up; none short-circuits.
        let values: Vec<Option<Vec<u16>>> = self.variables.iter().map(|&id| value(id)).collect();
        let code = if values.iter().any(Option::is_none) {
            G::MissingVariable
        } else {
            let values: Vec<Vec<u16>> = values.into_iter().flatten().collect();
            match meta::render_string(&self.strings, &values, &self.var_names, lang) {
                R::Ok { out: o, .. } => {
                    out = o;
                    G::Success
                }
                R::Partial { out: o, .. } => {
                    out = o;
                    G::MetaLanguageError
                }
                R::Abandoned(_) => G::MetaLanguageError,
            }
        };
        if !keep_meta {
            out = meta::strip_meta_letters(&out);
        }
        (out, code)
    }

    /// **`StringInfo::InqString`** (§3.1 / §3.1.1): [`Self::inq_internal`] with the meta letters
    /// stripped, and `UnescapeString` on `gsSuccess` only — so a failure shows the placeholder
    /// (or a partial render with its escapes), never an empty string or a variable's name.
    pub fn inq_string(
        &self,
        value: impl FnMut(u32) -> Option<Vec<u16>>,
        lang: Option<&LanguageInfo>,
    ) -> (String, meta::GetStringErrorCode) {
        let (out, code) = self.inq_internal(value, lang, false);
        let out = if code == meta::GetStringErrorCode::Success {
            meta::unescape_string(&out)
        } else {
            out
        };
        (String::from_utf16_lossy(&out), code)
    }

    /// The entry through the meta-language path (`StringInfo::GetString` — the accessor that
    /// never tests the result, §3.1.1), every variable a STRING value answered by `var`, with
    /// no STRING_STATE record (the shims' fallbacks, which are the English record's values —
    /// §3.13 / §3.12). A variable `var` does not answer shows the placeholder.
    pub fn render(&self, mut var: impl FnMut(u32) -> Option<String>) -> String {
        self.inq_string(|id| var(id).map(|s| s.encode_utf16().collect()), None)
            .0
    }

    /// [`Self::render`] with TYPED variables, each rendered by `StringInfoData::ToString`
    /// (§3.11) through `fmt`'s STRING_STATE record — an integer by `NumToString(n, 0, true,
    /// −1)`, a float by `NumToString(f, m_iPrecision, true, −1)` (§3.12) — and the record's
    /// plural flags and letter pools in the render.
    pub fn render_vars(
        &self,
        fmt: &NumberFormat,
        mut var: impl FnMut(u32) -> Option<VarValue>,
    ) -> String {
        self.inq_string(
            |id| var(id).map(|v| v.render(fmt).encode_utf16().collect()),
            Some(&fmt.lang),
        )
        .0
    }
}

/// A typed StringInfo variable value — the producer-side kinds the §6 panels bind
/// (`dat/stringmeta.md` §3.11: `LInt_StringInfoData` type 4, `Double_StringInfoData` type 2,
/// and an already-rendered string).
#[derive(Debug, Clone, PartialEq)]
pub enum VarValue {
    Str(String),
    Int(i64),
    /// `Double_StringInfoData` (`dat/stringmeta.md` §3.11 type 2): the value and its
    /// `m_iPrecision`, the fraction-digit count — a property of the VARIABLE (§3.12).
    Float(f64, u16),
}

impl VarValue {
    /// Blank = the empty string (the `[!b]` test).
    pub fn is_blank(&self) -> bool {
        matches!(self, VarValue::Str(s) if s.is_empty())
    }
    /// The `[1]` test: the value is exactly one.
    pub fn is_one(&self) -> bool {
        match self {
            VarValue::Int(n) => *n == 1,
            VarValue::Float(f, _) => *f == 1.0,
            VarValue::Str(s) => s == "1",
        }
    }
    /// `StringInfoData::ToString` (§3.11): a string as it is; `LInt` by
    /// `NumToString((double)v, 0, true, −1)`; `Double` by `NumToString(v, precision, true, −1)`.
    pub fn render(&self, fmt: &NumberFormat) -> String {
        match self {
            VarValue::Str(s) => s.clone(),
            VarValue::Int(n) => fmt.lang.num_to_string(*n as f64, 0, true, 0xFFFF),
            VarValue::Float(f, precision) => fmt.lang.num_to_string(*f, *precision, true, 0xFFFF),
        }
    }
}

/// The STRING_STATE number rules a rendering uses (§3.5: `groupingSize`,
/// `groupingSeperator`, `decimalSeperator`), and the whole record the meta-language reads
/// (`lang`: `NumToString`, the plural flags, the letter pools — item SM1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberFormat {
    pub grouping_size: u16,
    pub grouping_separator: String,
    pub decimal_separator: String,
    /// Decimal places a float variable renders with. [DERIVED — the retail
    /// Link Status window prints "0.00%"; `numDecimalDigits` in the record
    /// is 5 and is evidently not this.]
    pub float_decimals: usize,
    /// The record itself.
    pub lang: LanguageInfo,
}

impl Default for NumberFormat {
    /// The English record's values (grouping 3, ",", ".") — [`LanguageInfo::english`].
    fn default() -> Self {
        NumberFormat::from_language(&LanguageInfo::english())
    }
}

impl NumberFormat {
    pub fn from_language(li: &LanguageInfo) -> NumberFormat {
        NumberFormat {
            grouping_size: li.grouping_size,
            grouping_separator: String::from_utf16_lossy(&li.grouping_seperator),
            decimal_separator: String::from_utf16_lossy(&li.decimal_seperator),
            float_decimals: 2,
            lang: li.clone(),
        }
    }

    /// An integer with grouping separators.
    pub fn int(&self, n: i64) -> String {
        let digits = n.unsigned_abs().to_string();
        let g = usize::from(self.grouping_size.max(1));
        let mut out = String::with_capacity(digits.len() + digits.len() / g + 1);
        if n < 0 {
            out.push('-');
        }
        for (i, ch) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i) % g == 0 {
                out.push_str(&self.grouping_separator);
            }
            out.push(ch);
        }
        out
    }

    /// A float with the fixed decimal count and the record's separator.
    pub fn float(&self, f: f64) -> String {
        self.float_with(f, self.float_decimals as u16)
    }

    /// A float with `precision` fraction digits and the record's separator; precision 0
    /// writes no separator (`dat/stringmeta.md` §3.12: the integer digits alone).
    pub fn float_with(&self, f: f64, precision: u16) -> String {
        let s = format!("{:.*}", usize::from(precision), f);
        match s.split_once('.') {
            Some((int, frac)) => {
                let n: i64 = int.parse().unwrap_or(0);
                let mut out = if int.starts_with('-') && n == 0 {
                    format!("-{}", self.int(0))
                } else {
                    self.int(n)
                };
                out.push_str(&self.decimal_separator);
                out.push_str(frac);
                out
            }
            None => s,
        }
    }
}

// §3.1: one STRING_TABLE record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringTable {
    pub did: u32,
    pub version: u32,
    /// key = `compute_str_hash(token)` — a hash, not an id (§4).
    pub strings: IHash<TableString>,
}

impl StringTable {
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let version = c.u32()?;
        let strings = parse_ihash(&mut c, |c, key| TableString::parse(c, key, did))?;
        done(&c)?;
        Ok(StringTable {
            did,
            version,
            strings,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&self.did.to_le_bytes());
        out.extend_from_slice(&self.version.to_le_bytes());
        put_ihash(&mut out, &self.strings, |o, s| s.encode(o));
        out
    }

    pub fn get(&self, key: u32) -> Option<&TableString> {
        self.strings.get(key)
    }
}

/// §3.5: the STRING_STATE record (`CLanguageInfo`) — number formatting,
/// plural rules, name letter pools, IME settings. No DID envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageInfo {
    pub version: i32,
    pub base: u16,
    pub num_decimal_digits: u16,
    pub leading_zero: bool,
    pub grouping_size: u16,
    pub numerals: Vec<u16>,
    pub decimal_seperator: Vec<u16>,
    pub grouping_seperator: Vec<u16>,
    pub negative_number_format: Vec<u16>,
    pub plural: [bool; 5],
    pub treasure_prefix_letters: Vec<u16>,
    pub treasure_middle_letters: Vec<u16>,
    pub treasure_suffix_letters: Vec<u16>,
    pub male_player_letters: Vec<u16>,
    pub female_player_letters: Vec<u16>,
    pub ime: [u32; 17],
    pub word_wrap_on_space: i32,
    pub additional_settings: Vec<u16>,
    pub additional_flags: u32,
}

impl LanguageInfo {
    /// `StringInfoDataHelper::NumToString(value, precision, bGrouping, base)` — the digit
    /// mill of `dat/stringmeta.md` §3.12, run over this record: `precision` fraction digits,
    /// each digit recomputed with `pow` and rounded half up on its own, the buffer built
    /// right to left in 63 cells, a grouping separator before every integer place that is a
    /// multiple of `groupingSize`, the decimal separator when the place counter reaches 0.
    /// `base` 0xFFFF asks the record. `""` for every refusal §3.12 lists.
    pub fn num_to_string(&self, value: f64, precision: u16, grouping: bool, base: u16) -> String {
        let base = if base == 0xFFFF { self.base } else { base };
        if base <= 1 || precision >= 21 || self.numerals.len() < usize::from(base) {
            return String::new();
        }
        const CELLS: usize = 63;
        let b = f64::from(base);
        let mut absval = value.abs();
        let limit = absval.max(1.0);
        let mut i: i16 = -(precision as i16);
        let mut place = b.powf(f64::from(i));
        let mut digits: u16 = 0;
        // Right to left: pushed here, reversed at the end.
        let mut buf: Vec<u16> = Vec::new();
        loop {
            let d =
                ((absval * b.powf(f64::from(-i)) + 0.5).trunc() as i64).rem_euclid(i64::from(base));
            buf.push(self.numerals[d as usize]);
            digits += 1;
            absval -= d as f64 * place;
            place *= b;
            i += 1;
            if place > limit && (!self.leading_zero || digits >= self.num_decimal_digits) {
                break;
            }
            if buf.len() >= CELLS {
                return String::new();
            }
            if grouping && i > 0 && self.grouping_size != 0 && i as u16 % self.grouping_size == 0 {
                buf.extend(self.grouping_seperator.iter().rev());
            }
            if i == 0 {
                buf.extend(self.decimal_seperator.iter().rev());
            }
        }
        buf.reverse();
        let s = String::from_utf16_lossy(&buf);
        if value < 0.0 {
            String::from_utf16_lossy(&self.negative_number_format).replacen("%s", &s, 1)
        } else if base == 16 {
            format!("0x{s}")
        } else {
            s
        }
    }

    /// The English STRING_STATE record's rendering fields as `dat/stringmeta.md` §3.12 / §3.13
    /// state them (identical in both DAT sets): base 10, `numerals` `01234567890ABCDEF` (the
    /// shipped duplicated `0`), grouping 3 with `,`, decimal `.`, negative `-%s`,
    /// `leadingZero` 0, `numDecimalDigits` 5, only `isOneSingular` set, treasure `v` / `mfnp`
    /// / `s`, male `mn`, female `fn`. The IME words, `m_wordWrapOnSpace` and the additional
    /// settings are zero — no render reads them. For a caller with no record loaded (the
    /// tests, [`NumberFormat::default`]); the game reads the record itself.
    pub fn english() -> LanguageInfo {
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        LanguageInfo {
            version: 1,
            base: 10,
            num_decimal_digits: 5,
            leading_zero: false,
            grouping_size: 3,
            numerals: w("01234567890ABCDEF"),
            decimal_seperator: w("."),
            grouping_seperator: w(","),
            negative_number_format: w("-%s"),
            plural: [false, true, false, false, false],
            treasure_prefix_letters: w("v"),
            treasure_middle_letters: w("mfnp"),
            treasure_suffix_letters: w("s"),
            male_player_letters: w("mn"),
            female_player_letters: w("fn"),
            ime: [0; 17],
            word_wrap_on_space: 0,
            additional_settings: Vec::new(),
            additional_flags: 0,
        }
    }

    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let version = c.u32()? as i32;
        let base = c.u16()?;
        let num_decimal_digits = c.u16()?;
        let leading_zero = bool8(&mut c)?;
        let grouping_size = c.u16()?;
        let numerals = pstr_w(&mut c)?;
        let decimal_seperator = pstr_w(&mut c)?;
        let grouping_seperator = pstr_w(&mut c)?;
        let negative_number_format = pstr_w(&mut c)?;
        let mut plural = [false; 5];
        for p in &mut plural {
            *p = bool8(&mut c)?;
        }
        let treasure_prefix_letters = pstr_w(&mut c)?;
        let treasure_middle_letters = pstr_w(&mut c)?;
        let treasure_suffix_letters = pstr_w(&mut c)?;
        let male_player_letters = pstr_w(&mut c)?;
        let female_player_letters = pstr_w(&mut c)?;
        let mut ime = [0u32; 17];
        for x in &mut ime {
            *x = c.u32()?;
        }
        let word_wrap_on_space = c.u32()? as i32;
        let additional_settings = pstr_w(&mut c)?;
        let additional_flags = c.u32()?;
        done(&c)?;
        Ok(LanguageInfo {
            version,
            base,
            num_decimal_digits,
            leading_zero,
            grouping_size,
            numerals,
            decimal_seperator,
            grouping_seperator,
            negative_number_format,
            plural,
            treasure_prefix_letters,
            treasure_middle_letters,
            treasure_suffix_letters,
            male_player_letters,
            female_player_letters,
            ime,
            word_wrap_on_space,
            additional_settings,
            additional_flags,
        })
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.version as u32).to_le_bytes());
        out.extend_from_slice(&self.base.to_le_bytes());
        out.extend_from_slice(&self.num_decimal_digits.to_le_bytes());
        put_bool8(&mut out, self.leading_zero);
        out.extend_from_slice(&self.grouping_size.to_le_bytes());
        for s in [
            &self.numerals,
            &self.decimal_seperator,
            &self.grouping_seperator,
            &self.negative_number_format,
        ] {
            put_pstr_w(&mut out, s);
        }
        for p in self.plural {
            put_bool8(&mut out, p);
        }
        for s in [
            &self.treasure_prefix_letters,
            &self.treasure_middle_letters,
            &self.treasure_suffix_letters,
            &self.male_player_letters,
            &self.female_player_letters,
        ] {
            put_pstr_w(&mut out, s);
        }
        for x in self.ime {
            out.extend_from_slice(&x.to_le_bytes());
        }
        out.extend_from_slice(&(self.word_wrap_on_space as u32).to_le_bytes());
        put_pstr_w(&mut out, &self.additional_settings);
        out.extend_from_slice(&self.additional_flags.to_le_bytes());
        out
    }
}

// put_cu32/cu32 are pulled in through uiprims for the ihash; silence the
// direct-import lint by using them in tests.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn str_hash_empty_and_fold() {
        // §3.4: the empty string hashes to 0.
        assert_eq!(compute_str_hash(b""), 0);
        // Pure-ASCII short tokens never trip the fold: h = c1*16 + c2 ...
        assert_eq!(compute_str_hash(b"A"), 65);
        assert_eq!(compute_str_hash(b"AB"), 65 * 16 + 66);
        // Signed chars: a byte >= 0x80 subtracts 256, which sign-extends
        // into the top nibble and trips the fold immediately:
        // h = 0xFFFFFF80 -> (h ^ 0xF0) & 0x0FFFFFFF = 0x0FFFFF70.
        assert_eq!(compute_str_hash(&[0x80]), 0x0FFF_FF70);
    }

    #[test]
    fn render_interleaves_by_index() {
        // §3.3: fragment/variable interleave, variable last only when the
        // two lists are equal length.
        let e = TableString {
            redirect: 0,
            strings: vec![
                "You hit ".encode_utf16().collect(),
                " for ".encode_utf16().collect(),
                " points.".encode_utf16().collect(),
            ],
            variables: vec![1, 2],
            var_names_flag: false,
            var_names: vec![],
            key: 0x0ABC_DEF0,
            table_did: 0x2300_0006,
        };
        let s = e.render(|id| Some(if id == 1 { "a rat".into() } else { "5".into() }));
        assert_eq!(s, "You hit a rat for 5 points.");
        // `dat/stringmeta.md` §3.1.1: a variable the caller does not supply leaves the
        // placeholder `InqStringInternal` wrote first — never an empty string or a name.
        let s = e.render(|id| (id == 1).then(|| "a rat".into()));
        assert_eq!(
            s,
            "<string table error; token: 0x0ABCDEF0 tableDID: 0x23000006>"
        );
    }

    #[test]
    fn table_round_trip() {
        let mut bytes = vec![];
        // did, version
        bytes.extend_from_slice(&0x2300_000Eu32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        // ihash: bucket 3, 1 entry, key 0x42
        bytes.push(3);
        crate::uiprims::put_cu32(&mut bytes, 1);
        bytes.extend_from_slice(&0x42u32.to_le_bytes());
        // entry: redirect 0, 1 fragment "Hi", 0 vars, flag 0
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        crate::uiprims::put_cu32(&mut bytes, 2);
        for u in "Hi".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.push(0);
        let t = StringTable::parse(&bytes).unwrap();
        assert_eq!(t.encode(), bytes);
        assert_eq!(t.get(0x42).unwrap().strings.len(), 1);
    }
    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn entry(frags: &[&str], vars: &[u32]) -> TableString {
        TableString {
            redirect: 0,
            strings: frags.iter().map(|f| w(f)).collect(),
            variables: vars.to_vec(),
            var_names_flag: false,
            var_names: Vec::new(),
            key: 0x0ABC_DEF0,
            table_did: 0x2300_0006,
        }
    }

    /// `ID_DurationFormat` as the English Calendar table stores it (the
    /// seven `#n:` segments), rendered as retail did for the reference character:
    /// "1 week 5 days 2 hours 52 minutes 29 seconds" — blank units emit
    /// nothing, the separating space rides the `{ [!b]}` clause, the
    /// singular/plural word is §3.8's scoring (` week[1!b]` 4 vs ` weeks[!b]` 2 for
    /// `1`; a 2–2 tie goes to the LAST for `5`), and §3.10's trim drops the leading
    /// space (`dat/stringmeta.md` §3.8's worked example, §6 `[D4]`).
    #[test]
    fn duration_format_clauses_render_the_retail_line() {
        let e = entry(
            &[
                "#1:",
                "#1:{ year[1!b]| years[!b]}#2:{ [!b]}#2:",
                "#2:{ month[1!b]| months[!b]}#3:{ [!b]}#3:",
                "#3:{ week[1!b]| weeks[!b]}#4:{ [!b]}#4:",
                "#4:{ day[1!b]| days[!b]}#5:{ [!b]}#5:",
                "#5:{ hour[1!b]| hours[!b]}#6:{ [!b]}#6:",
                "#6:{ minute[1!b]| minutes[!b]}#7:{ [!b]}#7:",
                "#7:{ second[1!b]| seconds[!b]}",
            ],
            &[1, 2, 3, 4, 5, 6, 7],
        );
        let vals = [None, None, Some(1), Some(5), Some(2), Some(52), Some(29)];
        let fmt = NumberFormat::default();
        let out = e.render_vars(&fmt, |id| {
            Some(match vals[id as usize - 1] {
                Some(n) => VarValue::Int(n),
                None => VarValue::Str(String::new()),
            })
        });
        // §3.10: `RenderString` left-trims the first non-blank unit's separator.
        assert_eq!(out, "1 week 5 days 2 hours 52 minutes 29 seconds");
        // Every unit blank but one, singular.
        let out = e.render_vars(&fmt, |id| {
            Some(if id == 7 {
                VarValue::Int(1)
            } else {
                VarValue::Str(String::new())
            })
        });
        assert_eq!(out, "1 second");
        // Years lead with no separator clause at all.
        let out = e.render_vars(&fmt, |id| {
            Some(match id {
                1 => VarValue::Int(2),
                4 => VarValue::Int(1),
                _ => VarValue::Str(String::new()),
            })
        });
        assert_eq!(out, "2 years 1 day");
        // §6 `[D4]`: every unit blank renders the empty string (no alternative scores).
        let out = e.render_vars(&fmt, |_| Some(VarValue::Str(String::new())));
        assert_eq!(out, "");
    }

    /// The plural clause with an implicit subject (the variable just
    /// interleaved), and the integer grouping retail shows ("1,400").
    ///
    /// The line break is the ESCAPE `\n` (backslash + `n`), the form the tables ship
    /// (`dat/stringmeta.md` §3.9's census). The pipeline is *meta-render → strip
    /// trailing `[...]` → unescape* (§3.1), and `StripMetaLetters` right-trims
    /// whitespace (§3.9) BEFORE the unescape — so the escape survives to become the
    /// LF, where a raw U+000A ending the fragment is trimmed away.
    #[test]
    fn plural_clause_and_grouping() {
        let e = entry(
            &[
                "You have augmented your Innate Strength ",
                " {time[1]|times}.\\n",
            ],
            &[0x0ea1_7933],
        );
        let fmt = NumberFormat::default();
        let one = e.render_vars(&fmt, |_| Some(VarValue::Int(1)));
        assert_eq!(one, "You have augmented your Innate Strength 1 time.\n");
        let many = e.render_vars(&fmt, |_| Some(VarValue::Int(1400)));
        assert_eq!(
            many,
            "You have augmented your Innate Strength 1,400 times.\n"
        );
        assert_eq!(fmt.int(-1234567), "-1,234,567");
        // §3.12's worked values through the record: `NumToString(1400, 0, true, −1)`,
        // `(0.0, 2, true, −1)`, and the shipped numerals' duplicated `0` in base 16.
        assert_eq!(fmt.lang.num_to_string(1400.0, 0, true, 0xFFFF), "1,400");
        assert_eq!(fmt.lang.num_to_string(0.0, 2, true, 0xFFFF), "0.00");
        assert_eq!(fmt.lang.num_to_string(255.0, 0, false, 16), "0xEE");
        assert_eq!(fmt.float(0.0), "0.00");
        assert_eq!(fmt.float(1234.5), "1,234.50");
    }

    /// `dat/stringmeta.md` §3.9's `UnescapeString`, at every boundary it has.
    ///
    /// The whole reason it exists in this client: `ID_CharGen_NamePrompt` is
    /// stored `\[ Name \]` — `[` and `]` are lexer tokens, so the table escapes
    /// them — and `ui/frontend.md` §6.12.2 says the field seeds with
    /// `[ Name ]`. Before this, one call site in `acre` fixed up `\n` by
    /// hand with a `.replace` and every other escaped string in the DAT came
    /// through with its backslashes intact.
    #[test]
    fn unescape_is_the_3_9_alphabet_and_nothing_else() {
        let u = TableString::unescape;
        // The ten punctuation escapes.
        for (esc, want) in [
            (r"\[", "["),
            (r"\]", "]"),
            (r"\!", "!"),
            (r"\{", "{"),
            (r"\}", "}"),
            (r"\#", "#"),
            (r"\\", "\\"),
            (r"\|", "|"),
            (r"\^", "^"),
            (r"\$", "$"),
        ] {
            assert_eq!(u(esc), want, "{esc} should collapse to {want}");
        }
        // The four control letters.
        assert_eq!(u(r"\t"), "\t");
        assert_eq!(u(r"\n"), "\n");
        assert_eq!(u(r"\r"), "\r");
        assert_eq!(u(r"\q"), "\"");
        // §6.12.2's own string, both halves.
        assert_eq!(u(r"\[ Name \]"), "[ Name ]");
        assert_eq!(
            u(r"\[ Name \]").trim_matches(|c| c == '[' || c == ']' || c == ' '),
            "Name",
            "§6.4's trim is what the seed exists for"
        );
        // **A `\` followed by anything else is LEFT ALONE — both characters.**
        // §3.9's census of both retail DAT sets finds exactly one such sequence
        // shipped, a bare `\A`, and it is copied through. This is not a
        // tolerance; a client that swallowed the backslash would lose it.
        assert_eq!(u(r"\A"), r"\A");
        assert_eq!(u("ends with a backslash \\"), "ends with a backslash \\");
        // A string with no escapes is untouched, which is the common case.
        assert_eq!(u("Are you sure?"), "Are you sure?");
        // …and `\\n` is a literal backslash followed by an `n`, not a newline —
        // the escape of the escape, which a naive `.replace` gets wrong.
        assert_eq!(u(r"\\n"), r"\n");
    }
}

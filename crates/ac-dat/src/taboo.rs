//! `TABOO_TABLE` `0x0E00001E` — the language filter's word list (`ui/chat.md` §3.1.1,
//! A·R229).
//!
//! `{u32 did; ihash<audience → ihash<category → list>>}` in the DAT hash grammar
//! (`dat/uilayout.md` §3.1.3: `u8` bucket-size index, `cu32` count, `u32` key + value per
//! entry); a list is a `u32` count and that many `PStringBase<char>` patterns. Shipped: 32
//! single-bit audiences, each holding category 1 with the same 266 lowercase patterns.
//!
//! The pattern's stored form is the `str` shape of `dat/chargen.md` §3 (`cu32` length, the
//! bytes, no alignment) — what the record holds byte for byte; §3.1.1's "`u16` length +
//! bytes, `u32`-aligned" does not consume it (`client/BACKLOG.md`, the erratum).
//!
//! [`TabooTable::check_censors`] is `TabooTable::CheckCensors` — the check string by
//! mode, then each pattern through [`string_matches_filter`], the first hit's category
//! mapped to the result.

use crate::cursor::Cur;
use crate::uiprims::{done, parse_ihash, pstr_a, IHash, UiDatError};

/// The record's own DID (`UNIQUEDB` map `0x25000002` entry `0x11`).
pub const TABOO_TABLE: u32 = 0x0E00_001E;

/// The parsed table: audience → category → patterns, every hash in stored order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabooTable {
    pub did: u32,
    pub audiences: IHash<IHash<Vec<String>>>,
}

/// `CheckCensors`' answer for a check string that could not be built (null / empty),
/// and `TabooTableAdaptor::CheckCensorsW`'s when no table is loaded.
pub const CENSOR_NO_CHECK: u32 = 2;

impl TabooTable {
    /// Parse the record's bytes to exact consumption.
    pub fn parse(b: &[u8]) -> Result<TabooTable, UiDatError> {
        let mut c = Cur { b, off: 0 };
        let did = c.u32()?;
        let audiences = parse_ihash(&mut c, |c, _| {
            parse_ihash(c, |c, _| {
                let n = c.u32()? as usize;
                let mut list = Vec::with_capacity(n.min(1 << 12));
                for _ in 0..n {
                    list.push(ac_types::cp1252::decode(&pstr_a(c)?).into_owned());
                }
                Ok(list)
            })
        })?;
        done(&c)?;
        Ok(TabooTable { did, audiences })
    }

    /// `TabooTable::CheckCensors(word, audience, mode, &hit)` (§3.1.1): the word
    /// lower-cased, the check string built by `mode` (2 = alphabetic characters only,
    /// 3 = non-space characters only, any other = every character); each category of the
    /// audience in stored order, each pattern in list order against the WHOLE check
    /// string; the first hit ends the walk → the category mapped `1 → 3, 2 → 4, 3 → 6,
    /// 4 → 5`, with the pattern. No hit → 0; an empty check string → 2.
    pub fn check_censors(&self, word: &str, audience: u32, mode: u32) -> (u32, Option<&str>) {
        let lower = word.to_ascii_lowercase();
        let check: String = match mode {
            2 => lower.chars().filter(|c| c.is_alphabetic()).collect(),
            3 => lower.chars().filter(|c| !c.is_whitespace()).collect(),
            _ => lower,
        };
        if check.is_empty() {
            return (CENSOR_NO_CHECK, None);
        }
        let Some(categories) = self.audiences.get(audience) else {
            return (0, None);
        };
        for (category, patterns) in &categories.entries {
            for p in patterns {
                if string_matches_filter(&check, p) {
                    let result = match category {
                        1 => 3,
                        2 => 4,
                        3 => 6,
                        4 => 5,
                        // No shipped record carries another category (§3.1.1).
                        _ => 0,
                    };
                    return (result, Some(p.as_str()));
                }
            }
        }
        (0, None)
    }
}

/// `StringMatchesFilter(check, pattern)` (§3.1.1): a glob in which `*` matches any run
/// (including none) and every other character must match exactly, anchored at both
/// ends, backtracking to the last `*`. No `?`, no class, no word boundary.
pub fn string_matches_filter(check: &str, pattern: &str) -> bool {
    let s: Vec<char> = check.chars().collect();
    let p: Vec<char> = pattern.chars().collect();
    let (mut i, mut j) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if j < p.len() && p[j] == '*' {
            star = Some((j, i));
            j += 1;
        } else if j < p.len() && p[j] == s[i] {
            i += 1;
            j += 1;
        } else if let Some((sj, si)) = star {
            j = sj + 1;
            i = si + 1;
            star = Some((sj, si + 1));
        } else {
            return false;
        }
    }
    p[j..].iter().all(|&c| c == '*')
}

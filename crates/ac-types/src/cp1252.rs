//! CP-1252 — how retail widens and narrows every 8-bit string (items TX1 / TX2).
//!
//! The wire's `PStringBase<char>` (`net/session.md` String16L, `types/appraisal.md` §4
//! item 5) and every 8-bit DAT string (`dat/stringtable.md` §3.6: `pstrA` / `PString`,
//! widened by `MultiByteToWideChar(CP_ACP)` = CP-1252 on the reference machine) go
//! through this one table. A nibble-swapped DAT string is un-swapped FIRST.

/// CP-1252's `0x80..=0x9F` row; `0xA0..=0xFF` are Latin-1 (the code point is the
/// byte). The five bytes CP-1252 leaves undefined (`0x81 0x8D 0x8F 0x90 0x9D`) map
/// to the C1 control of the same value.
///
/// [DERIVED — the spec names CP-1252 (`types/appraisal.md` §4 item 5) but not what
/// an undefined byte decodes to; the same-value C1 control keeps the byte and its
/// round trip. Visible effect: such a byte draws as the font's missing glyph.]
const CP1252_80: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// An 8-bit string's bytes as text — a wire string or a DAT `pstrA` / `PString` — each
/// byte one character, CP-1252.
pub fn decode(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    if bytes.is_ascii() {
        // ASCII is valid UTF-8 byte for byte.
        return std::borrow::Cow::Borrowed(std::str::from_utf8(bytes).expect("ASCII"));
    }
    std::borrow::Cow::Owned(
        bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9F => CP1252_80[usize::from(b - 0x80)],
                _ => char::from(b),
            })
            .collect(),
    )
}

/// Text as 8-bit bytes: each character one byte, CP-1252.
///
/// [DERIVED — `net/messages-outbound.md` §3.13.3.1's name filter: "the narrowing's code
/// page was not read"; this narrows by the CP-1252 table the inbound side uses, and a
/// character with no CP-1252 byte becomes `?` (0x3F). Visible effect: such a
/// character (a CJK letter, an emoji) reaches the server and other players as `?`.]
pub fn encode(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match u32::from(c) {
            n @ 0..=0x7F => n as u8,
            n @ 0xA0..=0xFF => n as u8,
            _ => CP1252_80
                .iter()
                .position(|&m| m == c)
                .map_or(b'?', |i| 0x80 + i as u8),
        })
        .collect()
}

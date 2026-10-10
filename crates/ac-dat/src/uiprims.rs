//! Shared wire primitives of the interface-DAT record family, from
//! `specs/dat/uilayout.md` §3.1: the compressed u32, the intrusive hash
//! table, the two string forms, the plain-count array, and the validated
//! bool byte. Used by `uilayout`, `stringtable`, and `font`; crate-private
//! except for the [`IHash`] container and the shared error type, which are
//! part of those modules' public models.

use crate::cursor::{Cur, Short};

/// One error type for the whole interface family — the three record kinds
/// share a gate (`uilayout.md` §6) and these primitives.
#[derive(Debug, thiserror::Error)]
pub enum UiDatError {
    #[error("short read at {off}: need {need} of {have}")]
    Short {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("record has {0} trailing bytes past exact consumption")]
    Trailing(usize),
    #[error("cu32 value 0x{0:X} >= 2^30 cannot be encoded (§3.1.1)")]
    Cu32Range(u32),
    #[error("ihash bucket_index {0} >= 23 (§3.1.3)")]
    BadBucketIndex(u8),
    #[error("ihash key 0x{key:08X} != carried id 0x{id:08X} (§3.4: gated equal)")]
    KeyIdMismatch { key: u32, id: u32 },
    #[error("bool byte 0x{0:02X} is neither 0 nor 1 (§3.1.4)")]
    BadBool(u8),
    #[error(
        "property name 0x{0:08X} not in MASTER_PROPERTY (§3.5: a layout is unparseable without it)"
    )]
    UnknownPropertyName(u32),
    #[error("property type 0x{0:X} outside 1..0x15 (§3.5.1)")]
    UnknownPropertyType(u32),
    #[error("media type {0} outside 1..0xB (§3.6)")]
    UnknownMediaType(u32),
    #[error("media type stored twice and unequal: {list} vs {base} (§3.6: equal on all retail)")]
    MediaTypeMismatch { list: u32, base: u32 },
    #[error("UI_LAYOUT ver_ {0} selects the v0 shape -- zero retail witnesses, deliberately unimplemented (§3.1.2)")]
    V0Unimplemented(u16),
    #[error("font glyph run: {0}")]
    Font(String),
    #[error("ActionMapValue magic 0x{0:08X} != 0 (types/enums.md §11.5)")]
    BadMagic(u32),
    #[error(
        "StringInfoData type {0} outside 1..7 — Create yields a null object (dat/stringmeta.md §3.11)"
    )]
    UnknownStringInfoDataType(u16),
}

impl From<Short> for UiDatError {
    fn from(s: Short) -> Self {
        UiDatError::Short {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.1.3: an intrusive hash table as stored — the bucket-size index into
/// the 23-entry prime table, and the entries in stored order (which is what
/// byte-exact re-encoding requires; the reader never re-buckets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IHash<V> {
    pub bucket_index: u8,
    pub entries: Vec<(u32, V)>,
}

/// §3.1.3: the global 23-entry bucket-size prime table `bucket_index` indexes.
/// The reader resizes to `BUCKET_PRIMES[bucket_index]` buckets and appends in
/// stored order, so a stored table is non-decreasing in `key % prime` — which
/// is why stored order IS iteration order (`ui/framework.md` §3.4.1).
pub const BUCKET_PRIMES: [u32; 23] = [
    11, 23, 47, 89, 191, 383, 761, 1531, 3067, 6143, 12281, 24571, 49139, 98299, 196597, 393209,
    786431, 1572853, 3145721, 6291449, 12582893, 25165813, 50331599,
];

impl<V> IHash<V> {
    pub fn get(&self, key: u32) -> Option<&V> {
        self.entries.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// The number of buckets this table was unpacked at (§3.1.3).
    pub fn buckets(&self) -> u32 {
        BUCKET_PRIMES[(self.bucket_index as usize).min(BUCKET_PRIMES.len() - 1)]
    }

    /// `key % bucket_prime` — the bucket an entry lives in (§3.1.3).
    pub fn bucket_of(&self, key: u32) -> u32 {
        key % self.buckets()
    }

    /// `IntrusiveHashTable::add` — a **head insert** into the key's bucket,
    /// no resize and no rehash (`ui/framework.md` §3.4.1). Stored order is
    /// iteration order, so in the flattened `entries` that means: after every
    /// entry in a lower bucket, and BEFORE every entry already in this one.
    /// Adding several keys of one bucket therefore leaves them in reverse of
    /// the order they were added, which is exactly what the merged child hash
    /// of an incorporated desc iterates.
    pub fn add_head(&mut self, key: u32, value: V) {
        let b = self.bucket_of(key);
        let prime = self.buckets();
        let at = self
            .entries
            .iter()
            .position(|(k, _)| k % prime >= b)
            .unwrap_or(self.entries.len());
        self.entries.insert(at, (key, value));
    }
}

/// §3.1.1: compressed u32 — read any form.
pub(crate) fn cu32(c: &mut Cur) -> Result<u32, UiDatError> {
    let b0 = c.u8()?;
    if b0 < 0x80 {
        Ok(u32::from(b0))
    } else if b0 & 0x40 == 0 {
        let b1 = c.u8()?;
        Ok((u32::from(b0 & 0x7F) << 8) | u32::from(b1))
    } else {
        let b1 = c.u8()?;
        let lo = c.u16()?;
        Ok((((u32::from(b0 & 0x3F) << 8) | u32::from(b1)) << 16) | u32::from(lo))
    }
}

/// §3.1.1: write the canonical (shortest) form, as the client's write path does.
pub(crate) fn put_cu32(out: &mut Vec<u8>, v: u32) {
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x4000 {
        out.push(0x80 | (v >> 8) as u8);
        out.push(v as u8);
    } else {
        // Values >= 2^30 cannot exist in a parsed model (the reader can never
        // produce one), so encode need not fail.
        debug_assert!(v < 0x4000_0000);
        out.push(0xC0 | ((v >> 24) as u8 & 0x3F));
        out.push((v >> 16) as u8);
        out.extend_from_slice(&(v as u16).to_le_bytes());
    }
}

/// §3.1.4: one validated bool byte.
pub(crate) fn bool8(c: &mut Cur) -> Result<bool, UiDatError> {
    match c.u8()? {
        0 => Ok(false),
        1 => Ok(true),
        b => Err(UiDatError::BadBool(b)),
    }
}

pub(crate) fn put_bool8(out: &mut Vec<u8>, v: bool) {
    out.push(u8::from(v));
}

/// §3.1.4: `pstrA` — cu32 char count, no terminator.
pub(crate) fn pstr_a(c: &mut Cur) -> Result<Vec<u8>, UiDatError> {
    let n = cu32(c)? as usize;
    Ok(c.take(n)?.to_vec())
}

pub(crate) fn put_pstr_a(out: &mut Vec<u8>, s: &[u8]) {
    put_cu32(out, s.len() as u32);
    out.extend_from_slice(s);
}

/// §3.1.4: `pstrW` — cu32 code-unit count, UTF-16LE units kept as stored.
pub(crate) fn pstr_w(c: &mut Cur) -> Result<Vec<u16>, UiDatError> {
    let n = cu32(c)? as usize;
    let raw = c.take(n.checked_mul(2).ok_or(UiDatError::Trailing(0))?)?;
    Ok(raw
        .chunks_exact(2)
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect())
}

pub(crate) fn put_pstr_w(out: &mut Vec<u8>, s: &[u16]) {
    put_cu32(out, s.len() as u32);
    for u in s {
        out.extend_from_slice(&u.to_le_bytes());
    }
}

/// §3.1.3: parse an ihash; the value parser receives the entry key so record
/// modules can gate key == carried id where the spec gates it.
pub(crate) fn parse_ihash<V>(
    c: &mut Cur,
    mut value: impl FnMut(&mut Cur, u32) -> Result<V, UiDatError>,
) -> Result<IHash<V>, UiDatError> {
    let bucket_index = c.u8()?;
    if bucket_index >= 23 {
        return Err(UiDatError::BadBucketIndex(bucket_index));
    }
    let count = cu32(c)? as usize;
    let mut entries = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let key = c.u32()?;
        let v = value(c, key)?;
        entries.push((key, v));
    }
    Ok(IHash {
        bucket_index,
        entries,
    })
}

pub(crate) fn put_ihash<V>(
    out: &mut Vec<u8>,
    h: &IHash<V>,
    mut value: impl FnMut(&mut Vec<u8>, &V),
) {
    out.push(h.bucket_index);
    put_cu32(out, h.entries.len() as u32);
    for (k, v) in &h.entries {
        out.extend_from_slice(&k.to_le_bytes());
        value(out, v);
    }
}

/// Exact consumption: every record parser ends with this (§6's bar).
pub(crate) fn done(c: &Cur) -> Result<(), UiDatError> {
    if c.left() != 0 {
        return Err(UiDatError::Trailing(c.left()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cur(b: &[u8]) -> Cur<'_> {
        Cur { b, off: 0 }
    }

    #[test]
    fn cu32_three_forms_round_trip() {
        // §3.1.1 boundary values, both directions.
        for (v, bytes) in [
            (0u32, vec![0x00]),
            (0x7F, vec![0x7F]),
            (0x80, vec![0x80, 0x80]),
            (0x3FFF, vec![0xBF, 0xFF]),
            // long form: 2 BE tag bytes + LE u16
            (0x4000, vec![0xC0, 0x00, 0x00, 0x40]),
            (0x3FFF_FFFF, vec![0xFF, 0xFF, 0xFF, 0xFF]),
            (0x0102_0304, vec![0xC1, 0x02, 0x04, 0x03]),
        ] {
            let mut out = Vec::new();
            put_cu32(&mut out, v);
            assert_eq!(out, bytes, "encode 0x{v:X}");
            let mut c = cur(&bytes);
            assert_eq!(cu32(&mut c).unwrap(), v, "decode 0x{v:X}");
            assert_eq!(c.left(), 0);
        }
    }

    #[test]
    fn bool8_validated() {
        assert!(bool8(&mut cur(&[2])).is_err());
        assert!(!bool8(&mut cur(&[0])).unwrap());
        assert!(bool8(&mut cur(&[1])).unwrap());
    }

    #[test]
    fn ihash_rejects_bucket_index_past_table() {
        // §3.1.3: 23-entry prime table; index 23 is a RaiseError.
        let r = parse_ihash(&mut cur(&[23, 0]), |_, _| Ok(()));
        assert!(matches!(r, Err(UiDatError::BadBucketIndex(23))));
    }
}

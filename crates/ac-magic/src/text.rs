//! The obfuscated text layer — `specs/dat/spell.md` §3.8 steps 1 and 2.
//!
//! Every `_name`, `_desc` and `_text` in both magic DAT records is stored with
//! each byte's nibbles exchanged, and the formula key is a hash of two of those
//! strings *after* un-swapping. The two failures a reader gets for free by
//! skipping this module — mojibake, and a formula that decrypts to nothing —
//! look unrelated, which is exactly why they are in one place here.

/// §3.8 step 1: `b = (b >> 4) | (b << 4)`, the transform `CSpellBase::InqName`
/// and `InqDescription` run over the stored bytes before returning them.
/// Self-inverse.
///
/// The stored bytes are what the client keeps in memory; the display text is
/// only ever produced by this call, so the raw member is *never* the text.
pub fn unswap_into(stored: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.extend(stored.iter().map(|b| b.rotate_left(4)));
}

/// §3.8 step 1, allocating. `stored` is the on-disk string as `ac-dat` keeps
/// it; one trailing NUL is dropped first, reproducing the client's `UnPack`
/// (which appends its own NUL and then drops a duplicate) — the swap runs over
/// `m_len - 1` characters, i.e. exactly the content.
pub fn unswap(stored: &[u8]) -> Vec<u8> {
    let content = strip_one_nul(stored);
    let mut out = Vec::with_capacity(content.len());
    unswap_into(content, &mut out);
    out
}

/// The client's `PStringBase::UnPack` NUL rule (§3.2): the packed bytes get a
/// NUL appended and then one dropped if they already ended in one. No retail
/// spell or component string exercises it.
pub fn strip_one_nul(stored: &[u8]) -> &[u8] {
    match stored.last() {
        Some(0) => &stored[..stored.len() - 1],
        _ => stored,
    }
}

/// §3.8 step 1, then the CP-1252 widening every 8-bit DAT string takes
/// (`dat/stringtable.md` §3.6, item TX2): un-swap FIRST, then decode. Eleven spell
/// strings carry `0x92` ’ / `0x96` – (3810 *Asheron’s Benediction*, 3452's
/// *80 – 200*); a UTF-8 decode lost them.
pub fn text(stored: &[u8]) -> String {
    ac_types::cp1252::decode(&unswap(stored)).into_owned()
}

/// §3.8 step 2: `AC1Legacy::PStringBase<char>::compute_hash`, over **signed**
/// chars.
///
/// The sign is load-bearing, not pedantic. Nibble-swapping maps every lowercase
/// letter (`0x61`..`0x7A`) into `0x16`..`0xA7`, so roughly half the bytes this
/// sees are negative; an unsigned accumulator produces a different key for most
/// spells and resolves essentially none of them.
///
/// `0xFFFFFFFF` is the client's "not computed yet" sentinel, so a hash that
/// lands on it is reported as `0xFFFFFFFE` instead.
pub fn compute_hash(s: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in s {
        if b == 0 {
            break; // the client hashes a C string: it stops at the first NUL
        }
        h = h.wrapping_mul(16).wrapping_add((b as i8) as i32 as u32);
        if h & 0xF000_0000 != 0 {
            h = (((h & 0xF000_0000) >> 24) ^ h) & 0x0FFF_FFFF;
        }
    }
    if h == 0xFFFF_FFFF {
        0xFFFF_FFFE
    } else {
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.8: the pinned worked example's name and description, stored swapped.
    fn swap(s: &str) -> Vec<u8> {
        s.bytes().map(|b| b.rotate_left(4)).collect()
    }

    #[test]
    fn unswap_is_self_inverse_and_decodes_the_pinned_name() {
        let stored = swap("Strength Other I");
        assert_eq!(stored[0], 0x35, "'S' 0x53 is stored as 0x35 (§3.2)");
        assert_eq!(text(&stored), "Strength Other I");
        assert_eq!(unswap(&unswap(&stored)), stored);
    }

    #[test]
    fn unswap_drops_the_clients_one_trailing_nul() {
        let mut stored = swap("Ab");
        stored.push(0);
        assert_eq!(text(&stored), "Ab");
    }

    /// The signed accumulator is the whole difference between a key that works
    /// and one that resolves nothing — pin it against an unsigned twin.
    #[test]
    fn compute_hash_adds_a_signed_char() {
        fn unsigned_hash(s: &[u8]) -> u32 {
            let mut h: u32 = 0;
            for &b in s {
                h = h.wrapping_mul(16).wrapping_add(u32::from(b));
                if h & 0xF000_0000 != 0 {
                    h = (((h & 0xF000_0000) >> 24) ^ h) & 0x0FFF_FFFF;
                }
            }
            h
        }
        // A byte the swap actually produces from a lowercase letter, and which
        // is negative as a signed char.
        let s = [0xA7u8, 0x16];
        assert_ne!(compute_hash(&s), unsigned_hash(&s));
        // ASCII-only input cannot tell the two apart, which is why a test on
        // readable text would have missed this.
        assert_eq!(compute_hash(b"abc"), unsigned_hash(b"abc"));
    }

    #[test]
    fn compute_hash_stops_at_a_nul_and_dodges_the_sentinel() {
        assert_eq!(compute_hash(b"ab\0cd"), compute_hash(b"ab"));
        assert_eq!(compute_hash(b""), 0);
        // The folding step keeps the accumulator under 0x10000000, so the
        // sentinel is unreachable from a non-empty string; the guard is the
        // client's and is reproduced, not relied on.
        assert!(compute_hash(b"a long spell description") < 0x1000_0000);
    }
}

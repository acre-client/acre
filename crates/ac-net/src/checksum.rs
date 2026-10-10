//! The transport checksum kernel — `specs/net/transport.md` §3.6.
//!
//! `CalcChecksum32` is a length-seeded 32-bit word-sum. It is **not additive across
//! arbitrary splits** (§4): the `len << 16` seed and the trailing-byte placement depend
//! on each segment's own length, so every optional header and every fragment
//! header/data must be checksummed as its own segment. The whole-packet composition
//! lives on `frame::Packet`; this module owns only the kernel and the header's
//! checksum-of-self.

/// The constant written over the header's own checksum slot (offset 8) before the
/// header checksums a copy of itself (§3.6).
pub const CHECKSUM_MAGIC: u32 = 0xBADD_70DD;

/// `PortalChecksum::CalcChecksum32`: `len << 16`, plus each aligned little-endian
/// 4-byte word, plus at most 3 trailing bytes packed high-byte-first
/// (`byte << (3 − k) · 8`), all mod 2³².
pub fn calc_checksum32(buf: &[u8]) -> u32 {
    let mut sum = (buf.len() as u32) << 16;
    let mut chunks = buf.chunks_exact(4);
    for w in &mut chunks {
        sum = sum.wrapping_add(u32::from_le_bytes(w.try_into().expect("chunks_exact(4)")));
    }
    let mut tail = 0u32;
    for (k, &b) in chunks.remainder().iter().enumerate() {
        tail = tail.wrapping_add((b as u32) << ((3 - k) * 8));
    }
    sum.wrapping_add(tail)
}

/// Checksum of a 20-byte `ProtoHeader` with its checksum slot replaced by
/// [`CHECKSUM_MAGIC`] — never the real `checksum_` (§4).
pub fn header_checksum(header: &[u8; 20]) -> u32 {
    let mut copy = *header;
    copy[8..12].copy_from_slice(&CHECKSUM_MAGIC.to_le_bytes());
    calc_checksum32(&copy)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §7 hand-walk: the 2017-1-29 LoginRequest header.
    const LOGIN_HEADER: [u8; 20] = [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0xad, 0x5f, 0x5f, 0xf9, 0x00, 0x00, 0x00,
        0x00, 0x22, 0x01, 0x00, 0x00,
    ];

    /// §6 hand-walk (crypto.md): the first client→server sequenced packet's header.
    const FLOW_PACKET_HEADER: [u8; 20] = [
        0x02, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x08, 0x8a, 0x2b, 0x57, 0x94, 0x01, 0x00, 0x03,
        0x00, 0x06, 0x00, 0x11, 0x00,
    ];

    #[test]
    fn login_header_checksums_itself_with_the_magic() {
        // transport.md §7: CalcChecksum32(header w/ 0xBADD70DD) = 0xBAF271FF.
        assert_eq!(header_checksum(&LOGIN_HEADER), 0xBAF2_71FF);
    }

    #[test]
    fn flow_packet_header_checksum_matches_crypto_handwalk() {
        // crypto.md §6: ChecksumHeader(0xBADD70DD) = 0xC30570E8.
        assert_eq!(header_checksum(&FLOW_PACKET_HEADER), 0xC305_70E8);
    }

    #[test]
    fn six_byte_flow_struct_exercises_the_tail_path() {
        // crypto.md §6: the hand-walk packet's 6-byte Flow header checksums to
        // 0x03064781 — two trailing bytes, high-byte-first. The spec gives the sum but
        // not the six bytes; these are the wire bytes of that packet
        // (cap:pkt_2017-1-29, CFlowStruct{cbDataRecvd 0x4781, interval 3}).
        assert_eq!(
            calc_checksum32(&[0x81, 0x47, 0x00, 0x00, 0x03, 0x00]),
            0x0306_4781
        );
    }

    #[test]
    fn kernel_is_not_additive_across_splits() {
        // transport.md §4: concatenating segments and checksumming once differs from
        // summing per-segment checksums.
        let a = [0x78, 0x01, 0x00, 0x00, 0x02, 0x00];
        let b = [0x11, 0x22, 0x33];
        let joined: Vec<u8> = a.iter().chain(&b).copied().collect();
        assert_ne!(
            calc_checksum32(&joined),
            calc_checksum32(&a).wrapping_add(calc_checksum32(&b))
        );
    }

    #[test]
    fn empty_segment_is_just_the_length_seed() {
        assert_eq!(calc_checksum32(&[]), 0);
        assert_eq!(calc_checksum32(&[0xFF]), (1 << 16) + (0xFF << 24));
    }
}

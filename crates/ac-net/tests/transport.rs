//! Synthetic-packet tests for framing, checksum composition, sequencing, and
//! ack/retransmit — the malformed / out-of-order / duplicate cases the real captures
//! can't exercise deliberately. Wire-level ground truth (243,343 real datagrams,
//! byte-identical re-encode, checksum reproduction) lives in the `net-frame` /
//! `net-crc` parity checks; these tests pin the state machines and the error paths
//! against the spec's rules.

use ac_net::frame::{
    flags, BlobFragHeader, Fragment, FrameError, OptionalHeader, Packet, ProtoHeader,
};
use ac_net::seq::{RecvDisposition, RecvState, SendState, SentRecord, NAK_SET_CAP};
use ac_net::{KeySchedule, PROTO_HEADER_SIZE};

/// crypto.md §6 hand-walk seed (client→server, recID 13).
const SEED: u32 = 0x2799_FAF0;

fn header(seq_id: u32, flags: u32) -> ProtoHeader {
    ProtoHeader {
        seq_id,
        flags,
        checksum: 0,
        rec_id: 24,
        interval: 4,
        datalen: 0,
        iteration: 31,
    }
}

fn frag(blob_id: u64, num_frags: u16, blob_num: u16, data: &[u8]) -> Fragment {
    Fragment {
        header: BlobFragHeader {
            blob_id,
            num_frags,
            blob_frag_size: (16 + data.len()) as u16,
            blob_num,
            queue_id: 5,
        },
        data: data.to_vec(),
    }
}

/// A sealed synthetic data packet shaped like the crypto.md §6 hand-walk packet:
/// Flow header + one 4-byte fragment, sequenced and encrypted.
fn sealed_data_packet(seq_id: u32, key: u32) -> Packet {
    let mut p = Packet {
        header: header(seq_id, flags::ENCRYPTED_CHECKSUM),
        optional: Vec::new(),
        fragments: Vec::new(),
    };
    p.add_optional(OptionalHeader::Flow {
        bytes_received: 376,
        interval: 2,
    });
    p.add_fragment(frag(0x0011_2233_4455_6677, 1, 0, &[0xDE, 0xAD, 0xBE, 0xEF]));
    p.seal(Some(key));
    p
}

// ---- framing round-trips -------------------------------------------------------

#[test]
fn transport_handwalk_packet_frames_and_reencodes() {
    // transport.md §7, second hand-walk: header fields + Flow(6) + frag(16+4) = 26.
    let p = sealed_data_packet(3, 0x1234_5678);
    assert_eq!(p.header.datalen, 26);
    let bytes = p.encode();
    assert_eq!(bytes.len(), PROTO_HEADER_SIZE + 26);
    let back = Packet::parse(&bytes).expect("frames");
    assert_eq!(back, p);
    assert_eq!(back.encode(), bytes);
}

#[test]
fn control_packet_with_acks_and_naks_roundtrips_unencrypted() {
    let mut p = Packet {
        header: header(0, 0),
        optional: Vec::new(),
        fragments: Vec::new(),
    };
    // Insert out of mask order; add_optional must keep ascending order (§3.4).
    p.add_optional(OptionalHeader::AckSequence(41));
    p.add_optional(OptionalHeader::RequestRetransmit(vec![7, 9, 12]));
    assert_eq!(p.optional[0].mask(), flags::REQUEST_RETRANSMIT);
    p.seal(None);
    assert_eq!(p.header.datalen, 4 + (4 + 12));

    let bytes = p.encode();
    let back = Packet::parse(&bytes).expect("frames");
    assert_eq!(back, p);
    // Unsequenced ⇒ the whole checksum reproduces from the bytes (§3.6).
    assert_eq!(back.checksum_plain(), back.header.checksum);
}

#[test]
fn sealed_encrypted_checksum_decodes_with_the_same_key() {
    let key = KeySchedule::new(SEED).key_for(2).unwrap();
    let p = sealed_data_packet(2, key);
    let back = Packet::parse(&p.encode()).expect("frames");
    // The receiver's schedule (same seed, same position) validates the checksum...
    let mut recv = KeySchedule::new(SEED);
    let k = recv.key_for(back.header.seq_id).unwrap();
    assert_eq!(back.checksum_with_key(k), back.header.checksum);
    // ...and the clear composition does not (the fragment-sum really is XORed).
    assert_ne!(back.checksum_plain(), back.header.checksum);
}

#[test]
fn multiple_fragments_tile_exactly() {
    let mut p = Packet {
        header: header(9, flags::ENCRYPTED_CHECKSUM),
        optional: Vec::new(),
        fragments: Vec::new(),
    };
    p.add_fragment(frag(1, 3, 0, &[1, 2, 3]));
    p.add_fragment(frag(1, 3, 1, &[4]));
    p.add_fragment(frag(2, 1, 0, &[5, 6]));
    p.seal(Some(0xABCD));
    let back = Packet::parse(&p.encode()).expect("frames");
    assert_eq!(back.fragments.len(), 3);
    assert_eq!(back, p);
}

// ---- malformed datagrams -------------------------------------------------------

#[test]
fn short_datagram_is_truncated() {
    assert!(matches!(
        Packet::parse(&[0u8; 19]),
        Err(FrameError::Truncated { need: 20, .. })
    ));
}

#[test]
fn datalen_must_equal_payload() {
    let mut p = sealed_data_packet(3, 1);
    p.header.datalen += 1; // lie without changing the payload
    assert!(matches!(
        Packet::parse(&p.encode()),
        Err(FrameError::DatalenMismatch { .. })
    ));
}

#[test]
fn unknown_low_flag_bits_are_rejected() {
    let mut p = Packet {
        header: header(0, 0x08),
        optional: vec![],
        fragments: vec![],
    };
    p.seal(None);
    assert_eq!(
        Packet::parse(&p.encode()),
        Err(FrameError::UnknownControlBits(0x08))
    );
}

#[test]
fn encrypted_unsequenced_is_rejected() {
    // seqID 0 must never carry flag 0x02 (§3.3; ProcessPacket rejects).
    let mut p = Packet {
        header: header(0, flags::ENCRYPTED_CHECKSUM),
        optional: vec![],
        fragments: vec![],
    };
    p.seal(None);
    assert_eq!(
        Packet::parse(&p.encode()),
        Err(FrameError::EncryptedUnsequenced)
    );
}

#[test]
fn handshake_optional_header_is_unframable_not_guessed() {
    // A 2.3 bit (LoginRequest 0x10000) has unknown size: the parser must stop, not
    // guess where fragments begin (§3.3).
    let h = header(0, 0x0001_0000);
    let mut bytes = h.encode().to_vec();
    bytes.extend_from_slice(&[0u8; 8]);
    bytes[0x10..0x12].copy_from_slice(&8u16.to_le_bytes()); // datalen
    assert_eq!(
        Packet::parse(&bytes),
        Err(FrameError::UnknownOptionalHeader { mask: 0x0001_0000 })
    );
}

#[test]
fn bad_fragment_headers_are_rejected() {
    let build = |mutate: fn(&mut Fragment)| {
        let mut p = Packet {
            header: header(3, flags::ENCRYPTED_CHECKSUM),
            optional: vec![],
            fragments: vec![],
        };
        p.add_fragment(frag(1, 2, 0, &[1]));
        mutate(&mut p.fragments[0]);
        p.seal(Some(1));
        Packet::parse(&p.encode())
    };

    // blobFragSize < 17
    assert_eq!(
        build(|f| {
            f.header.blob_frag_size = 16;
            f.data.clear();
        }),
        Err(FrameError::BadFragSize(16))
    );
    // numFrags 0
    assert_eq!(
        build(|f| f.header.num_frags = 0),
        Err(FrameError::BadFragCount)
    );
    // blobNum >= numFrags
    assert_eq!(
        build(|f| f.header.blob_num = 2),
        Err(FrameError::BadFragIndex {
            blob_num: 2,
            num_frags: 2
        })
    );
}

#[test]
fn slack_and_missing_fragments_are_rejected() {
    // Payload bytes with no BlobFragments flag → slack.
    let mut p = Packet {
        header: header(0, 0),
        optional: vec![],
        fragments: vec![],
    };
    p.seal(None);
    let mut bytes = p.encode();
    bytes.push(0xAA);
    bytes[0x10..0x12].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(
        Packet::parse(&bytes),
        Err(FrameError::TrailingBytes { count: 1 })
    );

    // BlobFragments flag with an empty payload → the bit lies (set iff ≥ 1 frag).
    let mut p = Packet {
        header: header(3, flags::ENCRYPTED_CHECKSUM | flags::BLOB_FRAGMENTS),
        optional: vec![],
        fragments: vec![],
    };
    p.seal(Some(1));
    assert_eq!(
        Packet::parse(&p.encode()),
        Err(FrameError::MissingFragments)
    );
}

#[test]
fn truncated_optional_header_is_rejected() {
    // A NAK header whose count promises more ids than the payload holds.
    let h = header(0, flags::REQUEST_RETRANSMIT);
    let mut bytes = h.encode().to_vec();
    bytes.extend_from_slice(&3u32.to_le_bytes()); // count 3, but no ids follow
    bytes[0x10..0x12].copy_from_slice(&4u16.to_le_bytes());
    assert!(matches!(
        Packet::parse(&bytes),
        Err(FrameError::Truncated { need: 12, have: 0 })
    ));
}

// ---- receive sequencing --------------------------------------------------------

#[test]
fn in_order_delivery_has_no_gaps() {
    let mut rs = RecvState::new();
    assert_eq!(rs.accept(2), RecvDisposition::New { gap: vec![] });
    assert_eq!(rs.accept(3), RecvDisposition::New { gap: vec![] });
    assert_eq!(rs.highest(), 3);
    assert!(rs.pending_naks().is_empty());
}

#[test]
fn seq_zero_is_unsequenced() {
    let mut rs = RecvState::new();
    assert_eq!(rs.accept(0), RecvDisposition::Unsequenced);
    assert_eq!(rs.highest(), 1);
}

#[test]
fn gaps_are_nakked_then_cleared_by_retransmit() {
    let mut rs = RecvState::new();
    assert_eq!(rs.accept(2), RecvDisposition::New { gap: vec![] });
    // 3 and 4 lost; 5 arrives.
    assert_eq!(rs.accept(5), RecvDisposition::New { gap: vec![3, 4] });
    assert_eq!(rs.pending_naks(), vec![3, 4]);
    // The resend of 3 is owed; a second copy of it is a plain duplicate.
    assert_eq!(rs.accept(3), RecvDisposition::Retransmit);
    assert_eq!(rs.accept(3), RecvDisposition::Duplicate);
    assert_eq!(rs.pending_naks(), vec![4]);
    // An EmptyAck for 4 stops the asking without delivery.
    rs.on_reject_retransmit(&[4]);
    assert!(rs.pending_naks().is_empty());
}

#[test]
fn duplicates_below_highest_are_dropped() {
    let mut rs = RecvState::new();
    rs.accept(2);
    rs.accept(3);
    assert_eq!(rs.accept(2), RecvDisposition::Duplicate);
    assert_eq!(rs.accept(3), RecvDisposition::Duplicate);
}

#[test]
fn window_sanity_rejects_far_ahead() {
    let mut rs = RecvState::new();
    rs.accept(2);
    // 2 + 0x7FFF is the last acceptable id; one past it is rejected (§3.7).
    assert_eq!(rs.accept(2 + 0x8000), RecvDisposition::TooFarAhead);
    assert!(matches!(rs.accept(2 + 0x7FFF), RecvDisposition::New { .. }));
}

#[test]
fn nak_set_cap_rejects_new_gaps() {
    let mut rs = RecvState::new();
    // Fill past the cap in window-sized hops (each hop NAKs 0x7FFE ids).
    let mut seq = 1u32;
    while rs.nak_count() <= NAK_SET_CAP {
        seq += 0x7FFF;
        assert!(matches!(rs.accept(seq), RecvDisposition::New { .. }));
    }
    assert_eq!(rs.accept(seq + 0x7FFF), RecvDisposition::NakSetFull);
}

#[test]
fn recv_wraparound_skips_zero() {
    // A mature receiver crossing the wrap boundary: the gap walk must never emit the
    // reserved id 0 but must include 1 (§3.7).
    let mut rs = RecvState::with_highest(u32::MAX - 2);
    let d = rs.accept(5);
    let RecvDisposition::New { gap } = d else {
        panic!("expected New across the wrap, got {d:?}");
    };
    assert_eq!(gap, vec![u32::MAX - 1, u32::MAX, 1, 2, 3, 4]);
    assert_eq!(rs.highest(), 5);
    // And a resend of a pre-wrap id is still recognised as owed.
    assert_eq!(rs.accept(u32::MAX), RecvDisposition::Retransmit);
}

// ---- send sequencing and retransmit --------------------------------------------

#[test]
fn assign_pre_increments_from_one() {
    let mut ss = SendState::new();
    assert_eq!(ss.assign(), 2); // first sequenced packet is seqID 2 (§3.7)
    assert_eq!(ss.assign(), 3);
}

#[test]
fn seq_increment_skips_zero_on_wraparound() {
    // 0 is reserved for unsequenced packets; a wrapped counter is bumped to 1 (§3.7).
    assert_eq!(ac_net::seq::next_seq_id(u32::MAX), 1);
    assert_eq!(ac_net::seq::next_seq_id(1), 2);
}

#[test]
fn nak_answer_resends_stored_and_rejects_missing() {
    let mut ss = SendState::new();
    let seq = ss.assign();
    let key = 0x5555_AAAA;
    let p = sealed_data_packet(seq, key);
    let original = p.encode();
    ss.record(SentRecord { packet: p, key });

    let answer = ss.on_request_retransmit(&[seq, seq + 1]);
    assert_eq!(answer.reject, vec![seq + 1]);
    assert_eq!(answer.resend.len(), 1);
    let re = &answer.resend[0];
    // The resend is flagged Retransmission|EncryptedChecksum (§3.8) and re-sealed
    // with the *stored* key — same fragment-sum XOR, different header checksum.
    assert_eq!(
        re.header.flags & (flags::RETRANSMISSION | flags::ENCRYPTED_CHECKSUM),
        flags::RETRANSMISSION | flags::ENCRYPTED_CHECKSUM
    );
    assert_eq!(re.checksum_with_key(key), re.header.checksum);
    assert_ne!(re.encode(), original); // the flags byte changed...
    let back = Packet::parse(&re.encode()).expect("resend frames");
    assert_eq!(back.fragments, Packet::parse(&original).unwrap().fragments); // ...the content didn't
}

#[test]
fn ack_sequence_flushes_the_store() {
    let mut ss = SendState::new();
    for _ in 0..4 {
        let seq = ss.assign();
        let key = seq; // arbitrary distinct keys
        ss.record(SentRecord {
            packet: sealed_data_packet(seq, key),
            key,
        });
    }
    assert_eq!(ss.stored_count(), 4);
    ss.on_ack_sequence(3); // everything through 3 is flushable (§3.8)
    assert_eq!(ss.stored_count(), 2);
    let answer = ss.on_request_retransmit(&[2, 3, 4, 5]);
    assert_eq!(answer.reject, vec![2, 3]);
    assert_eq!(answer.resend.len(), 2);
}

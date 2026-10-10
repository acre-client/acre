//! The outbound encrypted/reliable channel — `fragments.md` §3.1 + §3.7.1–§3.7.3,
//! `transport.md` §3.7–§3.8, `crypto.md` §3.6 (the SEND direction).
//!
//! A reliable client→server message is: a fresh `blobID` composed from the two
//! process-global lock-step counters ([`BlobIdAllocator`], §3.7.1), the payload cut
//! into 448-byte fragments ([`fragmentize`], §3.1 — the exact inverse of
//! [`crate::frag::Reassembler`]), the fragments packetized onto sequenced packets
//! (`seqID_` pre-incremented, flag 0x02) whose checksum fragment-sum is XOR-encrypted
//! with the next positional keystream word, and every fragment-bearing packet retained
//! for NAK-driven verbatim retransmission ([`SendChannel`], §3.7.2–§3.7.3).
//!
//! Packing policy, stated honestly: the specs pin the fragment rule, the `blobID`
//! rule, the per-packet sequencing/encryption, and the retransmit machinery — but
//! **not** how the retail client coalesces fragments into packets (retail traffic
//! shows 1–19 fragments per packet; the policy itself is unspecced). This channel
//! sends **one fragment per packet**, which is always-valid wire behaviour: every
//! packet is independently well-formed, and the receiver's slot-indexed reassembly is
//! indifferent to the grouping. No parity claim rests on packing.
//!
//! No sockets, no timers (this crate owns wire mechanics only): the connection pump
//! decides when to transmit, when to answer NAKs, and what `interval_` to stamp.

use crate::crypto::KeySchedule;
use crate::frag::FRAG_DATA_MAX;
use crate::frame::{
    flags, BlobFragHeader, Fragment, OptionalHeader, Packet, ProtoHeader, FRAG_HEADER_SIZE,
};
use crate::seq::{RetransmitAnswer, SendState, SentRecord};

/// The §3.7.1 logon/database band: queues whose blobs carry type byte `0x23`
/// (ordering type 3 + band bit 61); everything else carries `0x03`.
pub fn band_type_byte(queue_id: u16) -> u8 {
    if matches!(queue_id, 4 | 5 | 8) {
        0x23
    } else {
        0x03
    }
}

/// Compose an outbound reliable `blobID` (`NetBlobIDUtils::MakeNetBlobID`, §3.7.1):
/// `(typeByte << 56) | (seed << 48) | (stamp << 32) | counter`, with the type byte
/// selected by the queue band.
pub fn compose_blob_id(queue_id: u16, seed: u8, stamp: u16, counter: u32) -> u64 {
    ((band_type_byte(queue_id) as u64) << 56)
        | ((seed as u64) << 48)
        | ((stamp as u64) << 32)
        | counter as u64
}

/// The two process-global send counters (§3.7.1–§3.7.2): `Proto_UI::m_UnorderedStamp`
/// (16-bit, bits 32–47) and `PacketController::m_curNonEphemeralID`'s low dword
/// (32-bit, bits 0–31), each post-incremented by 1 per reliable blob — in lock-step.
/// The 8-bit seed (bits 48–55) is process-constant and preserved across `+1`
/// (`NextNonEphemeralSequenceID` keeps bits 48–55).
///
/// Initial values: every captured session's first reliable blob is stamp 1 /
/// counter 1 (fragments.md §6B/§7 hand-walk), so a fresh allocator starts there.
/// The seed is `0x00` in every captured session; where `MakeInitialSequenceID`'s
/// seed would otherwise come from is an open question (§5) — `0x00` reproduces all
/// 41,877 captured blobIDs.
pub struct BlobIdAllocator {
    seed: u8,
    stamp: u16,
    counter: u32,
}

impl BlobIdAllocator {
    pub fn new() -> BlobIdAllocator {
        BlobIdAllocator {
            seed: 0,
            stamp: 1,
            counter: 1,
        }
    }

    /// An allocator mid-run (for tests and continuation).
    pub fn with_state(seed: u8, stamp: u16, counter: u32) -> BlobIdAllocator {
        BlobIdAllocator {
            seed,
            stamp,
            counter,
        }
    }

    /// Assign the next reliable `blobID` for a blob on `queue_id`
    /// (`Proto_UI::SendBlob`): compose from the current state, then post-increment
    /// the stamp and the counter together (§3.7.2).
    pub fn next(&mut self, queue_id: u16) -> u64 {
        let id = compose_blob_id(queue_id, self.seed, self.stamp, self.counter);
        self.stamp = self.stamp.wrapping_add(1);
        self.counter = self.counter.wrapping_add(1);
        id
    }
}

impl Default for BlobIdAllocator {
    fn default() -> Self {
        BlobIdAllocator::new()
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SendError {
    /// `blobFragSize` must be ≥ 17 (`fragments.md` §3.2) — a zero-byte blob has no
    /// valid fragment encoding.
    #[error("cannot fragmentize an empty blob (blobFragSize >= 17)")]
    EmptyBlob,
    /// `numFrags` is a u16; a blob larger than `448 · 65535` bytes cannot be framed.
    #[error("blob of {len} bytes needs more than 65535 fragments")]
    TooLarge { len: usize },
}

/// Cut a blob into its fragments (`NetBlob::Fragmentize`, §3.1): 448-byte chunks,
/// `numFrags = ceil(len/448)`, every fragment repeating the blob's `blobID`,
/// `numFrags`, and `queueID`; `blobNum` is the 0-based index and
/// `blobFragSize = chunk + 16`. All fragments but the last carry exactly 448 data
/// bytes; the last carries 1..=448. The exact inverse of
/// [`crate::frag::Reassembler`]'s slot placement.
pub fn fragmentize(blob_id: u64, queue_id: u16, data: &[u8]) -> Result<Vec<Fragment>, SendError> {
    if data.is_empty() {
        return Err(SendError::EmptyBlob);
    }
    let num_frags = data.len().div_ceil(FRAG_DATA_MAX);
    if num_frags > u16::MAX as usize {
        return Err(SendError::TooLarge { len: data.len() });
    }
    let mut out = Vec::with_capacity(num_frags);
    for (i, chunk) in data.chunks(FRAG_DATA_MAX).enumerate() {
        out.push(Fragment {
            header: BlobFragHeader {
                blob_id,
                num_frags: num_frags as u16,
                blob_frag_size: (chunk.len() + FRAG_HEADER_SIZE) as u16,
                blob_num: i as u16,
                queue_id,
            },
            data: chunk.to_vec(),
        });
    }
    Ok(out)
}

/// The send half of one connection's encrypted/reliable channel: `blobID`
/// assignment, fragmentation, sequenced packetization with checksum encryption,
/// the sent-packet store, and the NAK/ack answers.
///
/// The [`BlobIdAllocator`] is **process-global** in retail (§3.7.2) — one client
/// run shares one stamp/counter pair across the login and world connections — so
/// it is *not* owned here: the caller passes it into [`SendChannel::send_blob`]
/// and may share one allocator across channels. The `seqID_` space and keystream
/// are per-connection and live here.
pub struct SendChannel {
    seq: SendState,
    /// The outgoing keystream (`cryptoOutgoing_`, seeded from the ConnectRequest's
    /// `IncomingSeed` — the crossed mapping, crypto.md §3.1).
    keys: KeySchedule,
    /// `recID_` for outgoing packets (the ConnectRequest's `NetID`).
    pub rec_id: u16,
    /// Connection generation (`iteration_`).
    pub iteration: u16,
    /// Current flow-control interval id to stamp on packets.
    pub interval: u16,
}

impl SendChannel {
    /// `incoming_seed` is the ConnectRequest's `IncomingSeed` field — the seed of
    /// the client→server keystream (crypto.md §3.2/§4).
    pub fn new(incoming_seed: u32, rec_id: u16, iteration: u16) -> SendChannel {
        SendChannel {
            seq: SendState::new(),
            keys: KeySchedule::new(incoming_seed),
            rec_id,
            iteration,
            interval: 0,
        }
    }

    /// Send one reliable blob: assign its `blobID` from `ids`, fragmentize, and
    /// packetize — each fragment on its own sequenced packet (flag 0x02 | 0x04),
    /// sealed with the next positional keystream word and retained for retransmit.
    /// Returns the sealed packets, ready to `encode()` onto the socket.
    pub fn send_blob(
        &mut self,
        ids: &mut BlobIdAllocator,
        queue_id: u16,
        data: &[u8],
    ) -> Result<Vec<Packet>, SendError> {
        self.send_blob_riding(ids, queue_id, data, Vec::new())
    }

    /// [`SendChannel::send_blob`], with `riders` — optional headers queued and held on
    /// this connection (`session.md` §3.2's periodic-sends table) — added to the FIRST
    /// packet built, in ascending mask order, before it is sealed.
    pub fn send_blob_riding(
        &mut self,
        ids: &mut BlobIdAllocator,
        queue_id: u16,
        data: &[u8],
        riders: Vec<OptionalHeader>,
    ) -> Result<Vec<Packet>, SendError> {
        let blob_id = ids.next(queue_id);
        let frags = fragmentize(blob_id, queue_id, data)?;
        let mut out = Vec::with_capacity(frags.len());
        let mut riders = Some(riders);
        for frag in frags {
            let seq_id = self.seq.assign();
            let mut p = Packet {
                header: ProtoHeader {
                    seq_id,
                    flags: flags::ENCRYPTED_CHECKSUM,
                    checksum: 0,
                    rec_id: self.rec_id,
                    interval: self.interval,
                    datalen: 0,
                    iteration: self.iteration,
                },
                optional: Vec::new(),
                fragments: Vec::new(),
            };
            p.add_fragment(frag);
            for oh in riders.take().into_iter().flatten() {
                p.add_optional(oh);
            }
            let key = self
                .keys
                .key_for(seq_id)
                .expect("send keystream: assigned seqIDs always draw a key");
            p.seal(Some(key));
            self.seq.record(SentRecord {
                packet: p.clone(),
                key,
            });
            out.push(p);
        }
        Ok(out)
    }

    /// A packet of optional headers only, **sequenced** (`session.md` §3.2: a queued
    /// header whose `m_Flags` bit 1 is clear sequences its packet): the next `seqID_`,
    /// [`flags::ENCRYPTED_CHECKSUM`], sealed with that id's keystream word and retained
    /// for retransmit like a fragment packet.
    pub fn send_headers_sequenced(&mut self, headers: Vec<OptionalHeader>) -> Packet {
        let seq_id = self.seq.assign();
        let mut p = self.header_packet(seq_id, flags::ENCRYPTED_CHECKSUM, headers);
        let key = self
            .keys
            .key_for(seq_id)
            .expect("send keystream: assigned seqIDs always draw a key");
        p.seal(Some(key));
        // [DERIVED — `net/session.md` §3.2 (item NG5): a sequenced header-only packet is kept for
        // retransmit like a fragment packet; the spec states only its `seqID_` and checksum.]
        self.seq.record(SentRecord {
            packet: p.clone(),
            key,
        });
        p
    }

    /// A packet of optional headers only, **unsequenced** (`session.md` §3.2: the
    /// AckSequence alone — `seqID_` = the last one sent, no 0x02, a plain checksum).
    pub fn send_headers_unsequenced(&mut self, headers: Vec<OptionalHeader>) -> Packet {
        let mut p = self.header_packet(self.seq.highest_sent(), 0, headers);
        p.seal(None);
        p
    }

    fn header_packet(&self, seq_id: u32, flags: u32, headers: Vec<OptionalHeader>) -> Packet {
        let mut p = Packet {
            header: ProtoHeader {
                seq_id,
                flags,
                checksum: 0,
                rec_id: self.rec_id,
                interval: self.interval,
                datalen: 0,
                iteration: self.iteration,
            },
            optional: Vec::new(),
            fragments: Vec::new(),
        };
        for oh in headers {
            p.add_optional(oh);
        }
        p
    }

    /// Inbound RequestRetransmit: verbatim resends from the store (same `seqID_`,
    /// same fragments, checksum re-encrypted with the **stored** key), and the ids
    /// that are gone become the RejectRetransmit list (§3.7.3, transport.md §3.8).
    pub fn on_request_retransmit(&mut self, ids: &[u32]) -> RetransmitAnswer {
        self.seq.on_request_retransmit(ids)
    }

    /// Inbound AckSequence: everything through `through` is flushable — prune the
    /// sent-packet store and release the keys of pruned ids (§3.7.3).
    pub fn on_ack_sequence(&mut self, through: u32) {
        self.seq.on_ack_sequence(through);
        self.keys.release_through(through);
    }

    /// Highest sequence id assigned so far.
    pub fn highest_sent(&self) -> u32 {
        self.seq.highest_sent()
    }

    /// Packets currently retained for retransmission.
    pub fn stored_count(&self) -> usize {
        self.seq.stored_count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frag::{AcceptOutcome, Reassembler};
    use crate::session::SessionPacket;

    // ---- fragmentize (§3.1) ----------------------------------------------------

    #[test]
    fn fragmentize_short_blob_is_one_fragment() {
        let frags = fragmentize(0x42, 3, &[1, 2, 3, 4]).unwrap();
        assert_eq!(frags.len(), 1);
        let h = frags[0].header;
        assert_eq!(
            (
                h.blob_id,
                h.num_frags,
                h.blob_frag_size,
                h.blob_num,
                h.queue_id
            ),
            (0x42, 1, 20, 0, 3)
        );
        assert_eq!(frags[0].data, vec![1, 2, 3, 4]);
    }

    #[test]
    fn fragmentize_1000_bytes_is_three_fragments() {
        let data: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let frags = fragmentize(7, 4, &data).unwrap();
        assert_eq!(frags.len(), 3);
        // Mid fragments carry exactly 448 data bytes (blobFragSize 0x1D0); the
        // last carries the remainder (1000 − 896 = 104).
        assert_eq!(frags[0].header.blob_frag_size, 0x1D0);
        assert_eq!(frags[1].header.blob_frag_size, 0x1D0);
        assert_eq!(frags[2].header.blob_frag_size, 104 + 16);
        for (i, f) in frags.iter().enumerate() {
            assert_eq!(f.header.blob_num, i as u16);
            assert_eq!(f.header.num_frags, 3);
            assert_eq!(f.header.queue_id, 4);
        }
        assert_eq!(frags[2].data[..], data[896..]);
    }

    #[test]
    fn fragmentize_exact_multiple_has_full_last_fragment() {
        let frags = fragmentize(1, 3, &[0xAB; 896]).unwrap();
        assert_eq!(frags.len(), 2);
        assert_eq!(frags[1].header.blob_frag_size, 0x1D0);
    }

    #[test]
    fn fragmentize_rejects_empty() {
        assert_eq!(fragmentize(1, 3, &[]), Err(SendError::EmptyBlob));
    }

    #[test]
    fn split_then_reassemble_out_of_order_round_trips() {
        let data: Vec<u8> = (0..1500u32).map(|i| (i * 7) as u8).collect();
        let frags = fragmentize(0x0300_0005_0000_0005, 3, &data).unwrap();
        assert!(frags.len() > 1, ">448 B must split");
        let mut r = Reassembler::new();
        let mut done = None;
        for f in frags.iter().rev() {
            if let AcceptOutcome::Completed(b) = r.accept(f).unwrap() {
                done = Some(b);
            }
        }
        let done = done.expect("completes");
        assert_eq!(done.data, data);
        assert_eq!(done.queue_id, 3);
    }

    // ---- blobID assignment (§3.7.1, the fragments.md §7 hand-walk) --------------

    #[test]
    fn allocator_reproduces_the_captured_outbound_run() {
        // fragments.md §7: the first eight client→server reliable blobIDs of
        // pkt_2017-1-28_1485671265 — q5, q5, q4, q4, then q3 onward; the band byte
        // flips 0x23→0x03 exactly at the logon/database→weenie transition.
        let mut ids = BlobIdAllocator::new();
        assert_eq!(ids.next(5), 0x2300_0001_0000_0001);
        assert_eq!(ids.next(5), 0x2300_0002_0000_0002);
        assert_eq!(ids.next(4), 0x2300_0003_0000_0003);
        assert_eq!(ids.next(4), 0x2300_0004_0000_0004);
        assert_eq!(ids.next(3), 0x0300_0005_0000_0005);
        assert_eq!(ids.next(3), 0x0300_0006_0000_0006);
    }

    #[test]
    fn allocator_wraps_stamp_and_counter_independently() {
        let mut ids = BlobIdAllocator::with_state(0, 0xFFFF, 0xFFFF_FFFF);
        assert_eq!(ids.next(3), 0x0300_FFFF_FFFF_FFFF);
        // Stamp wraps to 0, counter wraps to 0; the seed byte is preserved.
        assert_eq!(ids.next(3), 0x0300_0000_0000_0000);
        assert_eq!(ids.next(3), 0x0300_0001_0000_0001);
    }

    #[test]
    fn band_follows_the_queue() {
        assert_eq!(band_type_byte(2), 0x03);
        assert_eq!(band_type_byte(3), 0x03);
        assert_eq!(band_type_byte(4), 0x23);
        assert_eq!(band_type_byte(5), 0x23);
        assert_eq!(band_type_byte(8), 0x23);
        assert_eq!(band_type_byte(9), 0x03);
    }

    // ---- SendChannel: sequencing, encryption, store (§3.7.2) --------------------

    const SEED: u32 = 0x2799_FAF0; // the crypto.md §6 hand-walk seed

    #[test]
    fn first_packet_is_seqid_2_with_the_first_draw() {
        let mut ch = SendChannel::new(SEED, 24, 31);
        let mut ids = BlobIdAllocator::new();
        let pkts = ch.send_blob(&mut ids, 4, &[0xC8, 0xF7, 0, 0]).unwrap();
        assert_eq!(pkts.len(), 1);
        let p = &pkts[0];
        assert_eq!(p.header.seq_id, 2);
        assert_eq!(
            p.header.flags,
            flags::ENCRYPTED_CHECKSUM | flags::BLOB_FRAGMENTS
        );
        assert_eq!(p.header.rec_id, 24);
        // The checksum is the fragment-sum XORed with ISAAC draw #1 (crypto.md §6:
        // draw #1 of this seed is 0xD257FD23), plus the header self-checksum.
        let draw1 = crate::crypto::Isaac::new(SEED).next_word();
        assert_eq!(draw1, 0xD257_FD23);
        assert_eq!(p.header.checksum, p.checksum_with_key(draw1));
        assert_eq!(ch.stored_count(), 1);
    }

    #[test]
    fn multi_fragment_blob_consumes_consecutive_seqids_one_blob_id() {
        let mut ch = SendChannel::new(SEED, 1, 0);
        let mut ids = BlobIdAllocator::new();
        let pkts = ch.send_blob(&mut ids, 3, &[0x55; 1000]).unwrap();
        assert_eq!(pkts.len(), 3);
        let bid = pkts[0].fragments[0].header.blob_id;
        for (i, p) in pkts.iter().enumerate() {
            assert_eq!(p.header.seq_id, 2 + i as u32);
            assert_eq!(p.fragments.len(), 1);
            assert_eq!(p.fragments[0].header.blob_id, bid);
            assert_eq!(p.fragments[0].header.blob_num, i as u16);
        }
        // A second blob continues both the seqID space and the blob counters.
        let next = ch.send_blob(&mut ids, 3, &[1]).unwrap();
        assert_eq!(next[0].header.seq_id, 5);
        assert_eq!(next[0].fragments[0].header.blob_id, bid + 0x1_0000_0001);
    }

    #[test]
    fn packets_verify_on_the_session_parse_path_in_lockstep() {
        // End-to-end: everything the channel emits must verify against an
        // independent receiving KeySchedule built from the same seed.
        let mut ch = SendChannel::new(SEED, 24, 31);
        let mut ids = BlobIdAllocator::new();
        let mut rx = KeySchedule::new(SEED);
        let mut wire = Vec::new();
        wire.extend(ch.send_blob(&mut ids, 4, &[1, 2, 3, 4]).unwrap());
        wire.extend(ch.send_blob(&mut ids, 3, &[0x77; 900]).unwrap());
        for p in &wire {
            let sp = SessionPacket::parse(&p.encode()).unwrap();
            let key = rx.key_for(sp.header.seq_id).unwrap();
            assert!(sp.verify_checksum(Some(key)));
        }
    }

    // ---- NAK retransmit + ack flush (§3.7.3) ------------------------------------

    #[test]
    fn nak_resends_verbatim_with_the_stored_key() {
        let mut ch = SendChannel::new(SEED, 24, 31);
        let mut ids = BlobIdAllocator::new();
        let orig = ch.send_blob(&mut ids, 3, &[9, 9, 9, 9]).unwrap().remove(0);
        let ans = ch.on_request_retransmit(&[2]);
        assert!(ans.reject.is_empty());
        assert_eq!(ans.resend.len(), 1);
        let re = &ans.resend[0];
        // Same seqID, same fragments (blobID/blobNum/data verbatim), flags gain
        // Retransmission; the checksum is re-encrypted with the SAME key, so it
        // differs from the original only through the header's self-checksum.
        assert_eq!(re.header.seq_id, 2);
        assert_eq!(re.fragments, orig.fragments);
        assert_eq!(
            re.header.flags,
            flags::RETRANSMISSION | flags::ENCRYPTED_CHECKSUM | flags::BLOB_FRAGMENTS
        );
        let key = crate::crypto::Isaac::new(SEED).next_word();
        assert_eq!(re.header.checksum, re.checksum_with_key(key));
        // And it still verifies on a receiver that pre-drew the key for seqID 2.
        let mut rx = KeySchedule::new(SEED);
        let sp = SessionPacket::parse(&re.encode()).unwrap();
        assert!(sp.verify_checksum(Some(rx.key_for(2).unwrap())));
    }

    #[test]
    fn ack_flush_prunes_and_naks_for_flushed_ids_reject() {
        let mut ch = SendChannel::new(SEED, 24, 31);
        let mut ids = BlobIdAllocator::new();
        ch.send_blob(&mut ids, 3, &[1]).unwrap(); // seq 2
        ch.send_blob(&mut ids, 3, &[2]).unwrap(); // seq 3
        ch.send_blob(&mut ids, 3, &[3]).unwrap(); // seq 4
        assert_eq!(ch.stored_count(), 3);
        ch.on_ack_sequence(3);
        assert_eq!(ch.stored_count(), 1);
        let ans = ch.on_request_retransmit(&[2, 3, 4]);
        assert_eq!(ans.reject, vec![2, 3]);
        assert_eq!(ans.resend.len(), 1);
        assert_eq!(ans.resend[0].header.seq_id, 4);
    }

    #[test]
    fn retransmit_does_not_advance_counters_or_keystream() {
        let mut ch = SendChannel::new(SEED, 24, 31);
        let mut ids = BlobIdAllocator::new();
        ch.send_blob(&mut ids, 3, &[1]).unwrap(); // seq 2, draw #1
        ch.on_request_retransmit(&[2]);
        ch.on_request_retransmit(&[2]);
        // The next blob must still be seq 3 / draw #2 / blob counter 2.
        let p = ch.send_blob(&mut ids, 3, &[2]).unwrap().remove(0);
        assert_eq!(p.header.seq_id, 3);
        assert_eq!(p.fragments[0].header.blob_id, 0x0300_0002_0000_0002);
        let mut raw = crate::crypto::Isaac::new(SEED);
        raw.next_word();
        let draw2 = raw.next_word();
        assert_eq!(p.header.checksum, p.checksum_with_key(draw2));
    }
}

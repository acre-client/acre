//! Sequence numbers and NAK-based ARQ — `specs/net/transport.md` §3.7–§3.8.
//!
//! The sender assigns a monotonically increasing per-connection `seqID_` (skipping 0
//! on wraparound) to fragment-bearing packets only, and retains them for retransmit.
//! The receiver tracks the highest sequence seen, records gap ids as NAKs, and
//! acknowledgement is negative + cumulative: RequestRetransmit lists missing ids,
//! RejectRetransmit tells the receiver to stop asking, AckSequence carries the
//! "everything through N is flushable" id. There is no positive per-packet ack.
//!
//! Timer-driven behaviour (the 0.5 s flow-control tick, the > 0.6 s NAK spacing) is
//! the connection pump's job (C2.4); this module owns the state machines and exposes
//! the constants.

use crate::frame::{flags, Packet};

/// Receive window: a datagram more than this far ahead of the highest seen is
/// rejected (`SeqIDSanityCheck`, §3.7).
pub const SEQ_WINDOW_AHEAD: u32 = 0x7FFF;
/// `SeqIDSanityCheck` also rejects when the outstanding-NAK set holds more than this
/// many ids (§3.7).
pub const NAK_SET_CAP: usize = 40_000;
/// At most this many ids per RequestRetransmit / RejectRetransmit header (§3.8).
pub const NAK_BATCH_MAX: usize = 114;
/// Flow-control timer re-arm interval, seconds (§3.8).
pub const FLOW_TICK_SECS: f64 = 0.5;
/// Minimum spacing between NAK transmissions, seconds (§3.8, corrected by A·R393): a NAK
/// goes out only when `Timer::cur_time − timeStamp_` is strictly GREATER than this
/// (`0x3FE3333333333333`; the old ~0.3 s was wrong).
pub const NAK_MIN_SPACING_SECS: f64 = 0.6;

/// Overflow-aware "`a` is newer than `b`" — the signed-difference idiom every
/// sequence comparison uses (§3.7).
pub fn seq_newer(a: u32, b: u32) -> bool {
    a.wrapping_sub(b) as i32 > 0
}

/// The id after `cur`: increment, skipping 0 on wraparound — 0 is reserved for
/// unsequenced packets (§3.7).
pub fn next_seq_id(cur: u32) -> u32 {
    match cur.wrapping_add(1) {
        0 => 1,
        n => n,
    }
}

/// What the receiver should do with an arriving `seqID_` (§3.8–§3.9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecvDisposition {
    /// seqID 0 — control/handshake traffic outside the sequence space.
    Unsequenced,
    /// Newer than anything seen; `gap` lists the ids now recorded as missing
    /// (NAK'd). The caller pre-draws their crypto keys in this order (`AddNakked`).
    New { gap: Vec<u32> },
    /// A resend of an id we had NAK'd — deliver it and stop asking.
    Retransmit,
    /// At-or-below the highest and not owed: drop.
    Duplicate,
    /// More than [`SEQ_WINDOW_AHEAD`] ahead — reject the datagram (§3.7).
    TooFarAhead,
    /// The NAK set already holds more than [`NAK_SET_CAP`] ids — reject (§3.7).
    NakSetFull,
}

/// Receive-side sequence state for one direction of one connection.
pub struct RecvState {
    highest: u32,
    naks: std::collections::BTreeSet<u32>,
}

impl Default for RecvState {
    fn default() -> Self {
        Self::new()
    }
}

impl RecvState {
    pub fn new() -> RecvState {
        RecvState {
            // The sender's counter starts at 1 (first sequenced packet is 2, §3.7);
            // starting the receiver anywhere lower would NAK ids that never exist —
            // and draw crypto keys for them, desyncing the keystream (crypto.md §3.6).
            highest: 1,
            naks: std::collections::BTreeSet::new(),
        }
    }

    /// A receiver already at `highest` — a mature connection. Fresh connections use
    /// [`RecvState::new`]; this exists so the wraparound arithmetic is testable
    /// without walking the whole sequence space.
    pub fn with_highest(highest: u32) -> RecvState {
        RecvState {
            highest,
            naks: std::collections::BTreeSet::new(),
        }
    }

    /// Classify an arriving sequence number, updating the highest-seen and the NAK
    /// set (`ProcessNewSeqNum` / `ProcessNewestSeqNum` / `SeqIDSanityCheck`).
    pub fn accept(&mut self, seq: u32) -> RecvDisposition {
        if seq == 0 {
            return RecvDisposition::Unsequenced;
        }
        if seq_newer(seq, self.highest) {
            if seq.wrapping_sub(self.highest) > SEQ_WINDOW_AHEAD {
                return RecvDisposition::TooFarAhead;
            }
            if self.naks.len() > NAK_SET_CAP {
                return RecvDisposition::NakSetFull;
            }
            let mut gap = Vec::new();
            let mut id = next_seq_id(self.highest);
            while id != seq {
                gap.push(id);
                self.naks.insert(id);
                id = next_seq_id(id);
            }
            self.highest = seq;
            return RecvDisposition::New { gap };
        }
        if self.naks.remove(&seq) {
            RecvDisposition::Retransmit
        } else {
            RecvDisposition::Duplicate
        }
    }

    /// The ids to put in the next RequestRetransmit header — up to
    /// [`NAK_BATCH_MAX`], oldest first (`GetNaks`, §3.8). They stay recorded until a
    /// retransmit arrives or the sender rejects them.
    pub fn pending_naks(&self) -> Vec<u32> {
        self.naks.iter().copied().take(NAK_BATCH_MAX).collect()
    }

    /// Inbound RejectRetransmit (EmptyAck): the sender can no longer produce these —
    /// stop asking (`HandleEmptyAck`, §3.8).
    pub fn on_reject_retransmit(&mut self, ids: &[u32]) {
        for id in ids {
            self.naks.remove(id);
        }
    }

    pub fn highest(&self) -> u32 {
        self.highest
    }

    pub fn nak_count(&self) -> usize {
        self.naks.len()
    }
}

/// A sequenced packet retained for retransmission, with the keystream word its
/// checksum was encrypted with (`cryptoKey_` — a resend reuses it, never a fresh
/// draw; crypto.md §3.6).
pub struct SentRecord {
    pub packet: Packet,
    pub key: u32,
}

/// The sender's answer to a RequestRetransmit (§3.8).
pub struct RetransmitAnswer {
    /// Regenerated resends, flagged Retransmission, checksums re-encrypted with
    /// their stored keys — ready to serialize.
    pub resend: Vec<Packet>,
    /// Ids no longer in the store — goes out as a RejectRetransmit header.
    pub reject: Vec<u32>,
}

/// Send-side sequence state for one direction of one connection.
pub struct SendState {
    highest_sent: u32,
    store: std::collections::BTreeMap<u32, SentRecord>,
}

impl Default for SendState {
    fn default() -> Self {
        Self::new()
    }
}

impl SendState {
    pub fn new() -> SendState {
        SendState {
            // Starts at 1; the first assigned (pre-incremented) id is 2 (§3.7).
            highest_sent: 1,
            store: std::collections::BTreeMap::new(),
        }
    }

    /// Assign the next sequence number to a fragment-bearing packet
    /// (`TransmitNewPackets`: pre-increment, skip 0 on wrap).
    pub fn assign(&mut self) -> u32 {
        self.highest_sent = next_seq_id(self.highest_sent);
        self.highest_sent
    }

    /// Retain a sealed sequenced packet for possible retransmission
    /// (`SentPacketStore::AddSentPacket`).
    pub fn record(&mut self, record: SentRecord) {
        self.store.insert(record.packet.header.seq_id, record);
    }

    /// Inbound RequestRetransmit: resend every stored id, flagged
    /// `Retransmission | EncryptedChecksum` and re-sealed with its stored key; ids
    /// that are gone become a RejectRetransmit (`ProcessNaks` → `EnqueueAcks` →
    /// `TransmitAcks`, §3.8).
    pub fn on_request_retransmit(&mut self, ids: &[u32]) -> RetransmitAnswer {
        let mut answer = RetransmitAnswer {
            resend: Vec::new(),
            reject: Vec::new(),
        };
        for &id in ids {
            match self.store.get(&id) {
                Some(rec) => {
                    let mut p = rec.packet.clone();
                    p.header.flags |= flags::RETRANSMISSION | flags::ENCRYPTED_CHECKSUM;
                    p.seal(Some(rec.key));
                    answer.resend.push(p);
                }
                None => answer.reject.push(id),
            }
        }
        answer
    }

    /// Inbound AckSequence: everything through `through` is flushable — prune the
    /// store (`HandlePak` → `QueueFlush` → `FlushSentPackets`, §3.8).
    pub fn on_ack_sequence(&mut self, through: u32) {
        self.store.retain(|&id, _| seq_newer(id, through));
    }

    pub fn highest_sent(&self) -> u32 {
        self.highest_sent
    }

    pub fn stored_count(&self) -> usize {
        self.store.len()
    }
}

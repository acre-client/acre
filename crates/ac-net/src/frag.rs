//! Blob fragment reassembly and ordering — `specs/net/fragments.md`.
//!
//! An application message (a "blob") arrives as 448-byte-chunk fragments, each a
//! 16-byte `BlobFragHeader_t` + data ([`crate::frame`] peels them off the packet).
//! This module is the layer above: [`Reassembler`] groups fragments by `blobID` in a
//! waiting-blob table, places each fragment's data at slot `blobNum · 448` (§3.3),
//! and evicts + hands back the completed message; [`blob_id`] gives the structured
//! `NetBlobID` fields (§3.7); [`WOrderHdr`]/[`OrderHdr`] parse the consumer ordering
//! headers and [`TsRecv`] is the per-object sequencer that releases stamped messages
//! in order and drops a stamp at or below its high-water (§3.8, §3.9.3).
//!
//! **What arrives twice is delivered twice (§3.9).** The client's reassembler
//! ([`Reassembler::new`]) remembers no completed blob: a byte-identical re-send
//! reassembles and is handed back again, a repeated fragment index is copied over its
//! slot and counted again, and the ephemeral filter drops only a STALE stamp, never an
//! equal one — against a stream table aged by the connection's service tick (§3.6.1,
//! [`Reassembler::flush_timed_out_eph_info`]). The one suppression
//! in the client is [`TsRecv::add_and_check`]'s. The §6 recipes' capture mode
//! ([`Reassembler::new_offline`]) keeps the recipe's own census rule instead — every
//! slot present, no conflicting duplicate.
//!
//! Not here, by spec scope: interpreting the reassembled bytes (opcode tables are
//! 2.5/2.6), and the receive-queue consumers themselves — completed blobs carry
//! their `queueID` (validated 1..=11, §3.5) for whoever drains the queues.

use std::collections::HashMap;

use crate::frame::Fragment;

/// Data bytes per fragment chunk — `0x1C0` (§3.1). Every fragment but a blob's last
/// carries exactly this many; the last carries 1..=448.
pub const FRAG_DATA_MAX: usize = 448;

/// `TSRecv`'s escape (§3.9.3.1): it fires only with MORE than this many stamps held…
pub const TSRECV_ESCAPE_HELD: usize = 19;
/// …and strictly more than this many seconds since `blockedSince_`.
pub const TSRECV_ESCAPE_SECS: f64 = 300.0;

/// The structured `NetBlobID` fields (§3.7, the `NetBlobIDUtils` accessors).
pub mod blob_id {
    /// Bit 63: drop-the-stale (ephemeral) delivery (§3.6).
    pub fn is_ephemeral(id: u64) -> bool {
        id & 0x8000_0000_0000_0000 != 0
    }

    /// Bits 56–60: the 5-bit ordering class.
    pub fn ordering_type(id: u64) -> u8 {
        ((id >> 56) & 0x1F) as u8
    }

    /// Bits 32–47: the 16-bit reassembly-time ordering stamp. Distinct from the
    /// 32-bit `WOrderHdr`/`OrderHdr` payload stamp (§3.8) — different widths,
    /// different wrap windows (§4).
    pub fn ordering_stamp(id: u64) -> u16 {
        ((id >> 32) & 0xFFFF) as u16
    }

    /// `blobID & 0x00FF0000FFFFFFFF`: the stamp and type/ephemeral bits cleared,
    /// leaving a key that is stable across successive updates of one stream.
    pub fn sequence_id(id: u64) -> u64 {
        id & 0x00FF_0000_FFFF_FFFF
    }

    /// 16-bit wraparound compare of the ordering stamps: equal → not newer; else
    /// `lhs` is newer iff it lies in `rhs`'s forward `0x7FFF` window.
    pub fn lhs_newer_ordering_stamp(lhs: u64, rhs: u64) -> bool {
        let (l, r) = (ordering_stamp(lhs), ordering_stamp(rhs));
        l != r && l.wrapping_sub(r) <= 0x7FFF
    }
}

/// A fully reassembled message, evicted from the waiting-blob table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedBlob {
    /// The on-wire `blobID` (`savedNetBlobID_` — the full id, even when the blob
    /// was keyed by its sequence id).
    pub blob_id: u64,
    /// Receive-queue selector, already validated to 1..=11 (§3.5).
    pub queue_id: u16,
    pub num_frags: u16,
    /// The original sender-side byte buffer.
    pub data: Vec<u8>,
    /// Whether slot 0 was ever written. **Not retail state** — retail keeps no slot
    /// record and cannot tell (§3.9.1); it dispatches whatever `operator new[]` left in
    /// the head. A blob completed over a hole AT slot 0 carries no received opcode, so
    /// `messages-inbound.md` §6H counts it as a completed blob but not a framed message
    /// (A·R140 (i)). Here the head is zero-filled.
    pub head: bool,
}

/// What [`Reassembler::accept`] did with a valid fragment.
#[derive(Debug, PartialEq, Eq)]
pub enum AcceptOutcome {
    /// Placed; the blob is not complete yet.
    Pending,
    /// Complete — the blob is evicted and returned.
    Completed(CompletedBlob),
    /// Dropped by the ephemeral stale filter (§3.6) — an instance with an older
    /// ordering stamp than the newest already seen for its stream.
    ObsoleteEphemeral,
}

/// Why a fragment was rejected. The retail client silently drops these
/// (`ReceiveAddFragment`'s guard set, §3.3); callers decide whether to log.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FragError {
    #[error("fragment data {len} bytes > {FRAG_DATA_MAX}")]
    DataOversize { len: usize },
    #[error("fragment data empty (blobFragSize 16)")]
    DataEmpty,
    #[error("numFrags {got} disagrees with the in-progress blob's {expected}")]
    NumFragsMismatch { got: u16, expected: u16 },
    #[error("queueID {got} disagrees with the in-progress blob's {expected}")]
    QueueIdMismatch { got: u16, expected: u16 },
    #[error("blobNum {blob_num} >= numFrags {num_frags}")]
    SlotOutOfRange { blob_num: u16, num_frags: u16 },
    #[error("fragment does not fit: slot {blob_num} + {len} bytes > buffer {buf_size}")]
    DoesNotFit {
        blob_num: u16,
        len: usize,
        buf_size: usize,
    },
    /// The §6 recipe's rule only ([`Reassembler::new_offline`]); the client has no
    /// slot record to detect it with (§3.9.1).
    #[error("slot {blob_num} already holds different bytes (conflicting duplicate, §6)")]
    SlotConflict { blob_num: u16 },
    #[error("completed blob's queueID {queue_id} outside 1..=11 -- dropped (§3.5)")]
    InvalidQueueId { queue_id: u16 },
}

/// One in-flight blob (the receive side of `NetBlob`, §3.3).
struct Partial {
    /// `savedNetBlobID_`: the full on-wire id, restored into the completed blob.
    blob_id: u64,
    queue_id: u16,
    /// `cMaxFragments_`.
    num_frags: u16,
    /// `buf_`, `bufSize_` long. Over-allocated to `numFrags · 448` until the last
    /// fragment fixes the exact length (§3.3). Zero-filled where retail's
    /// `operator new[]` leaves whatever was there — the bytes of a slot §3.9.1
    /// completes over without writing.
    buf: Vec<u8>,
    /// `numFragments_`. In the client, incremented once per fragment that passes the
    /// guard, with **no record of which slots are filled** (§3.9.1): a repeated
    /// `blobNum` is copied over its slot and counted again.
    received: u16,
    /// The §6 recipe's census rule, [`Reassembler::new_offline`] only: each slot's
    /// data length once filled, so a byte-identical repeat is placed without being
    /// counted and a different one is refused. `None` in the client.
    recipe_slots: Option<Vec<Option<u16>>>,
    /// Whether slot 0 was written — carried to [`CompletedBlob::head`] for the census;
    /// nothing in the mechanism reads it (retail has no such record, §3.9.1).
    head: bool,
}

impl Partial {
    /// First-fragment allocation (§3.3): exact when the first-seen fragment is the
    /// last one, over-allocated otherwise.
    fn new(frag: &Fragment, recipe: bool) -> Partial {
        let h = frag.header;
        // `numFrags` 0 and a `blobNum` at u16::MAX reach here now that the split
        // leaves them to the guard (§3.2/§3.3): widen before the `+ 1`.
        let buf_size = if h.blob_num as usize + 1 == h.num_frags as usize {
            (h.num_frags as usize - 1) * FRAG_DATA_MAX + frag.data.len()
        } else {
            h.num_frags as usize * FRAG_DATA_MAX
        };
        Partial {
            blob_id: h.blob_id,
            queue_id: h.queue_id,
            num_frags: h.num_frags,
            buf: vec![0; buf_size],
            received: 0,
            recipe_slots: recipe.then(|| vec![None; h.num_frags as usize]),
            head: false,
        }
    }

    /// `NetBlob::ReceiveAddFragment` (§3.3, §3.9.1): the four-part guard and the
    /// buffer-end bound, then copy to `blobNum · 448`, count, and trim on the last
    /// fragment. The client has no slot-presence test: a repeat overwrites and counts.
    fn add(&mut self, frag: &Fragment) -> Result<(), FragError> {
        let h = frag.header;
        let len = frag.data.len();
        if h.num_frags != self.num_frags {
            return Err(FragError::NumFragsMismatch {
                got: h.num_frags,
                expected: self.num_frags,
            });
        }
        if h.queue_id != self.queue_id {
            return Err(FragError::QueueIdMismatch {
                got: h.queue_id,
                expected: self.queue_id,
            });
        }
        if h.blob_num >= self.num_frags {
            return Err(FragError::SlotOutOfRange {
                blob_num: h.blob_num,
                num_frags: self.num_frags,
            });
        }
        let off = h.blob_num as usize * FRAG_DATA_MAX;
        if off + len > self.buf.len() {
            return Err(FragError::DoesNotFit {
                blob_num: h.blob_num,
                len,
                buf_size: self.buf.len(),
            });
        }
        if let Some(slots) = &mut self.recipe_slots {
            let n = h.blob_num as usize;
            if let Some(prev) = slots[n] {
                return if prev as usize == len && self.buf[off..off + len] == frag.data[..] {
                    Ok(())
                } else {
                    Err(FragError::SlotConflict {
                        blob_num: h.blob_num,
                    })
                };
            }
            slots[n] = Some(len as u16);
        }
        self.buf[off..off + len].copy_from_slice(&frag.data);
        self.received += 1;
        self.head |= h.blob_num == 0;
        if self.num_frags > 1 && h.blob_num + 1 == self.num_frags {
            self.buf
                .truncate((self.num_frags as usize - 1) * FRAG_DATA_MAX + len);
        }
        Ok(())
    }

    /// `AcceptFrag`'s test after each add (§3.3).
    fn complete(&self) -> bool {
        self.received == self.num_frags
    }
}

/// The per-connection fragment reassembler — `Indicator::waitingBlobs_` plus the
/// ephemeral side table `arrivedEphBlobs_` (§3.3, §3.6).
///
/// Two modes:
/// - [`Reassembler::new`] — the client: ephemeral blobs are keyed by their
///   [`blob_id::sequence_id`], stale instances are dropped ([`AcceptOutcome::ObsoleteEphemeral`]),
///   a newer instance supersedes an older half-assembled one (§3.6, §4), and a
///   repeated fragment index is counted again (§3.9.1).
/// - [`Reassembler::new_offline`] — the spec §6 recipe's mode for captures: group
///   strictly by the full `blobID` with no stale filter, so every instance of an
///   ephemeral stream reassembles as its own message, and complete only when every
///   slot is present (§6: "all `numFrags` slots present with no conflicting
///   duplicate") — a census rule for captures, not the client's.
///
/// Both keep **no memory of a completed blob** (§3.9.2): completion evicts, and a
/// second copy of the same blob allocates a fresh entry and completes again.
///
/// **The stream table is aged** (§3.6.1, A·R445; item FT11): each entry carries the
/// `Timer::cur_time` of its stream's last ACCEPTED fragment ([`Reassembler::set_now`] latches
/// it before a datagram's fragments), and `Indicator::FlushTimedOutEphInfo`
/// ([`Reassembler::flush_timed_out_eph_info`], run from `RecipientData::UseTime` at W6) drops
/// every entry more than [`ARRIVED_INFO_TIMEOUT`] old once 5.0 s have passed since its last
/// flush. Nothing else ages or caps the table.
pub struct Reassembler {
    ephemeral_dedup: bool,
    /// The §6 recipe's slot rule ([`Reassembler::new_offline`]).
    recipe: bool,
    /// `waitingBlobs_`, keyed by `blobID` (sequence id for ephemeral in retail
    /// mode). Evicted on completion — `blobID`s are reused, so accumulating
    /// completed blobs would merge unrelated messages (§4).
    waiting: HashMap<u64, Partial>,
    /// `arrivedEphBlobs_`: stream sequence id → (newest `blobID` seen, `timeStamp_` — the
    /// `Timer::cur_time` of the stream's last accepted fragment) (§3.6, §3.6.1).
    arrived_eph: HashMap<u64, (u64, f64)>,
    /// The `Timer::cur_time` the receive path latched for the fragments it is accepting.
    now: f64,
    /// `Indicator::flushStamp_` (+0x50): the last flush's `cur_time`; 0 at construction, so
    /// the first service flushes (§3.6.1).
    flush_stamp: f64,
}

/// `ARRIVED_INFO_TIMEOUT` (`fragments.md` §3.6.1, `[R6]`–`[R8]`): an ephemeral stream entry's
/// lifetime past its last accepted fragment, and the flush's own gate, seconds.
pub const ARRIVED_INFO_TIMEOUT: f64 = 5.0;

impl Reassembler {
    /// The client: ephemeral keying, stale-drop, supersession, §3.9.1's count.
    pub fn new() -> Reassembler {
        Reassembler {
            ephemeral_dedup: true,
            recipe: false,
            waiting: HashMap::new(),
            arrived_eph: HashMap::new(),
            now: 0.0,
            flush_stamp: 0.0,
        }
    }

    /// The receive path's `Timer::cur_time` for the fragments that follow — what an
    /// accepted fragment stamps on its stream's entry (`ArrivedEphInfo::timeStamp_`).
    pub fn set_now(&mut self, now: f64) {
        self.now = now;
    }

    /// **`Indicator::FlushTimedOutEphInfo`** (`fragments.md` §3.6.1, A·R445; item FT11): if
    /// `5.0 <= cur_time − flushStamp_` (at 5.0 too), stamp `flushStamp_` FIRST, then drop every
    /// entry whose `cur_time − timeStamp_` is STRICTLY over [`ARRIVED_INFO_TIMEOUT`] (one exactly
    /// 5.0 s old survives). The next fragment of a dropped stream is accepted as new.
    pub fn flush_timed_out_eph_info(&mut self, cur_time: f64) {
        if cur_time - self.flush_stamp < ARRIVED_INFO_TIMEOUT {
            return;
        }
        self.flush_stamp = cur_time;
        self.arrived_eph
            .retain(|_, (_, stamp)| cur_time - *stamp <= ARRIVED_INFO_TIMEOUT);
    }

    /// The §6 recipe's capture mode: group strictly by full `blobID`, no
    /// ephemeral filter, every slot present.
    pub fn new_offline() -> Reassembler {
        Reassembler {
            ephemeral_dedup: false,
            recipe: true,
            ..Reassembler::new()
        }
    }

    /// `Indicator::CheckInPacket` for one fragment: ephemeral filter (§3.6), then
    /// `AcceptFrag` (§3.3). On completion the blob is evicted and returned; a
    /// completed blob whose `queueID` is outside 1..=11 is evicted and dropped
    /// exactly as `AddReceivedBlobToQueue` drops it (§3.5) — that is
    /// [`FragError::InvalidQueueId`].
    pub fn accept(&mut self, frag: &Fragment) -> Result<AcceptOutcome, FragError> {
        let h = frag.header;
        if frag.data.is_empty() {
            return Err(FragError::DataEmpty);
        }
        if frag.data.len() > FRAG_DATA_MAX {
            return Err(FragError::DataOversize {
                len: frag.data.len(),
            });
        }

        let ephemeral = self.ephemeral_dedup && blob_id::is_ephemeral(h.blob_id);

        // §3.6 FragIsObsoleteEmphemeral: drop an instance only when the stored
        // stamp is STRICTLY newer; an equal stamp (a byte-identical re-send) is
        // accepted and reassembled again (§3.9.2).
        if ephemeral {
            let seq = blob_id::sequence_id(h.blob_id);
            let now = self.now;
            match self.arrived_eph.get_mut(&seq) {
                Some((latest, _)) if blob_id::lhs_newer_ordering_stamp(*latest, h.blob_id) => {
                    return Ok(AcceptOutcome::ObsoleteEphemeral);
                }
                // `UpdateNetBlobID`: the accepted fragment re-stamps the entry (§3.6.1).
                Some((latest, stamp)) => {
                    *latest = h.blob_id;
                    *stamp = now;
                }
                None => {
                    self.arrived_eph.insert(seq, (h.blob_id, now));
                }
            }
        }

        let key = if ephemeral {
            blob_id::sequence_id(h.blob_id)
        } else {
            h.blob_id
        };

        // §3.6/§4 supersession: a newer ephemeral instance replaces an older
        // half-assembled one under the same stream key.
        if let Some(p) = self.waiting.get(&key) {
            if p.blob_id != h.blob_id {
                debug_assert!(
                    ephemeral,
                    "distinct blob_ids can share a key only via sequence_id"
                );
                if blob_id::lhs_newer_ordering_stamp(h.blob_id, p.blob_id) {
                    self.waiting.remove(&key);
                } else {
                    return Ok(AcceptOutcome::ObsoleteEphemeral);
                }
            }
        }

        let recipe = self.recipe;
        let p = self
            .waiting
            .entry(key)
            .or_insert_with(|| Partial::new(frag, recipe));
        p.add(frag)?;
        if !p.complete() {
            return Ok(AcceptOutcome::Pending);
        }
        // `SendBlobToQueue`: evict, restore the on-wire id, hand off (§3.3). The id
        // is recorded nowhere (§3.9.2).
        let p = self.waiting.remove(&key).expect("present: just inserted");
        if !(1..=11).contains(&p.queue_id) {
            return Err(FragError::InvalidQueueId {
                queue_id: p.queue_id,
            });
        }
        Ok(AcceptOutcome::Completed(CompletedBlob {
            blob_id: p.blob_id,
            queue_id: p.queue_id,
            num_frags: p.num_frags,
            data: p.buf,
            head: p.head,
        }))
    }

    /// In-flight (incomplete) blob count.
    pub fn pending(&self) -> usize {
        self.waiting.len()
    }
}

impl Default for Reassembler {
    fn default() -> Self {
        Reassembler::new()
    }
}

/// Game-event ordering header (§3.8): `{u32 magic 0xF7B0, u32 iid, u32 stamp}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WOrderHdr {
    /// Object id; 0 = global, dispatch immediately with no ordering hold.
    pub iid: u32,
    pub stamp: u32,
}

impl WOrderHdr {
    pub const MAGIC: u32 = 0xF7B0;
    pub const SIZE: usize = 12;

    /// Read the header only when the leading u32 is the magic **and** the full 12
    /// bytes are present; otherwise consume nothing — the message is dispatched
    /// raw from offset 0 (§3.8, §4). The payload follows at [`WOrderHdr::SIZE`].
    pub fn unpack(msg: &[u8]) -> Option<WOrderHdr> {
        if msg.len() < Self::SIZE {
            return None;
        }
        if u32::from_le_bytes(msg[0..4].try_into().expect("len")) != Self::MAGIC {
            return None;
        }
        Some(WOrderHdr {
            iid: u32::from_le_bytes(msg[4..8].try_into().expect("len")),
            stamp: u32::from_le_bytes(msg[8..12].try_into().expect("len")),
        })
    }
}

/// Weenie ordering header (§3.8): `{u32 magic 0xF7B1, u32 stamp}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderHdr {
    pub stamp: u32,
}

impl OrderHdr {
    pub const MAGIC: u32 = 0xF7B1;
    pub const SIZE: usize = 8;

    /// Same contract as [`WOrderHdr::unpack`].
    pub fn unpack(msg: &[u8]) -> Option<OrderHdr> {
        if msg.len() < Self::SIZE {
            return None;
        }
        if u32::from_le_bytes(msg[0..4].try_into().expect("len")) != Self::MAGIC {
            return None;
        }
        Some(OrderHdr {
            stamp: u32::from_le_bytes(msg[4..8].try_into().expect("len")),
        })
    }
}

/// 32-bit payload-stamp compare (§3.8): equal → not newer; else `lhs` is newer iff
/// it lies in `rhs`'s forward `0x7FFFFFFE` window — the wrap-aware order the blocked
/// list is kept sorted by.
pub fn newer_stamp32(lhs: u32, rhs: u32) -> bool {
    lhs != rhs && lhs.wrapping_sub(rhs) <= 0x7FFF_FFFE
}

/// What [`TsRecv::add_and_check`] did with a stamped message — `AddEntryBlocking`'s
/// return value (§3.9.3). `HandleOrderingForBlob` dispatches only on `1`.
#[derive(Debug, PartialEq, Eq)]
pub enum TsAdd<T> {
    /// `1` — release this entry now: the new one (its stamp was `highestStamp_` or
    /// `+1`), or — after the escape — the one held entry its single poll released.
    Released(T),
    /// `2` — held in the blocked list until the gap fills.
    Held,
    /// `3` — `stamp <= highestStamp_`, an UNSIGNED compare: freed, not dispatched,
    /// not acknowledged, no error.
    Dropped(T),
}

/// `CWeenieObject::blobOrdering` — the per-object stamped-message sequencer (§3.8),
/// and the image's only `TSRecv`: one constructor call site, mode `TSRECV_BLOCK`
/// (§3.9.3). `TSRECV_LATESTONLY` / `AddEntryLatest` is dead code in the client and
/// has no counterpart here. The caller passes `Timer::cur_time` for the escape's
/// clock (§3.9.3.1).
pub struct TsRecv<T> {
    /// `highestStamp_`, 0 from the constructor.
    highest: u32,
    /// `receivedFirstEntry_`.
    received_first: bool,
    /// `blockedSince_` (+0x20): 0.0 from the constructor; set on the 0 → 1 edge of the
    /// held count and on every poll that finds the head not ready; cleared when a
    /// release empties the list (§3.9.3.1).
    blocked_since: f64,
    /// The blocked list, sorted by [`newer_stamp32`]; its length is
    /// `numBlockedStamps_`.
    held: Vec<(u32, T)>,
}

impl<T> Default for TsRecv<T> {
    fn default() -> Self {
        TsRecv::new()
    }
}

impl<T> TsRecv<T> {
    pub fn new() -> TsRecv<T> {
        TsRecv {
            highest: 0,
            received_first: false,
            blocked_since: 0.0,
            held: Vec::new(),
        }
    }

    /// `TSRecv::AddAndCheck` → `AddEntryBlocking` (§3.9.3), the route
    /// `HandleOrderingForBlob` takes for a `0xF7B0` blob with `iid != 0`.
    ///
    /// The first entry is exempt from the drop test but NOT released unless its
    /// stamp is 0 or 1 — anything else is blocked. After an insert, the escape
    /// (§3.9.3.1): more than 19 held, `blockedSince_ != 0.0` and strictly more than
    /// 300.0 s since it — then `AddEntryBlocking(highestStamp_ + 1, NULL)` on itself
    /// (the high-water advances by one) and ONE poll.
    pub fn add_and_check(&mut self, stamp: u32, item: T, now: f64) -> TsAdd<T> {
        if !self.received_first {
            self.received_first = true;
        } else if stamp <= self.highest {
            return TsAdd::Dropped(item);
        }
        if stamp == self.highest || stamp == self.highest.wrapping_add(1) {
            self.highest = stamp;
            return TsAdd::Released(item);
        }
        let was = self.held.len();
        let at = self
            .held
            .iter()
            .position(|(s, _)| newer_stamp32(*s, stamp))
            .unwrap_or(self.held.len());
        self.held.insert(at, (stamp, item));
        if was == 0 && self.held.len() == 1 {
            self.blocked_since = now;
        }
        if self.held.len() > TSRECV_ESCAPE_HELD
            && self.blocked_since != 0.0
            && now - self.blocked_since > TSRECV_ESCAPE_SECS
        {
            self.skip_one();
            return match self.next_ready(now) {
                Some((_, released)) => TsAdd::Released(released),
                None => TsAdd::Held,
            };
        }
        TsAdd::Held
    }

    /// The escape's recursive `AddEntryBlocking(highestStamp_ + 1, NULL)`: the first
    /// entry has been received, so it takes the drop test (`+1` is below the
    /// high-water only across the unsigned wrap, where it is dropped and changes
    /// nothing) and otherwise the release arm — `highestStamp_ += 1`, nothing held,
    /// nothing delivered.
    fn skip_one(&mut self) {
        let next = self.highest.wrapping_add(1);
        if next > self.highest {
            self.highest = next;
        }
    }

    /// `TSRecv::GetNextReadyEntry`: release the HEAD of the blocked list if its stamp
    /// is `highestStamp_` or `highestStamp_ + 1`, advancing `highestStamp_`; a release
    /// that empties the list clears `blockedSince_`. A poll that finds the head not
    /// ready re-stamps `blockedSince_` with `now` (§3.9.3.1).
    pub fn next_ready(&mut self, now: f64) -> Option<(u32, T)> {
        let head = self.held.first()?.0;
        if head != self.highest && head != self.highest.wrapping_add(1) {
            self.blocked_since = now;
            return None;
        }
        let (stamp, item) = self.held.remove(0);
        self.highest = stamp;
        if self.held.is_empty() {
            self.blocked_since = 0.0;
        }
        Some((stamp, item))
    }

    pub fn highest_stamp(&self) -> u32 {
        self.highest
    }

    /// Entries held — `numBlockedStamps_`.
    pub fn pending(&self) -> usize {
        self.held.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::BlobFragHeader;

    fn frag(blob_id: u64, num_frags: u16, blob_num: u16, queue_id: u16, data: &[u8]) -> Fragment {
        Fragment {
            header: BlobFragHeader {
                blob_id,
                num_frags,
                blob_frag_size: (data.len() + 16) as u16,
                blob_num,
                queue_id,
            },
            data: data.to_vec(),
        }
    }

    /// A 3-fragment message: two full 448-byte chunks and a short tail.
    fn three_frag_message() -> (Vec<u8>, Vec<Fragment>) {
        let mut msg = Vec::new();
        for i in 0..(2 * FRAG_DATA_MAX + 100) {
            msg.push((i % 251) as u8);
        }
        let frags = vec![
            frag(0x42, 3, 0, 9, &msg[0..448]),
            frag(0x42, 3, 1, 9, &msg[448..896]),
            frag(0x42, 3, 2, 9, &msg[896..]),
        ];
        (msg, frags)
    }

    #[test]
    fn single_fragment_completes_immediately() {
        let mut r = Reassembler::new();
        let out = r.accept(&frag(7, 1, 0, 3, b"hello")).unwrap();
        match out {
            AcceptOutcome::Completed(b) => {
                assert_eq!(b.blob_id, 7);
                assert_eq!(b.queue_id, 3);
                assert_eq!(b.num_frags, 1);
                assert_eq!(b.data, b"hello");
            }
            other => panic!("expected completion, got {other:?}"),
        }
        assert_eq!(r.pending(), 0);
    }

    #[test]
    fn out_of_order_reassembles_byte_exact() {
        let (msg, f) = three_frag_message();
        // Last first, then middle, then first — placement is by index (§4).
        for order in [[2usize, 0, 1], [1, 2, 0], [2, 1, 0]] {
            let mut r = Reassembler::new();
            assert_eq!(r.accept(&f[order[0]]).unwrap(), AcceptOutcome::Pending);
            assert_eq!(r.accept(&f[order[1]]).unwrap(), AcceptOutcome::Pending);
            match r.accept(&f[order[2]]).unwrap() {
                AcceptOutcome::Completed(b) => assert_eq!(b.data, msg),
                other => panic!("expected completion, got {other:?}"),
            }
            assert_eq!(r.pending(), 0);
        }
    }

    #[test]
    fn last_fragment_first_sizes_exactly() {
        // First-seen fragment is the last one: the buffer is allocated at the
        // exact final length, and the mid fragments still land correctly (§3.3).
        let (msg, f) = three_frag_message();
        let mut r = Reassembler::new();
        r.accept(&f[2]).unwrap();
        r.accept(&f[0]).unwrap();
        match r.accept(&f[1]).unwrap() {
            AcceptOutcome::Completed(b) => {
                assert_eq!(b.data.len(), 2 * FRAG_DATA_MAX + 100);
                assert_eq!(b.data, msg);
            }
            other => panic!("expected completion, got {other:?}"),
        }
    }

    #[test]
    fn a_repeated_index_is_counted_and_completes_over_a_hole() {
        // §3.9.1: {0, 0, 1} of a 3-fragment blob reaches numFragments_ == 3 with
        // slot 2 never written. The last fragment never fixed the length, so the
        // buffer is still the numFrags · 448 over-allocation.
        let (msg, f) = three_frag_message();
        let mut r = Reassembler::new();
        assert_eq!(r.accept(&f[0]).unwrap(), AcceptOutcome::Pending);
        assert_eq!(r.accept(&f[0]).unwrap(), AcceptOutcome::Pending);
        match r.accept(&f[1]).unwrap() {
            AcceptOutcome::Completed(b) => {
                assert_eq!(b.data.len(), 3 * FRAG_DATA_MAX);
                assert_eq!(b.data[..896], msg[..896]);
                assert!(b.data[896..].iter().all(|&x| x == 0));
            }
            other => panic!("expected completion over the hole, got {other:?}"),
        }
        // The early completion evicted the blob, so the late fragment opens a
        // FRESH entry under the same blobID — the incomplete count goes up.
        assert_eq!(r.accept(&f[2]).unwrap(), AcceptOutcome::Pending);
        assert_eq!(r.pending(), 1);
    }

    #[test]
    fn a_blob_completed_over_a_slot_0_hole_carries_no_head() {
        // §3.9.1 + messages-inbound.md §6H (A·R140 (i)): {1, 1, 2} completes a
        // 3-fragment blob with slot 0 never written — no opcode was received. The
        // census reads `head`; a blob whose slot 0 arrived carries it.
        let (_, f) = three_frag_message();
        let mut r = Reassembler::new();
        r.accept(&f[1]).unwrap();
        r.accept(&f[1]).unwrap();
        match r.accept(&f[2]).unwrap() {
            AcceptOutcome::Completed(b) => {
                assert!(!b.head);
                assert!(b.data[..FRAG_DATA_MAX].iter().all(|&x| x == 0));
            }
            other => panic!("expected completion over the hole, got {other:?}"),
        }
        let (_, f) = three_frag_message();
        let mut r = Reassembler::new();
        for x in &f {
            if let AcceptOutcome::Completed(b) = r.accept(x).unwrap() {
                assert!(b.head);
            }
        }
    }

    #[test]
    fn a_repeat_with_different_bytes_overwrites_its_slot() {
        // No slot-presence test and no comparison in the client: the later copy
        // wins (§3.9.1).
        let (mut msg, f) = three_frag_message();
        let mut r = Reassembler::new();
        r.accept(&f[0]).unwrap();
        r.accept(&f[1]).unwrap();
        let mut altered = f[1].clone();
        altered.data[17] ^= 0xFF;
        // numFragments_ reaches 3 on the altered repeat — complete, slot 2 unwritten.
        match r.accept(&altered).unwrap() {
            AcceptOutcome::Completed(b) => {
                msg[448 + 17] ^= 0xFF;
                assert_eq!(b.data[..896], msg[..896]);
            }
            other => panic!("expected completion, got {other:?}"),
        }
    }

    #[test]
    fn the_recipe_mode_places_a_repeat_without_counting_it() {
        // §6's census rule for captures: {0, 0, 1} leaves the blob incomplete;
        // only slot 2 finishes it.
        let (msg, f) = three_frag_message();
        let mut r = Reassembler::new_offline();
        assert_eq!(r.accept(&f[0]).unwrap(), AcceptOutcome::Pending);
        assert_eq!(r.accept(&f[0]).unwrap(), AcceptOutcome::Pending);
        assert_eq!(r.accept(&f[1]).unwrap(), AcceptOutcome::Pending);
        assert_eq!(r.pending(), 1);
        match r.accept(&f[2]).unwrap() {
            AcceptOutcome::Completed(b) => assert_eq!(b.data, msg),
            other => panic!("expected completion, got {other:?}"),
        }
    }

    #[test]
    fn the_recipe_mode_refuses_a_conflicting_repeat() {
        let (_, f) = three_frag_message();
        let mut r = Reassembler::new_offline();
        r.accept(&f[0]).unwrap();
        let mut altered = f[0].clone();
        altered.data[17] ^= 0xFF;
        assert_eq!(
            r.accept(&altered),
            Err(FragError::SlotConflict { blob_num: 0 })
        );
    }

    #[test]
    fn a_completed_blob_sent_again_is_delivered_again() {
        // §3.9.2: no completed-id memory — the second copy completes too.
        let mut r = Reassembler::new();
        for _ in 0..2 {
            assert!(matches!(
                r.accept(&frag(0x0900_0001_0000_0007, 1, 0, 9, b"once")),
                Ok(AcceptOutcome::Completed(_))
            ));
        }
    }

    #[test]
    fn missing_fragment_never_completes() {
        let (_, f) = three_frag_message();
        let mut r = Reassembler::new();
        r.accept(&f[0]).unwrap();
        r.accept(&f[2]).unwrap();
        assert_eq!(r.pending(), 1); // slot 1 missing: held, not delivered
    }

    #[test]
    fn inconsistent_num_frags_and_queue_are_rejected() {
        let (_, f) = three_frag_message();
        let mut r = Reassembler::new();
        r.accept(&f[0]).unwrap();
        let mut bad_count = f[1].clone();
        bad_count.header.num_frags = 4;
        assert_eq!(
            r.accept(&bad_count),
            Err(FragError::NumFragsMismatch {
                got: 4,
                expected: 3
            })
        );
        let mut bad_queue = f[1].clone();
        bad_queue.header.queue_id = 10;
        assert_eq!(
            r.accept(&bad_queue),
            Err(FragError::QueueIdMismatch {
                got: 10,
                expected: 9
            })
        );
    }

    #[test]
    fn oversize_and_empty_data_are_rejected() {
        let mut r = Reassembler::new();
        let big = vec![0u8; FRAG_DATA_MAX + 1];
        assert_eq!(
            r.accept(&frag(1, 2, 0, 9, &big)),
            Err(FragError::DataOversize {
                len: FRAG_DATA_MAX + 1
            })
        );
        assert_eq!(r.accept(&frag(1, 2, 0, 9, &[])), Err(FragError::DataEmpty));
    }

    #[test]
    fn oversize_duplicate_of_the_last_slot_does_not_fit() {
        // Once the last fragment fixed the exact length, a longer "last" cannot
        // land: the §3.3 fit guard rejects it.
        let (_, f) = three_frag_message();
        let mut r = Reassembler::new();
        r.accept(&f[2]).unwrap(); // exact-size allocation: 996 bytes
        let longer = frag(0x42, 3, 2, 9, &[0u8; 200]);
        assert_eq!(
            r.accept(&longer),
            Err(FragError::DoesNotFit {
                blob_num: 2,
                len: 200,
                buf_size: 2 * FRAG_DATA_MAX + 100
            })
        );
    }

    #[test]
    fn invalid_queue_id_drops_the_completed_blob() {
        // queueID 0 and ≥ 12 are invalid; the blob still assembles but routing
        // drops it (§3.5), and it is evicted either way.
        for q in [0u16, 12] {
            let mut r = Reassembler::new();
            assert_eq!(
                r.accept(&frag(5, 1, 0, q, b"x")),
                Err(FragError::InvalidQueueId { queue_id: q })
            );
            assert_eq!(r.pending(), 0);
        }
    }

    #[test]
    fn blob_id_reuse_after_eviction_starts_fresh() {
        // The same blobID recurs over a connection's life; eviction on completion
        // keeps later messages separate (§4).
        let mut r = Reassembler::new();
        let a = r.accept(&frag(9, 1, 0, 4, b"first")).unwrap();
        let b = r.accept(&frag(9, 1, 0, 4, b"second, different")).unwrap();
        match (a, b) {
            (AcceptOutcome::Completed(a), AcceptOutcome::Completed(b)) => {
                assert_eq!(a.data, b"first");
                assert_eq!(b.data, b"second, different");
            }
            other => panic!("expected two completions, got {other:?}"),
        }
    }

    /// §7 hand-walk: `blobID = 0x030DD0D901A0D0D8` → ephemeral 0, ordering type 3,
    /// ordering stamp 0xD0D9, sequence id = the §3.7 mask applied.
    #[test]
    fn blob_id_fields_match_the_spec_hand_walk() {
        let id = 0x030D_D0D9_01A0_D0D8u64;
        assert!(!blob_id::is_ephemeral(id));
        assert_eq!(blob_id::ordering_type(id), 3);
        assert_eq!(blob_id::ordering_stamp(id), 0xD0D9);
        assert_eq!(blob_id::sequence_id(id), id & 0x00FF_0000_FFFF_FFFF);
    }

    #[test]
    fn ordering_stamp_compare_wraps_at_the_16_bit_window() {
        let with_stamp = |s: u16| (s as u64) << 32;
        // Forward by one, and across the 16-bit wrap.
        assert!(blob_id::lhs_newer_ordering_stamp(
            with_stamp(1),
            with_stamp(0)
        ));
        assert!(blob_id::lhs_newer_ordering_stamp(
            with_stamp(0),
            with_stamp(0xFFFF)
        ));
        // Equal is not newer; backward is not newer.
        assert!(!blob_id::lhs_newer_ordering_stamp(
            with_stamp(5),
            with_stamp(5)
        ));
        assert!(!blob_id::lhs_newer_ordering_stamp(
            with_stamp(4),
            with_stamp(5)
        ));
        // The window edge: +0x7FFF is newer, +0x8000 is not.
        assert!(blob_id::lhs_newer_ordering_stamp(
            with_stamp(0x7FFF),
            with_stamp(0)
        ));
        assert!(!blob_id::lhs_newer_ordering_stamp(
            with_stamp(0x8000),
            with_stamp(0)
        ));
    }

    const EPH: u64 = 0x8000_0000_0000_0000;

    #[test]
    fn stale_ephemeral_fragment_is_dropped() {
        // Same stream (sequence id), stamps 2 then 1: the older instance's
        // fragment is obsolete once the newer has been seen (§3.6) — and stays
        // obsolete until the entry ages out (§3.6.1); this test never flushes.
        let newer = EPH | (2u64 << 32) | 0xABCD;
        let older = EPH | (1u64 << 32) | 0xABCD;
        let mut r = Reassembler::new();
        assert!(matches!(
            r.accept(&frag(newer, 1, 0, 10, b"new")).unwrap(),
            AcceptOutcome::Completed(_)
        ));
        for _ in 0..3 {
            assert_eq!(
                r.accept(&frag(older, 1, 0, 10, b"old")).unwrap(),
                AcceptOutcome::ObsoleteEphemeral
            );
        }
    }

    #[test]
    fn an_equal_ephemeral_stamp_is_accepted_again() {
        // §3.6 / §3.9.2: the obsolete test is strict, so a byte-identical re-send
        // of an ephemeral blob is reassembled and delivered a second time.
        let id = EPH | (2u64 << 32) | 0xABCD;
        let mut r = Reassembler::new();
        for _ in 0..2 {
            assert!(matches!(
                r.accept(&frag(id, 1, 0, 10, b"pos")).unwrap(),
                AcceptOutcome::Completed(_)
            ));
        }
    }

    #[test]
    fn newer_ephemeral_supersedes_a_half_assembled_older_one() {
        let older = EPH | (1u64 << 32) | 0xABCD;
        let newer = EPH | (2u64 << 32) | 0xABCD;
        let mut r = Reassembler::new();
        // Older instance: one of two fragments in flight.
        assert_eq!(
            r.accept(&frag(older, 2, 0, 10, &[1u8; 448])).unwrap(),
            AcceptOutcome::Pending
        );
        // Newer instance arrives: the old partial is dropped, the new assembles.
        assert_eq!(
            r.accept(&frag(newer, 2, 0, 10, &[2u8; 448])).unwrap(),
            AcceptOutcome::Pending
        );
        assert_eq!(r.pending(), 1);
        // The old instance's tail is now obsolete.
        assert_eq!(
            r.accept(&frag(older, 2, 1, 10, &[1u8; 10])).unwrap(),
            AcceptOutcome::ObsoleteEphemeral
        );
        match r.accept(&frag(newer, 2, 1, 10, &[2u8; 10])).unwrap() {
            AcceptOutcome::Completed(b) => {
                assert_eq!(b.blob_id, newer);
                assert_eq!(b.data.len(), 458);
                assert!(b.data.iter().all(|&x| x == 2));
            }
            other => panic!("expected completion, got {other:?}"),
        }
    }

    #[test]
    fn offline_mode_keeps_every_ephemeral_instance() {
        // The §6 recipe groups by full blobID with no stale filter: both
        // instances of one stream reassemble, in any arrival order.
        let newer = EPH | (2u64 << 32) | 0xABCD;
        let older = EPH | (1u64 << 32) | 0xABCD;
        let mut r = Reassembler::new_offline();
        let a = r.accept(&frag(newer, 1, 0, 10, b"new")).unwrap();
        let b = r.accept(&frag(older, 1, 0, 10, b"old")).unwrap();
        assert!(matches!(a, AcceptOutcome::Completed(_)));
        assert!(matches!(b, AcceptOutcome::Completed(_)));
    }

    #[test]
    fn worder_hdr_unpacks_only_on_magic_and_full_size() {
        // The §7 hand-walk bytes: WOrderHdr{0xF7B0, iid 0x500617A0, stamp 0xC}.
        let msg = [
            0xb0, 0xf7, 0x00, 0x00, 0xa0, 0x17, 0x06, 0x50, 0x0c, 0x00, 0x00, 0x00, 0x29, 0x00,
            0x00, 0x00,
        ];
        let h = WOrderHdr::unpack(&msg).unwrap();
        assert_eq!(h.iid, 0x5006_17A0);
        assert_eq!(h.stamp, 0x0000_000C);
        assert_eq!(
            u32::from_le_bytes(msg[WOrderHdr::SIZE..16].try_into().unwrap()),
            0x29
        );
        // Wrong magic: consume nothing. Truncated: inert (§4).
        assert_eq!(WOrderHdr::unpack(&[0x29, 0, 0, 0]), None);
        assert_eq!(WOrderHdr::unpack(&msg[..11]), None);
    }

    #[test]
    fn order_hdr_unpacks_only_on_magic_and_full_size() {
        let msg = [0xb1, 0xf7, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0xFF];
        assert_eq!(OrderHdr::unpack(&msg), Some(OrderHdr { stamp: 5 }));
        assert_eq!(OrderHdr::unpack(&msg[..7]), None);
        assert_eq!(OrderHdr::unpack(&[0xb0, 0xf7, 0, 0, 1, 0, 0, 0]), None);
    }

    #[test]
    fn tsrecv_releases_in_stamp_order() {
        let mut ts = TsRecv::new();
        // The first entry, stamp 1: released at once (highest 0, so 0 or 1 release).
        assert_eq!(ts.add_and_check(1, "a", 1.0), TsAdd::Released("a"));
        // 3 and 4 before 2: blocked until the gap fills.
        assert_eq!(ts.add_and_check(4, "d", 1.0), TsAdd::Held);
        assert_eq!(ts.add_and_check(3, "c", 1.0), TsAdd::Held);
        assert_eq!(ts.next_ready(1.0), None);
        assert_eq!(ts.add_and_check(2, "b", 1.0), TsAdd::Released("b"));
        assert_eq!(ts.next_ready(1.0), Some((3, "c")));
        assert_eq!(ts.next_ready(1.0), Some((4, "d")));
        assert_eq!(ts.next_ready(1.0), None);
        assert_eq!(ts.highest_stamp(), 4);
        assert_eq!(ts.pending(), 0);
    }

    #[test]
    fn tsrecv_drops_a_stamp_at_or_below_its_high_water() {
        // §3.9.3: `stamp <= highestStamp_` -> 3, dropped silently.
        let mut ts = TsRecv::new();
        assert_eq!(ts.add_and_check(1, "a", 1.0), TsAdd::Released("a"));
        assert_eq!(ts.add_and_check(2, "b", 1.0), TsAdd::Released("b"));
        assert_eq!(
            ts.add_and_check(2, "b again", 1.0),
            TsAdd::Dropped("b again")
        );
        assert_eq!(ts.add_and_check(1, "stale", 1.0), TsAdd::Dropped("stale"));
        assert_eq!(ts.add_and_check(3, "c", 1.0), TsAdd::Released("c"));
    }

    #[test]
    fn tsrecv_first_entry_is_exempt_but_not_released() {
        // `receivedFirstEntry_` skips the drop test once; stamp 5 against the
        // constructor's highestStamp_ 0 is neither 0 nor 1, so it is BLOCKED.
        let mut ts = TsRecv::new();
        assert_eq!(ts.add_and_check(5, "first", 1.0), TsAdd::Held);
        assert_eq!(ts.next_ready(1.0), None);
        // And a stamp 0 as the very first entry is released, not dropped.
        let mut ts = TsRecv::new();
        assert_eq!(ts.add_and_check(0, "zero", 1.0), TsAdd::Released("zero"));
        assert_eq!(
            ts.add_and_check(0, "zero again", 1.0),
            TsAdd::Dropped("zero again")
        );
    }

    #[test]
    fn tsrecv_blocking_compare_is_unsigned() {
        // The `JA`: past the u32 wrap, stamp 0 is BELOW highestStamp_ and dropped,
        // where the wrap-aware compare would call it newer.
        let mut ts = TsRecv::new();
        assert_eq!(ts.add_and_check(1, 1u32, 1.0), TsAdd::Released(1));
        ts.highest = u32::MAX;
        assert_eq!(ts.add_and_check(0, 0u32, 1.0), TsAdd::Dropped(0));
        assert!(newer_stamp32(0, u32::MAX));
    }

    /// A queue at high-water 1 holding stamps 3.. — stamp 2 lost — the first held
    /// one inserted at `t0`.
    fn blocked_queue(t0: f64, held: u32) -> TsRecv<u32> {
        let mut ts = TsRecv::new();
        assert_eq!(ts.add_and_check(1, 1, t0), TsAdd::Released(1));
        for s in 3..3 + held {
            assert_eq!(ts.add_and_check(s, s, t0), TsAdd::Held);
        }
        ts
    }

    #[test]
    fn tsrecv_escape_skips_one_stamp_and_polls_once() {
        // §3.9.3.1: 19 held at t0 = 10; the 20th arrives 300.5 s later with nothing
        // having polled — more than 19 held, blockedSince_ != 0, > 300 s: the
        // high-water advances by ONE (the lost 2 is skipped) and one poll releases
        // stamp 3, the head — the other nineteen wait for the drain.
        let mut ts = blocked_queue(10.0, 19);
        assert_eq!(ts.add_and_check(22, 22, 310.5), TsAdd::Released(3));
        assert_eq!(ts.highest_stamp(), 3);
        assert_eq!(ts.pending(), 19);
        assert_eq!(ts.next_ready(310.5), Some((4, 4)));
    }

    #[test]
    fn tsrecv_escape_needs_more_than_nineteen_held_and_strictly_more_than_300_s() {
        // 19 held after the insert: no escape however long it has been.
        let mut ts = blocked_queue(10.0, 18);
        assert_eq!(ts.add_and_check(21, 21, 1000.0), TsAdd::Held);
        assert_eq!(ts.highest_stamp(), 1);
        // 20 held at exactly 300.0 s: equality returns 2.
        let mut ts = blocked_queue(10.0, 19);
        assert_eq!(ts.add_and_check(22, 22, 310.0), TsAdd::Held);
        assert_eq!(ts.highest_stamp(), 1);
    }

    #[test]
    fn tsrecv_a_poll_of_a_blocked_queue_restamps_blocked_since() {
        // The drain's poll finds the head not ready and re-stamps blockedSince_,
        // so 300 s after the FIRST insert is not 300 s after the last look.
        let mut ts = blocked_queue(10.0, 19);
        assert_eq!(ts.next_ready(200.0), None);
        assert_eq!(ts.add_and_check(22, 22, 310.5), TsAdd::Held);
        assert_eq!(ts.add_and_check(23, 23, 500.5), TsAdd::Released(3));
    }

    #[test]
    fn tsrecv_blocked_since_zero_never_escapes() {
        // The 0 → 1 edge at cur_time 0.0 reads as "never blocked" (§3.9.3.1, 2).
        let mut ts = blocked_queue(0.0, 19);
        assert_eq!(ts.add_and_check(22, 22, 10_000.0), TsAdd::Held);
    }

    #[test]
    fn tsrecv_emptying_the_list_clears_blocked_since() {
        // A release that takes the count to 0 clears blockedSince_; the next block
        // re-arms it on the 0 → 1 edge.
        let mut ts = TsRecv::new();
        assert_eq!(ts.add_and_check(1, 1u32, 5.0), TsAdd::Released(1));
        assert_eq!(ts.add_and_check(3, 3, 5.0), TsAdd::Held);
        assert_eq!(ts.add_and_check(2, 2, 6.0), TsAdd::Released(2));
        assert_eq!(ts.next_ready(7.0), Some((3, 3)));
        assert_eq!(ts.blocked_since, 0.0);
        assert_eq!(ts.add_and_check(5, 5, 8.0), TsAdd::Held);
        assert_eq!(ts.blocked_since, 8.0);
    }

    #[test]
    fn newer_stamp32_window_edges() {
        assert!(newer_stamp32(1, 0));
        assert!(newer_stamp32(0, u32::MAX)); // forward across the wrap
        assert!(!newer_stamp32(7, 7));
        assert!(!newer_stamp32(6, 7));
        assert!(newer_stamp32(0x7FFF_FFFE, 0)); // window edge (§3.8)
        assert!(!newer_stamp32(0x7FFF_FFFF, 0));
    }
}

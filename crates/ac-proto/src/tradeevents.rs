//! The secure-trade band inbound — `specs/net/messages-inbound.md` §3.17
//! (`CM_Trade`'s dispatchers).
//!
//! `CM_Trade` owns **exactly ten** `DispatchUI_Recv_*` entry points and all ten are
//! here. That is a *read* fact: each opcode has exactly one `ProcessNetBlobData` case
//! reaching only its own dispatcher, and the band's numeric span contains three values
//! — `0x01F9`, `0x01FC`, `0x0206` — that reach none (§3.17.1).
//!
//! **Every one of the ten arrives on queue 9 under a 12-byte `0xF7B0 WOrderHdr`**, and
//! the wrapper is a gate, not an observation. All ten dispatchers are fixed-
//! displacement readers (§3.17.2): none calls a structure `UnPack`, none checks a
//! length — each loads a fixed count of `u32`s (plus `0x01FD`'s one `f64`) straight
//! out of the payload. That read is what gives `0x01FE OpenTrade` and `0x0201
//! RemoveFromTrade` — **zero wire witnesses in 3,685 retail captures**, and exactly
//! the two events ACE does not implement — their layouts: they are decoded here
//! rather than left opaque precisely so the absence stays a gate.
//!
//! This is the third inbound band whose messages are not reports but *edits* —
//! §3.14's roster and §3.15's allegiance state were the first two — and the state
//! being edited is the smallest: two item lists and two boolean flags. What each
//! message *does* to them is `ac_world_interact::trade`'s (§3.17.3–§3.17.7); this
//! crate owns byte layout only. The one finding worth restating at the codec level:
//! **`0x0208 ClearTradeAcceptance` carries nothing and its handler touches no `Trade`
//! field** — it clears the *panel*, deliberately leaving panel and trade state
//! disagreeing, which is what forces the next accept down §3.16.7's out-of-sync path.
//!
//! Verified by `cargo xtask parity trade-event`.

use crate::wire::{CodecError, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::fellowevents`] and [`crate::magicevents`] decode.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The ten `CM_Trade` inbound opcodes (§3.17.1's table).
pub mod opcode {
    /// `{u32 initiator, u32 partner, f64 stamp}` — the message that opens the window.
    pub const REGISTER: u32 = 0x01FD;
    /// `{u32 partner}` — **zero wire witnesses**; layout read from the dispatcher.
    pub const OPEN: u32 = 0x01FE;
    /// `{u32 reason}` — the client never reads the word; its vocabulary is UNKNOWN.
    pub const CLOSE: u32 = 0x01FF;
    /// `{u32 item, u32 side, u32 slot}` — 15,869 of the 17,889 inbound band.
    pub const ADD: u32 = 0x0200;
    /// `{u32 item, u32 side}` — **zero wire witnesses**, and structurally so: there
    /// is no outbound remove for a player to ask with (§3.17.8).
    pub const REMOVE: u32 = 0x0201;
    /// `{u32 who}` — a three-way branch writing BOTH accept flags (§3.17.5).
    pub const ACCEPT: u32 = 0x0202;
    /// `{u32 who}` — a two-way branch writing both flags.
    pub const DECLINE: u32 = 0x0203;
    /// `{u32 who}` — *who reset the trade*; the client compares it to nothing.
    pub const RESET: u32 = 0x0205;
    /// `{u32 item, u32 reason}` — the server refusing one item (an attuned item, in
    /// 24 of the 49 witnesses) — always removed from the SELF list.
    pub const FAILURE: u32 = 0x0207;
    /// *(no payload)* — sixteen bytes of wrapper and opcode, every time.
    pub const CLEAR_ACCEPTANCE: u32 = 0x0208;

    /// All ten in opcode order — the recognition set.
    pub const ALL: [u32; 10] = [
        REGISTER,
        OPEN,
        CLOSE,
        ADD,
        REMOVE,
        ACCEPT,
        DECLINE,
        RESET,
        FAILURE,
        CLEAR_ACCEPTANCE,
    ];
}

/// `TradeListIDEnum` (§3.16.8) — the **side** word of [`TradeEvent::Add`] /
/// [`TradeEvent::Remove`], never on the wire outbound. The mapping is a read out of
/// the two-step `DEC` walk in `Trade::AddItem`/`RemoveItem` — taking each arm's
/// *first* `this`-LEA would report it exactly backwards (§3.17.4).
pub mod side {
    pub const UNDEF: u32 = 0;
    /// Mine — `_self_list`.
    pub const SELF: u32 = 1;
    /// The partner's — `_partner_list`, and the arm that additionally un-queues the
    /// object from destruction.
    pub const PARTNER: u32 = 2;
}

/// One decoded `CM_Trade` inbound event (§3.17.1's table).
#[derive(Debug, Clone, PartialEq)]
pub enum TradeEvent {
    /// `0x01FD` — open the window. `partner` is personalised per recipient (the
    /// party that is *not* you); `initiator` is the asker's id for one side and a
    /// copy of `partner` for the other (221 of 495), so "I started this" must be
    /// computed by comparing against your own id, never read from the word.
    Register {
        initiator: u32,
        partner: u32,
        /// Echoed back verbatim in `0x01FA`; the unit is UNKNOWN.
        stamp: f64,
    },
    /// `0x01FE` — fully dispatched, never witnessed (§3.17.8).
    Open { partner: u32 },
    /// `0x01FF` — close: a fixed local string whatever the reason says.
    Close { reason: u32 },
    /// `0x0200` — one item entered the window on `side`. `slot` is `0` in all
    /// 15,869 captured messages; its meaning is UNKNOWN.
    Add { item: u32, side: u32, slot: u32 },
    /// `0x0201` — fully dispatched, never witnessed; what removes a single item in
    /// retail is a `0x0207`, not this.
    Remove { item: u32, side: u32 },
    /// `0x0202` — `who`'s accept flag was set; `who == 0` **clears** the own flag
    /// (14 of 635).
    Accept { who: u32 },
    /// `0x0203` — `who`'s accept flag was cleared.
    Decline { who: u32 },
    /// `0x0205` — flush both lists and both flags (`Trade::Reset`); `_status` and
    /// `_partner` deliberately survive.
    Reset { who: u32 },
    /// `0x0207` — the server refused `item`; it leaves the SELF list.
    Failure { item: u32, reason: u32 },
    /// `0x0208` — clear the PANEL and touch no `Trade` field (§3.17.6).
    ClearAcceptance,
}

impl TradeEvent {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            TradeEvent::Register { .. } => o::REGISTER,
            TradeEvent::Open { .. } => o::OPEN,
            TradeEvent::Close { .. } => o::CLOSE,
            TradeEvent::Add { .. } => o::ADD,
            TradeEvent::Remove { .. } => o::REMOVE,
            TradeEvent::Accept { .. } => o::ACCEPT,
            TradeEvent::Decline { .. } => o::DECLINE,
            TradeEvent::Reset { .. } => o::RESET,
            TradeEvent::Failure { .. } => o::FAILURE,
            TradeEvent::ClearAcceptance => o::CLEAR_ACCEPTANCE,
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<TradeEvent, CodecError> {
        use self::opcode as o;
        Ok(match op {
            // §3.17.3: the dispatcher pushes four dwords and the handler takes
            // (u32, u32, double) — words three and four are one IEEE-754 value.
            o::REGISTER => TradeEvent::Register {
                initiator: r.u32()?,
                partner: r.u32()?,
                stamp: r.f64()?,
            },
            o::OPEN => TradeEvent::Open { partner: r.u32()? },
            o::CLOSE => TradeEvent::Close { reason: r.u32()? },
            o::ADD => TradeEvent::Add {
                item: r.u32()?,
                side: r.u32()?,
                slot: r.u32()?,
            },
            o::REMOVE => TradeEvent::Remove {
                item: r.u32()?,
                side: r.u32()?,
            },
            o::ACCEPT => TradeEvent::Accept { who: r.u32()? },
            o::DECLINE => TradeEvent::Decline { who: r.u32()? },
            o::RESET => TradeEvent::Reset { who: r.u32()? },
            o::FAILURE => TradeEvent::Failure {
                item: r.u32()?,
                reason: r.u32()?,
            },
            o::CLEAR_ACCEPTANCE => TradeEvent::ClearAcceptance,
            _ => unreachable!("decode() filtered on opcode::ALL"),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            TradeEvent::Register {
                initiator,
                partner,
                stamp,
            } => {
                w.u32(*initiator);
                w.u32(*partner);
                w.f64(*stamp);
            }
            TradeEvent::Open { partner } => w.u32(*partner),
            TradeEvent::Close { reason } => w.u32(*reason),
            TradeEvent::Add { item, side, slot } => {
                w.u32(*item);
                w.u32(*side);
                w.u32(*slot);
            }
            TradeEvent::Remove { item, side } => {
                w.u32(*item);
                w.u32(*side);
            }
            TradeEvent::Accept { who }
            | TradeEvent::Decline { who }
            | TradeEvent::Reset { who } => w.u32(*who),
            TradeEvent::Failure { item, reason } => {
                w.u32(*item);
                w.u32(*reason);
            }
            TradeEvent::ClearAcceptance => {}
        }
    }
}

/// One trade-band message as it arrived: the `WOrderHdr`'s `(iid, sequence)` — the
/// iid being the recipient, which is what the who-branches compare against — and the
/// event. Every message of this band is wrapped (§3.17.1's gate), so unlike bands
/// with a bare member the header is not optional.
#[derive(Debug, Clone, PartialEq)]
pub struct TradeEventMessage {
    pub header: (u32, u32),
    pub event: TradeEvent,
}

impl TradeEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the ten". Recognition is by wrapper **then** opcode —
    /// a bare arrival is not this band, which is what keeps M9's bare `0x0248` (or
    /// any future bare message whose leading word collides) out of this decoder.
    pub fn decode(blob: &[u8]) -> Option<Result<TradeEventMessage, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16"));
        if lead != GAME_EVENT_MAGIC {
            return None;
        }
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if !opcode::ALL.contains(&op) {
            return None;
        }
        let mut r = Reader::new(blob);
        let mut go = || -> Result<TradeEventMessage, CodecError> {
            let _magic = r.u32()?;
            let iid = r.u32()?;
            let seq = r.u32()?;
            let op = r.u32()?;
            Ok(TradeEventMessage {
                header: (iid, seq),
                event: TradeEvent::read(op, &mut r)?,
            })
        };
        let msg = match go() {
            Ok(m) => m,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(msg))
    }

    /// The mirror of [`TradeEventMessage::decode`] — captured bytes come back
    /// exactly, which is the whole `[B]` bar for this band: every field is
    /// fixed-width, so unlike `0x0062` the round trip has no form to remember.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(self.header.0);
        w.u32(self.header.1);
        w.u32(self.event.opcode());
        self.event.write(&mut w);
        w.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(e: TradeEvent, blob_len: usize) {
        let m = TradeEventMessage {
            header: (0x5000_0001, 4),
            event: e.clone(),
        };
        let bytes = m.encode();
        assert_eq!(bytes.len(), blob_len, "{e:?}");
        let back = TradeEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decoded");
        assert_eq!(back, m);
    }

    /// §3.17.1: every one of the ten has exactly one blob size — including the two
    /// with no wire witness, whose layouts are dispatcher reads.
    #[test]
    fn all_ten_round_trip_at_their_single_size() {
        round_trip(
            TradeEvent::Register {
                initiator: 0x5000_0002,
                partner: 0x5000_0002,
                stamp: 3.93e8,
            },
            32,
        );
        round_trip(TradeEvent::Open { partner: 2 }, 20);
        round_trip(TradeEvent::Close { reason: 1105 }, 20);
        round_trip(
            TradeEvent::Add {
                item: 0x9000_0001,
                side: side::SELF,
                slot: 0,
            },
            28,
        );
        round_trip(
            TradeEvent::Remove {
                item: 0x9000_0001,
                side: side::PARTNER,
            },
            24,
        );
        round_trip(TradeEvent::Accept { who: 0 }, 20);
        round_trip(TradeEvent::Decline { who: 7 }, 20);
        round_trip(TradeEvent::Reset { who: 7 }, 20);
        round_trip(
            TradeEvent::Failure {
                item: 0x9000_0001,
                reason: 1062,
            },
            24,
        );
        round_trip(TradeEvent::ClearAcceptance, 16);
    }

    /// §3.17.3: the stamp is ONE eight-byte IEEE-754 value in wire order, at payload
    /// offset 8 — pinned at the byte level.
    #[test]
    fn register_stamp_is_a_double() {
        let m = TradeEventMessage {
            header: (0x5000_0001, 4),
            event: TradeEvent::Register {
                initiator: 1,
                partner: 2,
                stamp: -1.5,
            },
        };
        let bytes = m.encode();
        assert_eq!(f64::from_le_bytes(bytes[24..32].try_into().unwrap()), -1.5);
    }

    /// A bare arrival is not this band, and a truncated or over-long wrapped one is
    /// a failure, not a shrug.
    #[test]
    fn recognition_and_exactness() {
        // Bare: first word is the opcode, no wrapper — None.
        let mut w = Writer::new();
        w.u32(opcode::ADD);
        w.u32(1);
        w.u32(1);
        w.u32(0);
        assert!(TradeEventMessage::decode(&w.into_inner()).is_none());

        // Wrapped 0x0208 with a stray payload word: exact consumption fails.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(0x5000_0001);
        w.u32(4);
        w.u32(opcode::CLEAR_ACCEPTANCE);
        w.u32(9);
        assert!(matches!(
            TradeEventMessage::decode(&w.into_inner()),
            Some(Err(_))
        ));

        // Truncated Add: a decode error.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(0x5000_0001);
        w.u32(4);
        w.u32(opcode::ADD);
        w.u32(1);
        assert!(matches!(
            TradeEventMessage::decode(&w.into_inner()),
            Some(Err(_))
        ));
    }
}

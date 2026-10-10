//! The secure-trade band outbound — `specs/net/messages-outbound.md` §3.16
//! (`CM_Trade`'s six senders) and the `Trade` structure the sixth carries.
//!
//! `CM_Trade` is the most symmetric library in the protocol — six `Event_*` senders
//! answered by ten `DispatchUI_Recv_*` dispatchers with matching names — and the
//! symmetry is a trap: four of the pairs are not mirrors at all. Three §3.16 facts
//! shape everything here:
//!
//! - **Five of the six senders carry a fixed payload and three carry none at all.**
//!   The window's *state* travels the other way; outbound this band is mostly verbs.
//!   The exception, `AcceptTrade`, echoes the client's **entire window** back to the
//!   server in one structure.
//! - **There is no remove-from-trade sender** (§3.16.5). The inbound half has a
//!   `0x0201 RemoveFromTrade`; outbound the only undo is `0x0204 ResetTrade`, which
//!   clears the whole window. This enum has no variant for it because the client has
//!   no message for it.
//! - **The band never carries the swap** (§3.16.6 rule 3). No opcode in either
//!   direction moves an object; the items change hands on §3.8's ordinary answers,
//!   applied by `ac-inventory` — never by anything here.
//!
//! ## The traps, named
//!
//! - **`Trade`'s two item lists are FIRST in the struct and LAST on the wire**
//!   (§3.16.4) — the third structure in the tree with that trap, after `Fellow` and
//!   `AllegianceData`. [`Trade`] declares its fields in **wire** order and records
//!   the struct offsets in doc comments, exactly as [`crate::fellowevents::Fellow`]
//!   does.
//! - **`_stamp` is an `f64`** — one eight-byte IEEE-754 quantity, never two words.
//!   The client copies it out of `0x01FD RegisterTrade` and echoes it back untouched;
//!   what it counts is UNKNOWN and nothing here interprets it.
//! - **`_initiator` is a boolean the client computes** (§3.17.3), not the id it
//!   received. A client that stores the id sends an object id where retail sends 0
//!   or 1 — `ac_world_interact::trade` owns that computation; this struct carries
//!   the word.
//! - **The out-of-sync report is an ordinary `0x01FA`** (§3.16.7): a
//!   default-constructed `Trade` — everything zero, both lists empty, `_stamp`
//!   `-1.0` — not distinguishable from a real accept by opcode, only by content.
//!   [`Trade::out_of_sync_report`] builds it; [`Trade::is_out_of_sync_report`]
//!   recognises it.
//!
//! `0x01FB DeclineTrade` has **two** wire witnesses in 3,685 retail captures — the
//! thinnest capture support of any witnessed opcode in this tree. Its layout is a
//! read (byte-for-byte the `0x01F7` sender with one immediate changed), but two
//! instances is not a domain; the live gate is what exercises it.
//!
//! Verified by `cargo xtask parity trade-action`.

use crate::answers::ContentProfile;
use crate::wire::{CodecError, Reader, Writer};
use ac_types::ObjectId;

/// The six `CM_Trade::Event_*` opcodes (§3.16.1). The band's numeric span has three
/// holes — `0x01F9`, `0x01FC`, `0x0206` — that reach nothing in either direction.
pub mod opcode {
    pub const OPEN: u32 = 0x01F6;
    pub const CLOSE: u32 = 0x01F7;
    pub const ADD: u32 = 0x01F8;
    pub const ACCEPT: u32 = 0x01FA;
    pub const DECLINE: u32 = 0x01FB;
    pub const RESET: u32 = 0x0204;

    /// All six in opcode order — the recognition set the parity walk filters on,
    /// *after* the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 6] = [OPEN, CLOSE, ADD, ACCEPT, DECLINE, RESET];
}

/// `TradeStatusEnum` (§3.16.8) — `Trade::_status`'s vocabulary, the one enum of this
/// band that crosses the wire. Written as a flag set (`0, 1, 2, 4`) though the client
/// only ever stores one value; only `0` and `2` are ever sent.
pub mod status {
    pub const UNDEF: u32 = 0;
    pub const PENDING: u32 = 1;
    pub const OPEN: u32 = 2;
    pub const WAITING_TO_CLOSE: u32 = 4;
}

/// `Trade` (§3.16.4) — the client's whole trade window, echoed to the server inside
/// `0x01FA AcceptTrade` and nowhere else: every inbound dispatcher reads bare `u32`s,
/// so the structure crosses the wire in one direction only.
///
/// **Declared in wire order**, which is not the struct order: in the record the two
/// `PackableList`s sit at `0x04`/`0x14`, ahead of every scalar, and `Trade::Pack`
/// writes the six scalars first and the lists last. A codec that packs the struct in
/// declaration order produces a message of the right length whose every field is in
/// the wrong place.
#[derive(Debug, Clone, PartialEq)]
pub struct Trade {
    /// The other player's object id. Struct offset `0x24`.
    pub partner: u32,
    /// Eight bytes, IEEE-754, loaded with an x87 qword access — one value, never two
    /// words. Copied out of `0x01FD` and echoed untouched; the unit is UNKNOWN, and
    /// `-1.0` marks the out-of-sync report. Struct offset `0x28`.
    pub stamp: f64,
    /// [`status`] — `2 Open` in 330 of 336 captured accepts, `0 Undef` in the six
    /// empty reports. Struct offset `0x30`.
    pub status: u32,
    /// A **boolean**, not an id (§3.17.3): 1 iff this client asked for the trade.
    /// Struct offset `0x34`.
    pub initiator: u32,
    /// This client's accept flag — armed to 1 *before* a genuine accept is sent
    /// (§3.16.6 rule 1). Struct offset `0x38`.
    pub accepted: u32,
    /// The partner's accept flag, as this client believes it. Struct offset `0x3C`.
    pub p_accepted: u32,
    /// What *I* am offering — `PackableList<ContentProfile>`, the same container and
    /// the same eight fixed bytes as §3.8.2's `0x0196 ViewContents`. Struct offset
    /// `0x04`, wire position seventh.
    pub self_list: Vec<ContentProfile>,
    /// What *they* are offering. Struct offset `0x14`, wire position last.
    pub partner_list: Vec<ContentProfile>,
}

impl Trade {
    /// §3.16.7: `NotifyServerThatTradeIsOutOfSync`'s default-constructed `Trade` —
    /// the client's only way of saying "my window and yours disagree". 48 bytes on
    /// the wire, telling itself apart from a real accept by content alone.
    pub fn out_of_sync_report() -> Trade {
        Trade {
            partner: 0,
            stamp: -1.0,
            status: status::UNDEF,
            initiator: 0,
            accepted: 0,
            p_accepted: 0,
            self_list: Vec::new(),
            partner_list: Vec::new(),
        }
    }

    /// The recognition §3.16.7 gives: every field a default and the stamp `-1.0`.
    pub fn is_out_of_sync_report(&self) -> bool {
        self.partner == 0
            && self.stamp == -1.0
            && self.status == status::UNDEF
            && self.initiator == 0
            && self.accepted == 0
            && self.p_accepted == 0
            && self.self_list.is_empty()
            && self.partner_list.is_empty()
    }

    /// `Trade::GetPackSize`: `0x1C` of scalars plus both lists' pack sizes — each
    /// `4 + 8·count`, since `ContentProfile` is fixed-width (§3.16.4).
    pub fn pack_len(&self) -> usize {
        0x1C + (4 + 8 * self.self_list.len()) + (4 + 8 * self.partner_list.len())
    }

    fn read_list(r: &mut Reader<'_>) -> Result<Vec<ContentProfile>, CodecError> {
        let count = r.u32()? as usize;
        // Each element is exactly 8 bytes; check before reserving, as
        // `read_profile_list` does — a bogus count is a lie about the message.
        let need = count.saturating_mul(8);
        if r.remaining() < need {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need,
                have: r.remaining(),
            });
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(ContentProfile {
                iid: r.u32()?,
                container_properties: r.u32()?,
            });
        }
        Ok(items)
    }

    fn write_list(items: &[ContentProfile], w: &mut Writer) {
        w.u32(items.len() as u32);
        for p in items {
            w.u32(p.iid);
            w.u32(p.container_properties);
        }
    }

    /// `Trade::UnPack`'s order — refused below `0x1C` = 28 bytes (the six scalars),
    /// then the two lists.
    pub fn read(r: &mut Reader<'_>) -> Result<Trade, CodecError> {
        Ok(Trade {
            partner: r.u32()?,
            stamp: r.f64()?,
            status: r.u32()?,
            initiator: r.u32()?,
            accepted: r.u32()?,
            p_accepted: r.u32()?,
            self_list: Self::read_list(r)?,
            partner_list: Self::read_list(r)?,
        })
    }

    /// `Trade::Pack`'s order: all six scalars, then the two lists — the wire order
    /// this struct is declared in, NOT the record's memory order.
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.partner);
        w.f64(self.stamp);
        w.u32(self.status);
        w.u32(self.initiator);
        w.u32(self.accepted);
        w.u32(self.p_accepted);
        Self::write_list(&self.self_list, w);
        Self::write_list(&self.partner_list, w);
    }
}

/// One `CM_Trade` action payload (§3.16.1's table). All six are ordinary `0xF7B1`
/// GameActions on queue 3, in [`crate::outbound::GameAction`]'s frame.
#[derive(Debug, Clone, PartialEq)]
pub enum TradeAction {
    /// `0x01F6` — `{partner}`. Reached from exactly one place — the ordinary "use"
    /// gesture aimed at a player — and gated on **peace mode** (§3.16.2); the gate
    /// is `ac_world_interact::trade`'s to enforce, this crate owns bytes.
    Open { partner: ObjectId },
    /// `0x01F7` — no payload; the server knows which trade this session is in. Sent
    /// by the panel being hidden and by the 5.0-unit range handler — never a button.
    Close,
    /// `0x01F8` — `{item, slot}`. `slot` is a client-side panel index, `0` in every
    /// captured message in both directions; what a non-zero value would mean is
    /// UNKNOWN. **No amount, no stack size** — a stack goes in whole or not at all.
    Add { item: ObjectId, slot: u32 },
    /// `0x01FA` — the client's entire window, echoed (§3.16.4) — or, empty, the
    /// out-of-sync report (§3.16.7). The only message in the band with a structure.
    Accept(Trade),
    /// `0x01FB` — no payload. **Two wire witnesses in 3,685 retail captures.**
    Decline,
    /// `0x0204` — no payload. The only wire verb that undoes an add, and it clears
    /// the *whole* window; also the plugin API's one live entry into this band
    /// (`TradeWindow_Clear` calls the sender directly).
    Reset,
}

impl TradeAction {
    pub fn opcode(&self) -> u32 {
        match self {
            TradeAction::Open { .. } => opcode::OPEN,
            TradeAction::Close => opcode::CLOSE,
            TradeAction::Add { .. } => opcode::ADD,
            TradeAction::Accept(_) => opcode::ACCEPT,
            TradeAction::Decline => opcode::DECLINE,
            TradeAction::Reset => opcode::RESET,
        }
    }

    /// The `Event_*` symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            TradeAction::Open { .. } => "OpenTradeNegotiations",
            TradeAction::Close => "CloseTradeNegotiations",
            TradeAction::Add { .. } => "AddToTrade",
            TradeAction::Accept(_) => "AcceptTrade",
            TradeAction::Decline => "DeclineTrade",
            TradeAction::Reset => "ResetTrade",
        }
    }

    /// The whole blob size §3.16.1 pins from each sender's allocation: the five
    /// fixed forms are `OrderHdr(8) + 4 + {0, 4, 8}` — no room for anything else,
    /// which is the byte-level statement of "a reason or who word would have to come
    /// from somewhere the sender does not have" — and `Accept` alone is measured.
    pub fn blob_len(&self) -> usize {
        12 + match self {
            TradeAction::Open { .. } => 4,
            TradeAction::Add { .. } => 8,
            TradeAction::Accept(t) => t.pack_len(),
            TradeAction::Close | TradeAction::Decline | TradeAction::Reset => 0,
        }
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the six.
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<TradeAction, CodecError>> {
        let mut go = || -> Result<Option<TradeAction>, CodecError> {
            Ok(Some(match op {
                opcode::OPEN => TradeAction::Open {
                    partner: ObjectId(r.u32()?),
                },
                opcode::CLOSE => TradeAction::Close,
                opcode::ADD => TradeAction::Add {
                    item: ObjectId(r.u32()?),
                    slot: r.u32()?,
                },
                opcode::ACCEPT => TradeAction::Accept(Trade::read(r)?),
                opcode::DECLINE => TradeAction::Decline,
                opcode::RESET => TradeAction::Reset,
                _ => return Ok(None),
            }))
        };
        match go() {
            Ok(None) => None,
            Ok(Some(a)) => Some(Ok(a)),
            Err(e) => Some(Err(e)),
        }
    }

    /// The sender's own interleaving (§3.16.1): opcode (written by the caller), then
    /// the fixed words, or the whole `Trade` for `Accept`. The payload-less three
    /// write nothing — their senders allocate room for the opcode and stop.
    pub fn write(&self, w: &mut Writer) {
        match self {
            TradeAction::Open { partner } => w.u32(partner.raw()),
            TradeAction::Close | TradeAction::Decline | TradeAction::Reset => {}
            TradeAction::Add { item, slot } => {
                w.u32(item.raw());
                w.u32(*slot);
            }
            TradeAction::Accept(t) => t.write(w),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn action_bytes(payload: ActionPayload) -> Vec<u8> {
        GameAction {
            sequence: 7,
            payload,
        }
        .encode()
        .expect("encodes")
    }

    /// §3.16.1: the five fixed-layout senders produce exactly one blob size each —
    /// the same single-size law the parity walk gates over the corpus.
    #[test]
    fn fixed_senders_have_one_blob_size_each() {
        for (action, len) in [
            (
                TradeAction::Open {
                    partner: ObjectId(0x5000_0001),
                },
                16,
            ),
            (TradeAction::Close, 12),
            (
                TradeAction::Add {
                    item: ObjectId(0x9000_0001),
                    slot: 0,
                },
                20,
            ),
            (TradeAction::Decline, 12),
            (TradeAction::Reset, 12),
        ] {
            assert_eq!(action.blob_len(), len, "{}", action.name());
            let bytes = action_bytes(ActionPayload::Trade(action.clone()));
            assert_eq!(bytes.len(), len, "{}", action.name());
            let back = GameAction::decode(&bytes).expect("decodes");
            assert_eq!(back.payload, ActionPayload::Trade(action));
        }
    }

    /// §3.16.4's trap, pinned at byte offsets: the six scalars come first and the
    /// two lists LAST — the reverse of the record's memory order. With one item on
    /// each side the payload is exactly `partner | stamp(8) | status | initiator |
    /// accepted | p_accepted | count 1 | iid | cp | count 1 | iid | cp`.
    #[test]
    fn trade_lists_are_last_on_the_wire() {
        let t = Trade {
            partner: 0x5000_0002,
            stamp: 4.2e8,
            status: status::OPEN,
            initiator: 1,
            accepted: 1,
            p_accepted: 0,
            self_list: vec![ContentProfile {
                iid: 0x9000_0001,
                container_properties: 0,
            }],
            partner_list: vec![ContentProfile {
                iid: 0x9000_0002,
                container_properties: 0,
            }],
        };
        assert_eq!(t.pack_len(), 0x1C + 12 + 12);
        let bytes = action_bytes(ActionPayload::Trade(TradeAction::Accept(t.clone())));
        assert_eq!(bytes.len(), 12 + 28 + 24);
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(2), opcode::ACCEPT);
        assert_eq!(word(3), 0x5000_0002); // partner FIRST on the wire (struct 0x24)
        let stamp = f64::from_le_bytes(bytes[16..24].try_into().unwrap());
        assert_eq!(stamp, 4.2e8); // one 8-byte quantity at payload offset 4
        assert_eq!(word(6), status::OPEN);
        assert_eq!(word(7), 1); // initiator — a boolean
        assert_eq!(word(8), 1); // accepted
        assert_eq!(word(9), 0); // p_accepted
        assert_eq!(word(10), 1); // self_list count — the lists come LAST
        assert_eq!(word(11), 0x9000_0001);
        assert_eq!(word(12), 0);
        assert_eq!(word(13), 1); // partner_list count
        assert_eq!(word(14), 0x9000_0002);

        let back = GameAction::decode(&bytes).expect("decodes");
        assert_eq!(back.payload, ActionPayload::Trade(TradeAction::Accept(t)));
    }

    /// §3.16.7: the out-of-sync report is 48 bytes of defaults with the stamp
    /// `-1.0`, and it is recognised by content, not by opcode.
    #[test]
    fn out_of_sync_report_is_48_bytes_of_defaults() {
        let t = Trade::out_of_sync_report();
        assert!(t.is_out_of_sync_report());
        assert_eq!(t.pack_len(), 36); // + 12 of frame = the 48-byte minimum blob
        let bytes = action_bytes(ActionPayload::Trade(TradeAction::Accept(t)));
        assert_eq!(bytes.len(), 48);
        let stamp = f64::from_le_bytes(bytes[16..24].try_into().unwrap());
        assert_eq!(stamp, -1.0);
        // A real (armed, stamped) accept is NOT the report.
        let mut real = Trade::out_of_sync_report();
        real.stamp = 3.93e8;
        real.accepted = 1;
        assert!(!real.is_out_of_sync_report());
    }

    /// A truncated Trade (a lying list count) is refused, and the exact-consumption
    /// gate catches a trailing byte.
    #[test]
    fn trade_decode_is_exact() {
        let t = Trade {
            partner: 1,
            stamp: 1.0,
            status: status::OPEN,
            initiator: 0,
            accepted: 1,
            p_accepted: 1,
            self_list: vec![],
            partner_list: vec![],
        };
        let mut bytes = action_bytes(ActionPayload::Trade(TradeAction::Accept(t)));
        // Lie about the self_list count.
        bytes[40] = 9;
        assert!(GameAction::decode(&bytes).is_err());
        bytes[40] = 0;
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        assert!(GameAction::decode(&bytes).is_err());
    }
}

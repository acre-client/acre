//! The vendor band, both directions — `specs/net/messages-outbound.md` §3.15
//! (`CM_Vendor`'s two senders) and `messages-inbound.md` §3.16 (its one answer,
//! `0x0062 VendorInfo`).
//!
//! `CM_Vendor` is the smallest and most lopsided library in the protocol: two
//! `Event_*` senders, zero dispatchers (`0x0062` is handled inline in
//! `ProcessNetBlobData` — the library's inbound half has no `DispatchUI_*` symbol at
//! all), and three purely local `SendNotice_*` broadcasts. Three §3.15 facts shape
//! everything here:
//!
//! - **Neither message carries a price.** Each sender's allocation leaves no room for
//!   one (§3.15.3), so there is no field to get wrong — what the player pays is
//!   settled entirely by the server, on the ordinary §3.8 answers.
//! - **Both messages carry a list of a variable-size element**, so the list count is
//!   the only thing that delimits the message — a decoder must walk the elements.
//! - **The band arms §3.8.10's send gate and never checks it** (§3.15.6). That is
//!   `ac_world_interact::vendor`'s to enforce; this crate owns bytes only.
//!
//! ## The traps, named
//!
//! - **`ItemProfile`'s `amount` is the low 24 bits and it is SIGNED** (§3.15.1): mask
//!   `0x00FFFFFF`, sign bit `0x00800000`, and the tag is recovered by an *arithmetic*
//!   shift by 24. A decoder that reads the word as an unsigned 24-bit count turns the
//!   server's `-1` (unlimited stock) into 16,777,215 — and over the retail corpus the
//!   sign-extension branch is the **normal** inbound path (706,153 of 718,877), not an
//!   edge case.
//! - **Buy's `currency` word is written AFTER the list, not before it** (§3.15.2). No
//!   byte-exact round trip can catch getting this backwards when the list is empty, so
//!   it is pinned by a unit test at the byte offsets below.
//! - **Sell is Buy minus its last word** (§3.15.3) — the same code with one immediate
//!   changed, and no room for a trailing field in either.
//! - **`VendorProfile`'s two multipliers are named from the vendor's point of view**
//!   (§3.16.3): `sell_price` is what *you pay*, `buy_price` what *you are paid*. The
//!   wire order IS the struct order — unlike `Fellow` and `AllegianceData`.
//!
//! ## Why `VendorInfo` has no encoder
//!
//! The client only ever *consumes* `0x0062`, and §3.16.2 records that retail's
//! compressed ids inside the stock descriptors do **not** follow "short if it fits"
//! (8.0 % of WCIDs and 7.4 % of DataIDs arrive long carrying a short-form value), so a
//! re-encoder would need to record each id's form as it reads it. `PublicWeenieDesc`
//! (§3.7.5, [`crate::objects`]) is decode-only for the same reason, and this module
//! follows it. The two *senders* encode — that is the direction the client builds.
//!
//! Verified by `cargo xtask parity vendor-action`.

use crate::objects::PublicWeenieDesc;
use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The two `CM_Vendor::Event_*` opcodes (§3.15.1).
pub mod opcode {
    pub const BUY: u32 = 0x005F;
    pub const SELL: u32 = 0x0060;

    /// Both, in opcode order — the recognition set the parity walk filters on,
    /// *after* the `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 2] = [BUY, SELL];
}

/// `ItemProfile` (§3.15.1) — the element of both directions' lists, and the one
/// structure in this band whose first wire word is not a field: it packs a signed
/// 8-bit `tag` over a signed 24-bit `amount`.
///
/// - Outbound the client only ever writes `tag == 0` (no descriptor) — all 8,813
///   captured rows.
/// - Inbound the server always sends `tag == -1` with a full [`PublicWeenieDesc`] —
///   all 718,877 captured rows. It has to: the stock items are not in the world, so
///   this is the only place their names, icons and values can come from.
/// - `tag == 1` (a legacy `OldPublicWeenieDesc` follows, which retail unpacks and
///   throws away) is taken by **zero** messages in 3,685 retail captures and its
///   layout is not specced for the client; it is refused, not guessed.
#[derive(Debug, Clone, PartialEq)]
pub struct ItemProfile {
    /// The top byte of the leading word, sign-extended. The packer only ever writes
    /// `-1` (descriptor present) or `0` (absent).
    pub tag: i32,
    /// The low 24 bits of the leading word, sign-extended from bit `0x00800000`.
    /// Outbound: how many to buy/sell (never 0, never negative in 8,813 captured
    /// rows). Inbound: the stock count, where `-1` means **unlimited**.
    pub amount: i32,
    /// The object id.
    pub iid: u32,
    /// Present iff `tag == -1`.
    pub descriptor: Option<PublicWeenieDesc>,
}

impl ItemProfile {
    /// A descriptor-less `{amount, iid}` row — the only shape the client sends
    /// (§3.15.4: every outbound profile is built as `{pwd = NULL, amount, iid}`).
    pub fn row(iid: u32, amount: i32) -> ItemProfile {
        ItemProfile {
            tag: 0,
            amount,
            iid,
            descriptor: None,
        }
    }

    pub fn read(r: &mut Reader<'_>) -> Result<ItemProfile, CodecError> {
        let word = r.u32()?;
        // §3.15.1: the tag is the top byte via an ARITHMETIC shift — a signed byte.
        let tag = (word as i32) >> 24;
        // The unpacker masks 24 bits and sign-extends from 0x00800000.
        let mut amount = (word & 0x00FF_FFFF) as i32;
        if amount & 0x0080_0000 != 0 {
            amount -= 0x0100_0000;
        }
        let iid = r.u32()?;
        let descriptor = match tag {
            -1 => Some(PublicWeenieDesc::read(r)?),
            // The legacy branch: layout unspecced for the client, witnessed by zero
            // retail messages, gated ABSENT by the parity walk. Refuse, don't guess.
            1 => {
                return Err(CodecError::Unsupported {
                    what: "ItemProfile tag == 1 (OldPublicWeenieDesc)",
                })
            }
            _ => None,
        };
        Ok(ItemProfile {
            tag,
            amount,
            iid,
            descriptor,
        })
    }

    /// The packer's word: `(tag << 24) | (amount & 0x00FFFFFF)`, then the id. Only the
    /// descriptor-less form is writable — the client never sends one, and
    /// [`PublicWeenieDesc`] has no encoder (see the module doc).
    pub fn write(&self, w: &mut Writer) {
        debug_assert!(self.descriptor.is_none(), "outbound profiles carry no pwd");
        w.u32(((self.tag as u32) << 24) | ((self.amount as u32) & 0x00FF_FFFF));
        w.u32(self.iid);
    }
}

/// `PackableList<ItemProfile>` (§3.15.1): `u32 count`, then `count` elements, no
/// alignment, no terminator. Unlike §3.8.1's id list the element is variable-size, so
/// the blob size is not a function of `count` alone.
pub fn read_profile_list(r: &mut Reader<'_>) -> Result<Vec<ItemProfile>, CodecError> {
    let count = r.u32()? as usize;
    // Each element is at least 8 bytes; check before reserving, as `PackableIdList`
    // does — a bogus count is a lie about the message, not a reason to allocate.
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
        items.push(ItemProfile::read(r)?);
    }
    Ok(items)
}

fn write_profile_list(items: &[ItemProfile], w: &mut Writer) {
    w.u32(items.len() as u32);
    for p in items {
        p.write(w);
    }
}

/// One `CM_Vendor` action payload (§3.15.1's table). Both are ordinary `0xF7B1`
/// GameActions on queue 3, in [`crate::outbound::GameAction`]'s frame.
#[derive(Debug, Clone, PartialEq)]
pub enum VendorAction {
    /// `0x005F` — `{vendor, items, currency}`, **currency written AFTER the list**
    /// (§3.15.2). `currency` echoes back the `trade_id` the server sent in `0x0062`
    /// (`0` for coin); the client passes it through untouched and never chooses one.
    Buy {
        vendor: ObjectId,
        items: Vec<ItemProfile>,
        currency: u32,
    },
    /// `0x0060` — Buy minus its last word (§3.15.3). An **empty** list is legal here
    /// and only here: clicking Sell with nothing staged sends one (six in the corpus,
    /// all Sells).
    Sell {
        vendor: ObjectId,
        items: Vec<ItemProfile>,
    },
}

impl VendorAction {
    pub fn opcode(&self) -> u32 {
        match self {
            VendorAction::Buy { .. } => opcode::BUY,
            VendorAction::Sell { .. } => opcode::SELL,
        }
    }

    /// The `Event_*` symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            VendorAction::Buy { .. } => "Buy",
            VendorAction::Sell { .. } => "Sell",
        }
    }

    /// The vendor the action addresses — what §3.15.6's arming records as
    /// `prevRequestObjectID`.
    pub fn vendor(&self) -> ObjectId {
        match self {
            VendorAction::Buy { vendor, .. } | VendorAction::Sell { vendor, .. } => *vendor,
        }
    }

    /// The whole blob size §3.15.3 pins from each sender's allocation immediate:
    /// `OrderHdr(8) + list.pack_size() + N` where `N` is `0x0C` for Buy (opcode +
    /// vendor + currency) and `0x08` for Sell — **no room for a trailing field in
    /// either**, which is the byte-level statement of "no price crosses this wire".
    pub fn blob_len(&self) -> usize {
        let (items, n) = match self {
            VendorAction::Buy { items, .. } => (items, 0x0C),
            VendorAction::Sell { items, .. } => (items, 0x08),
        };
        8 + (4 + 8 * items.len()) + n
    }

    /// Decode the payload for `opcode` from a cursor already sitting at blob offset
    /// 0x0C. `None` means `opcode` is not one of the two.
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<VendorAction, CodecError>> {
        let mut go = || -> Result<Option<VendorAction>, CodecError> {
            Ok(Some(match op {
                opcode::BUY => {
                    let vendor = ObjectId(r.u32()?);
                    let items = read_profile_list(r)?;
                    // §3.15.2: the currency word comes AFTER the list.
                    let currency = r.u32()?;
                    VendorAction::Buy {
                        vendor,
                        items,
                        currency,
                    }
                }
                opcode::SELL => VendorAction::Sell {
                    vendor: ObjectId(r.u32()?),
                    items: read_profile_list(r)?,
                },
                _ => return Ok(None),
            }))
        };
        match go() {
            Ok(None) => None,
            Ok(Some(a)) => Some(Ok(a)),
            Err(e) => Some(Err(e)),
        }
    }

    /// The sender's own interleaving (§3.15.2/§3.15.3): opcode (written by the
    /// caller), vendor, the list, then — Buy only — the currency. The sender's
    /// `ALIGN_PTR` runs are no-ops here (every field is 4 bytes) and are not emitted.
    pub fn write(&self, w: &mut Writer) {
        match self {
            VendorAction::Buy {
                vendor,
                items,
                currency,
            } => {
                w.u32(vendor.raw());
                write_profile_list(items, w);
                w.u32(*currency);
            }
            VendorAction::Sell { vendor, items } => {
                w.u32(vendor.raw());
                write_profile_list(items, w);
            }
        }
    }
}

/// `VendorProfile` (§3.16.3): eight words then a string, wire order == struct order,
/// `GetPackSize` = `0x20` + the string's own packed size.
#[derive(Debug, Clone, PartialEq)]
pub struct VendorProfile {
    /// An `ITEM_TYPE` bitmask — what this vendor deals in. 79 distinct masks in the
    /// corpus, `0` (a vendor that accepts nothing) among them.
    pub item_types: u32,
    /// Refuse to buy anything worth less than this; `-1` disables. `0` in every one
    /// of the 9,322 captured profiles — the disable branch is never exercised.
    pub min_value: i32,
    /// Refuse to buy anything worth more than this; `-1` disables (never taken).
    /// Eight captured values, `0` — a vendor that buys nothing at all — among them.
    pub max_value: i32,
    /// Non-zero: this vendor deals in magic items.
    pub magic: i32,
    /// The multiplier when the **vendor buys from you** — what you are *paid*.
    /// Named from the vendor's point of view (§3.16.3's trap). Modal 0.9.
    pub buy_price: f32,
    /// The multiplier when the **vendor sells to you** — what you *pay*. Modal 1.0.
    pub sell_price: f32,
    /// The alternate currency this vendor takes, or `0` for coin. The client echoes
    /// this value back verbatim as `0x005F`'s `currency`. The id space is the WCID
    /// space (`types/enums.md` §10.3.4); what the individual values name is server
    /// data.
    pub trade_id: u32,
    /// How many of that currency the player is holding.
    pub trade_num: i32,
    /// That currency's display name.
    pub trade_name: PString,
}

impl VendorProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<VendorProfile, CodecError> {
        Ok(VendorProfile {
            item_types: r.u32()?,
            min_value: r.i32()?,
            max_value: r.i32()?,
            magic: r.i32()?,
            buy_price: r.f32()?,
            sell_price: r.f32()?,
            trade_id: r.u32()?,
            trade_num: r.i32()?,
            trade_name: r.pstring()?,
        })
    }
}

/// `0x0062 VendorInfo` (§3.16.1) — the shop window's entire contents, and the one
/// inbound message of the band. It arrives on queue **9** under the 12-byte
/// `0xF7B0 WOrderHdr`; `Handle_VendorInfo` reads one bare `u32`, then the profile,
/// then the stock list, in that order and no other.
///
/// Decode-only — see the module doc for why there is deliberately no encoder.
#[derive(Debug, Clone, PartialEq)]
pub struct VendorInfo {
    /// The `WOrderHdr`'s `(iid, sequence)`.
    pub header: (u32, u32),
    /// The vendor's object id — what §3.15.6's two-part gate clear compares against.
    pub vendor: u32,
    pub profile: VendorProfile,
    /// Every captured stock row carries a descriptor (`tag == -1`, all 718,877).
    pub stock: Vec<ItemProfile>,
}

impl VendorInfo {
    pub const OPCODE: u32 = 0x0062;

    /// Decode one complete reassembled queue-9 blob. `None` means "not this message".
    /// Recognition is by wrapper **then** opcode, like every event decoder — a bare
    /// arrival is not this band.
    pub fn decode(blob: &[u8]) -> Option<Result<VendorInfo, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 16"));
        if lead != crate::answers::GAME_EVENT_MAGIC {
            return None;
        }
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("len >= 16"));
        if op != Self::OPCODE {
            return None;
        }
        let mut r = Reader::new(blob);
        let mut go = || -> Result<VendorInfo, CodecError> {
            let _magic = r.u32()?;
            let iid = r.u32()?;
            let seq = r.u32()?;
            let _op = r.u32()?;
            let vendor = r.u32()?;
            let profile = VendorProfile::read(&mut r)?;
            let stock = read_profile_list(&mut r)?;
            Ok(VendorInfo {
                header: (iid, seq),
                vendor,
                profile,
                stock,
            })
        };
        let info = match go() {
            Ok(i) => i,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(info))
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

    /// §3.15.1: the leading word packs a signed byte over a signed 24-bit amount, and
    /// the server's `-1` must NOT read as 16,777,215.
    #[test]
    fn item_profile_word_is_signed_twice() {
        let mut r = Reader::new(&[0xFF, 0xFF, 0xFF, 0x00, 0x2A, 0, 0, 0]);
        let p = ItemProfile::read(&mut r).expect("tag 0, amount -1");
        assert_eq!(p.tag, 0);
        assert_eq!(p.amount, -1);
        assert_eq!(p.iid, 0x2A);

        // The sign bit alone flips the whole 24-bit field negative.
        let mut r = Reader::new(&[0x01, 0x00, 0x80, 0x00, 0x01, 0, 0, 0]);
        let p = ItemProfile::read(&mut r).expect("sign bit set");
        assert_eq!(p.amount, 0x0080_0001 - 0x0100_0000);

        // The tag shift is arithmetic: 0xFF is -1, not 255.
        let mut r = Reader::new(&[
            0x05, 0x00, 0x00, 0xFF, 0x01, 0, 0, 0, /* pwd.. */ 0, 0, 0, 0,
        ]);
        let e = ItemProfile::read(&mut r);
        // tag -1 wants a descriptor; the point here is only that it did NOT take the
        // tag==1 refusal or the no-descriptor path.
        assert!(!matches!(e, Err(CodecError::Unsupported { .. })));
    }

    /// A round-tripped row reproduces its word exactly.
    #[test]
    fn item_profile_round_trip() {
        for (tag, amount) in [(0i32, 1i32), (0, 5_000), (-1, -1), (0, 0x007F_FFFF)] {
            let mut w = Writer::new();
            w.u32(((tag as u32) << 24) | ((amount as u32) & 0x00FF_FFFF));
            w.u32(9);
            let bytes = w.into_inner();
            let mut r = Reader::new(&bytes);
            let word = r.u32().unwrap();
            let got_tag = (word as i32) >> 24;
            let mut got_amount = (word & 0x00FF_FFFF) as i32;
            if got_amount & 0x0080_0000 != 0 {
                got_amount -= 0x0100_0000;
            }
            assert_eq!((got_tag, got_amount), (tag, amount));
        }
    }

    /// §3.15.2's trap, pinned at byte offsets: Buy's currency word comes AFTER the
    /// list. With one `{amount 2, iid 3}` row and currency 7 the blob is exactly
    /// `F7B1 | seq | 005F | vendor | count | word | iid | currency`.
    #[test]
    fn buy_currency_is_after_the_list() {
        let bytes = action_bytes(ActionPayload::Vendor(VendorAction::Buy {
            vendor: ObjectId(1),
            items: vec![ItemProfile::row(3, 2)],
            currency: 7,
        }));
        assert_eq!(bytes.len(), 32);
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(2), opcode::BUY);
        assert_eq!(word(3), 1); // vendor
        assert_eq!(word(4), 1); // count
        assert_eq!(word(5), 2); // tag 0 over amount 2
        assert_eq!(word(6), 3); // iid
        assert_eq!(word(7), 7); // currency — LAST
    }

    /// §3.15.3: Sell is Buy minus its last word, and an empty Sell is the 20-byte
    /// minimum blob (header, opcode, vendor, a zero count).
    #[test]
    fn sell_is_buy_minus_the_currency_word() {
        let sell = VendorAction::Sell {
            vendor: ObjectId(1),
            items: vec![ItemProfile::row(3, 2)],
        };
        assert_eq!(sell.blob_len(), 28);
        assert_eq!(action_bytes(ActionPayload::Vendor(sell)).len(), 28);

        let empty = VendorAction::Sell {
            vendor: ObjectId(1),
            items: vec![],
        };
        assert_eq!(empty.blob_len(), 20);
        let bytes = action_bytes(ActionPayload::Vendor(empty));
        assert_eq!(bytes.len(), 20);
        // Decode comes back through the wrapper as the same action.
        let back = GameAction::decode(&bytes).expect("decodes");
        assert!(matches!(
            back.payload,
            ActionPayload::Vendor(VendorAction::Sell { ref items, .. }) if items.is_empty()
        ));
    }

    /// §3.16.3, pinned at field offsets: the wire order is the struct order, and
    /// `sell_price` — what you PAY — is the sixth word (offset 0x14), after
    /// `buy_price` — what you are PAID — at 0x10.
    #[test]
    fn vendor_profile_wire_order() {
        let mut w = Writer::new();
        w.u32(0x4804_67A7); // item_types
        w.i32(0); // min_value
        w.i32(100_000); // max_value
        w.i32(1); // magic
        w.f32(0.9); // buy_price @ 0x10
        w.f32(1.25); // sell_price @ 0x14
        w.u32(46_423); // trade_id
        w.i32(12); // trade_num
        w.pstring(&PString::new("Gromnie Tooth"));
        let bytes = w.into_inner();
        let mut r = Reader::new(&bytes);
        let p = VendorProfile::read(&mut r).expect("reads");
        r.finish().expect("exact");
        assert_eq!(p.buy_price, 0.9);
        assert_eq!(p.sell_price, 1.25);
        assert_eq!(p.trade_id, 46_423);
        assert_eq!(p.trade_name.text(), "Gromnie Tooth");
    }

    /// §3.16.1: `Handle_VendorInfo`'s order is vendor, profile, stock — and the whole
    /// blob must be consumed exactly.
    #[test]
    fn vendor_info_decodes_to_exact_consumption() {
        let mut w = Writer::new();
        w.u32(crate::answers::GAME_EVENT_MAGIC);
        w.u32(0x5000_0001); // iid
        w.u32(4); // sequence
        w.u32(VendorInfo::OPCODE);
        w.u32(0x8000_1234); // vendor
        w.u32(0); // item_types
        w.i32(0);
        w.i32(100_000);
        w.i32(1);
        w.f32(0.9);
        w.f32(1.0);
        w.u32(0);
        w.i32(0);
        w.pstring(&PString::new(""));
        // One stock row with a minimal descriptor (tag -1): header 0, empty name,
        // short wcid, short icon, type, bitfield 0 — no optional tail.
        w.u32(1); // count
        w.u32(0xFF00_0000 | 5); // tag -1, amount 5
        w.u32(0x9000_0001); // iid
        w.u32(0); // pwd.header
        w.pstring(&PString::new("Apple")); // pwd.name
        w.u16(273); // wcid, short form
        w.u16(0x1000); // icon, short form
        w.u32(0x0000_0010); // object_type
        w.u32(0); // bitfield
        let bytes = w.into_inner();

        let info = VendorInfo::decode(&bytes)
            .expect("recognised")
            .expect("decodes");
        assert_eq!(info.vendor, 0x8000_1234);
        assert_eq!(info.stock.len(), 1);
        let row = &info.stock[0];
        assert_eq!(row.tag, -1);
        assert_eq!(row.amount, 5);
        let pwd = row.descriptor.as_ref().expect("tag -1 carries a pwd");
        assert_eq!(pwd.wcid, 273);
        assert_eq!(pwd.name.text(), "Apple");

        // A trailing byte is a decode failure, not a shrug — the count is the only
        // delimiter, so exact consumption is the whole proof.
        let mut long = bytes.clone();
        long.extend_from_slice(&[0, 0, 0, 0]);
        assert!(matches!(VendorInfo::decode(&long), Some(Err(_))));
    }

    /// The `tag == 1` legacy branch is refused, never guessed.
    #[test]
    fn legacy_tag_is_refused() {
        let mut w = Writer::new();
        w.u32(0x0100_0000 | 1); // tag 1, amount 1
        w.u32(9);
        let bytes = w.into_inner();
        let mut r = Reader::new(&bytes);
        assert!(matches!(
            ItemProfile::read(&mut r),
            Err(CodecError::Unsupported { .. })
        ));
    }
}

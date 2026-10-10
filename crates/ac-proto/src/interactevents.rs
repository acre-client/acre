//! The world-interaction band inbound — `specs/net/messages-inbound.md` §3.18: the
//! nine `CM_House` dispatchers and the two `CM_Character` confirmation dispatchers,
//! with the six packed structures they carry.
//!
//! Nothing here moves an object, opens a door, or teleports anyone (§3.18.10): the
//! door swinging is `0xF74B SetState` on the q10 object dispatch, the result of any
//! use is `0x01C7 UseDone`, every teleport lands as `0xF751` + a fresh `0x00A1`,
//! and house storage is M6's ordinary container answers. This band is the housing
//! *paperwork* — terms, clocks, permissions — plus the one message that is the
//! client's entire server-driven dialogue: `0x0274 ConfirmationRequest`, whose
//! `YESNO_CONFIRM` case IS an NPC's line (§3.18.9).
//!
//! ## The traps, named
//!
//! - **`0x0248 UpdateRestrictions` rides NO wrapper** (§3.18.2) — its leading `u32`
//!   is the opcode itself, like `0x0024`/`0x0197` — and, like `0x0197`, it is
//!   sequenced and **unaligned**: a `u8 sequence` at offset 4, then a full `u32`
//!   object id at offset **5**, no pad. A codec that aligns after the byte reads
//!   the object id three bytes late and everything after it is garbage.
//! - **`HousePayment`'s `wcid` is FIRST in the struct and THIRD on the wire**
//!   (§3.18.3) — the fourth structure in the tree whose wire order is not its
//!   memory order, and the worst, because `num` and `paid` are often equal: a
//!   `{wcid, num, paid}` codec produces plausible bytes a same-mistake decoder
//!   reads back correctly. [`HousePayment`] is declared in **wire** order.
//! - **`HouseProfile` is versioned and the version is not on the wire** (§3.18.4):
//!   the dispatcher's virtual `UnPack` pushes the constant 3, so every retail
//!   profile carries all nine words and this codec hard-codes the version-3 layout.
//! - **`HouseData` moves three fields** (§3.18.5): `m_type`/`m_maintenance_free`
//!   are last in memory, third and fourth on the wire; `m_pos` is mid-struct and
//!   LAST on the wire — and it is the flag-less 32-byte [`Position`], not the
//!   flagged `PositionPack`.
//! - **`HAR` and `RestrictionDB` share one version discipline with a trap**
//!   (§3.18.6): a leading dword whose HIGH HALF is zero is not a version — it is
//!   the legacy open-house BOOLEAN, and the `_bitmask`/`_monarch_iid` pair and the
//!   trailing list are then absent. [`AccessHead`] carries the branch. The legacy
//!   branch has zero wire witnesses; retail is always `0x10000002`.
//! - **`0x0271` writes a word AFTER the list** (§3.18.7) — no byte-exact round
//!   trip catches a codec that puts it before the list when the list is empty,
//!   so the unit test pins it on an empty list.
//! - **`0x0226 HouseStatus` and `0x0259 HouseTransaction` reach ONE COMDAT-folded
//!   handler** (§3.18.8): the client does the same thing with both, and what their
//!   words (`1119`, `1121`) *say* is UNKNOWN — string table, not wire.
//!
//! Verified by `cargo xtask parity worldinteract-action`.

use crate::outbound::Position;
use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::tradeevents`] decodes. Ten of the eleven ride it; `0x0248` is bare.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The eleven inbound opcodes (§3.18.1's table).
pub mod opcode {
    /// `{u32 slumlord, HouseProfile}` — a slumlord inspected.
    pub const HOUSE_PROFILE: u32 = 0x021D;
    /// `{HouseData}` — the owner's own terms, clock and location.
    pub const HOUSE_DATA: u32 = 0x0225;
    /// `{u32 status}` — the answer to the login `0x021E` probe (`2` = owns no
    /// house, in 2,587 of 2,775).
    pub const HOUSE_STATUS: u32 = 0x0226;
    /// `{i32 rent_time}` — ONE wire witness.
    pub const UPDATE_RENT_TIME: u32 = 0x0227;
    /// `{PackableList<HousePayment>}`.
    pub const UPDATE_RENT_PAYMENT: u32 = 0x0228;
    /// **Bare** — `{u32 opcode, u8 sequence, u32 object, RestrictionDB}`, the
    /// object id at the UNALIGNED offset 5 (§3.18.2). An *object* update, not part
    /// of the login sequence at all.
    pub const UPDATE_RESTRICTIONS: u32 = 0x0248;
    /// `{HAR}` — who may come in. TWO wire witnesses.
    pub const UPDATE_HAR: u32 = 0x0257;
    /// `{u32 result}` — reaches the SAME COMDAT-folded handler as `0x0226`.
    pub const HOUSE_TRANSACTION: u32 = 0x0259;
    /// `{u32 house_type, PackableList<u32> houses, i32 num_available}` — the
    /// trailing word comes AFTER the list (§3.18.7).
    pub const AVAILABLE_HOUSES: u32 = 0x0271;
    /// `{i32 type, u32 context, String text}` — the question half of the client's
    /// only dialogue machinery; an NPC's line arrives here as a `YESNO_CONFIRM`.
    pub const CONFIRMATION_REQUEST: u32 = 0x0274;
    /// `{i32 type, u32 context}` — a close, not a cancel, usually: only 11 of
    /// 1,143 cancelled a question the client had not answered (§3.18.9).
    pub const CONFIRMATION_DONE: u32 = 0x0276;

    /// All eleven in opcode order — the recognition set.
    pub const ALL: [u32; 11] = [
        HOUSE_PROFILE,
        HOUSE_DATA,
        HOUSE_STATUS,
        UPDATE_RENT_TIME,
        UPDATE_RENT_PAYMENT,
        UPDATE_RESTRICTIONS,
        UPDATE_HAR,
        HOUSE_TRANSACTION,
        AVAILABLE_HOUSES,
        CONFIRMATION_REQUEST,
        CONFIRMATION_DONE,
    ];

    /// The one bare arrival (§3.18.2) — retail's framing. ACE wraps the same
    /// message in a `0xF7B0` game event (`docs/tools/ace/divergences.md` #33),
    /// and both reach the one handler (item HB1): [`super::InteractEventMessage::decode`]
    /// accepts either framing for it.
    pub fn is_bare(op: u32) -> bool {
        op == UPDATE_RESTRICTIONS
    }
    pub fn is_wrapped(op: u32) -> bool {
        ALL.contains(&op) && !is_bare(op)
    }
}

/// `HouseBitmask` (§3.17.9) — `HouseProfile._bitmask` / `HAR._bitmask` bit 0.
/// Observed: `1` ×136 and `3` ×18, so it IS a bitmask and the bits co-occur.
pub mod house_bitmask {
    pub const ACTIVE: u32 = 1;
    pub const REQUIRES_MONARCH: u32 = 2;
}

/// `HousePayment` (§3.18.3) — one line of a price: a thing, how many are required,
/// how many have been handed over. NOT a coin amount; Pyreal (`wcid` 273) is just
/// the most common thing.
///
/// **Declared in wire order, which is not the struct order**: in the record `wcid`
/// is the FIRST member; on the wire it is the THIRD field. The record offsets are
/// in the doc comments, as [`crate::trade::Trade`] does.
#[derive(Debug, Clone, PartialEq)]
pub struct HousePayment {
    /// How many are **required**. Struct offset `0x08`.
    pub num: u32,
    /// How many have been **paid** so far. Struct offset `0x0C`.
    pub paid: u32,
    /// The weenie class of the required item. Struct offset `0x04` — FIRST in
    /// memory, third on the wire.
    pub wcid: u32,
    /// The singular display name.
    pub name: PString,
    /// The plural display name — empty for a mass noun ("Pyreal").
    pub pname: PString,
}

impl HousePayment {
    pub fn read(r: &mut Reader<'_>) -> Result<HousePayment, CodecError> {
        Ok(HousePayment {
            num: r.u32()?,
            paid: r.u32()?,
            wcid: r.u32()?,
            name: r.pstring()?,
            pname: r.pstring()?,
        })
    }
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.num);
        w.u32(self.paid);
        w.u32(self.wcid);
        w.pstring(&self.name);
        w.pstring(&self.pname);
    }
}

/// §3.3's `PackableList<HousePayment>` — `{u32 count, HousePayment…}`.
fn read_payments(r: &mut Reader<'_>) -> Result<Vec<HousePayment>, CodecError> {
    let count = r.u32()? as usize;
    // Each element is at least 20 bytes (three words + two empty strings).
    let need = count.saturating_mul(20);
    if r.remaining() < need {
        return Err(CodecError::Truncated {
            at: r.pos(),
            need,
            have: r.remaining(),
        });
    }
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        items.push(HousePayment::read(r)?);
    }
    Ok(items)
}

fn write_payments(items: &[HousePayment], w: &mut Writer) {
    w.u32(items.len() as u32);
    for p in items {
        p.write(w);
    }
}

/// `HouseProfile` (§3.18.4) — the terms of a house that is for sale, as a slumlord
/// shows them. **Versioned, and the version is not on the wire**: the dispatcher's
/// virtual `UnPack` pushes the constant 3, so every retail profile carries all
/// nine scalars and this codec is the version-3 layout, hard-coded. The version
/// gating still shaped the field order — the groups versions 1, 2 and 3 appended
/// sit *before* the string and the two lists, which is also why `_name` (the THIRD
/// member in memory) is the TENTH field on the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct HouseProfile {
    /// The dwelling id.
    pub id: u32,
    /// The current owner's character id, `0` if unowned.
    pub owner: u32,
    /// [`house_bitmask`].
    pub bitmask: u32,
    /// Minimum character level (`20`/`35`/`50` for types 1/2/3 in every capture).
    pub min_level: i32,
    /// Maximum, `-1` = none.
    pub max_level: i32,
    /// Minimum allegiance rank, `-1` = none. (Version ≥ 1.)
    pub min_alleg_rank: i32,
    /// Maximum, `-1` = none. (Version ≥ 1.)
    pub max_alleg_rank: i32,
    /// Boolean; `0` in all 154 captured — the non-zero branch has no witness.
    /// (Version ≥ 2.)
    pub maintenance_free: i32,
    /// The house type id (§3.17.9: ids measured, names UNKNOWN). (Version ≥ 3.)
    pub house_type: i32,
    /// The owner's character name, empty if unowned — tenth on the wire, third
    /// in memory.
    pub name: PString,
    /// The purchase price, one [`HousePayment`] per item class.
    pub buy: Vec<HousePayment>,
    /// The rent, likewise.
    pub rent: Vec<HousePayment>,
}

impl HouseProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<HouseProfile, CodecError> {
        Ok(HouseProfile {
            id: r.u32()?,
            owner: r.u32()?,
            bitmask: r.u32()?,
            min_level: r.i32()?,
            max_level: r.i32()?,
            min_alleg_rank: r.i32()?,
            max_alleg_rank: r.i32()?,
            maintenance_free: r.i32()?,
            house_type: r.i32()?,
            name: r.pstring()?,
            buy: read_payments(r)?,
            rent: read_payments(r)?,
        })
    }
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.id);
        w.u32(self.owner);
        w.u32(self.bitmask);
        w.i32(self.min_level);
        w.i32(self.max_level);
        w.i32(self.min_alleg_rank);
        w.i32(self.max_alleg_rank);
        w.i32(self.maintenance_free);
        w.i32(self.house_type);
        w.pstring(&self.name);
        write_payments(&self.buy, w);
        write_payments(&self.rent, w);
    }
}

/// `HouseData` (§3.18.5) — the same terms once you own the place, plus where it is
/// and when the clock runs out. **Declared in wire order, which moves three
/// fields**: `m_type`/`m_maintenance_free` are the LAST two members in memory and
/// third/fourth on the wire; `m_pos` sits mid-struct and comes LAST on the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct HouseData {
    /// Unix seconds — when it was bought (`0` if not).
    pub buy_time: u32,
    /// Unix seconds — when the current rent period began.
    pub rent_time: u32,
    /// The house type id.
    pub house_type: i32,
    /// Boolean.
    pub maintenance_free: i32,
    /// The purchase terms.
    pub buy: Vec<HousePayment>,
    /// The rent terms, with `paid` filled in.
    pub rent: Vec<HousePayment>,
    /// The flag-less **32-byte** [`Position`] — the movement form, NOT the flagged
    /// `PositionPack` of §3.7.6. Assume flags here and the whole tail desyncs.
    pub position: Position,
}

impl HouseData {
    pub fn read(r: &mut Reader<'_>) -> Result<HouseData, CodecError> {
        Ok(HouseData {
            buy_time: r.u32()?,
            rent_time: r.u32()?,
            house_type: r.i32()?,
            maintenance_free: r.i32()?,
            buy: read_payments(r)?,
            rent: read_payments(r)?,
            position: Position::read(r)?,
        })
    }
    pub fn write(&self, w: &mut Writer) {
        w.u32(self.buy_time);
        w.u32(self.rent_time);
        w.i32(self.house_type);
        w.i32(self.maintenance_free);
        write_payments(&self.buy, w);
        write_payments(&self.rent, w);
        self.position.write(w);
    }
}

/// The shared leading discipline of `HAR` and `RestrictionDB` (§3.18.6), with the
/// trap carried in the type: **a leading dword whose high half is zero is not a
/// version** — it is the legacy open-house boolean, and the `_bitmask` /
/// `_monarch_iid` pair (and `HAR`'s trailing roommate list) are then absent.
/// Retail always sends `Versioned` at `0x10000002`; the legacy branch has zero
/// wire witnesses and exists here so a decode of one is a representable fact
/// rather than a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessHead {
    /// The old open-house flag, folded into `_bitmask` bit 0 by the client.
    Legacy { open: u32 },
    Versioned {
        version: u32,
        /// Bit 0 = open house ([`house_bitmask`]).
        bitmask: u32,
        /// The monarch whose allegiance is admitted, `0` if none.
        monarch: u32,
    },
}

impl AccessHead {
    /// The literal pinned by `RestrictionDB::Pack`'s only `C7 /0 imm32` store —
    /// and the version retail always sends, for both structures.
    pub const RETAIL_VERSION: u32 = 0x1000_0002;

    fn read(r: &mut Reader<'_>) -> Result<AccessHead, CodecError> {
        let lead = r.u32()?;
        // The TEST EAX,0xFFFF0000 read out of both UnPack bodies (§3.18.6).
        if lead & 0xFFFF_0000 == 0 {
            Ok(AccessHead::Legacy { open: lead })
        } else {
            Ok(AccessHead::Versioned {
                version: lead,
                bitmask: r.u32()?,
                monarch: r.u32()?,
            })
        }
    }
    fn write(&self, w: &mut Writer) {
        match self {
            AccessHead::Legacy { open } => w.u32(*open),
            AccessHead::Versioned {
                version,
                bitmask,
                monarch,
            } => {
                w.u32(*version);
                w.u32(*bitmask);
                w.u32(*monarch);
            }
        }
    }
    /// `HAR`'s trailing roommate list is present iff the version says so.
    fn has_trailing_list(&self) -> bool {
        matches!(self, AccessHead::Versioned { version, .. } if *version >= Self::RETAIL_VERSION)
    }
}

/// One guest-table entry: `{u32 _item_storage_permission, String _char_name}`.
#[derive(Debug, Clone, PartialEq)]
pub struct GuestInfo {
    /// A boolean, like every housing permission word.
    pub item_storage_permission: u32,
    pub char_name: PString,
}

/// `PackableHashTable`'s one-word header — `(table_size << 16) | count`, kept
/// verbatim because a byte-exact re-encode needs the bucket count the reader
/// itself does not (the same rule as [`crate::chatevents`]'s squelch tables).
fn hash_header(r: &mut Reader<'_>) -> Result<(u32, u32), CodecError> {
    let header = r.u32()?;
    let table_size = header >> 16;
    let count = header & 0xFFFF;
    if table_size == 0 && count != 0 {
        return Err(CodecError::Unsupported {
            what: "PackableHashTable header with entries but no buckets",
        });
    }
    Ok((header, count))
}

/// `HAR` (§3.18.6) — the house access record: who may come in.
#[derive(Debug, Clone, PartialEq)]
pub struct Har {
    pub head: AccessHead,
    /// `_guest_table`'s verbatim header word.
    pub guest_header: u32,
    /// `PackableHashTable<u32, GuestInfo>` in wire order — character id → guest.
    pub guests: Vec<(u32, GuestInfo)>,
    /// `_roommate_list` — present on the wire iff the version admits it; must be
    /// empty on a legacy record (the encode writes it only when the head does).
    pub roommates: Vec<u32>,
}

impl Har {
    pub fn read(r: &mut Reader<'_>) -> Result<Har, CodecError> {
        let head = AccessHead::read(r)?;
        let (guest_header, count) = hash_header(r)?;
        let mut guests = Vec::with_capacity(count.min(1024) as usize);
        for _ in 0..count {
            let key = r.u32()?;
            guests.push((
                key,
                GuestInfo {
                    item_storage_permission: r.u32()?,
                    char_name: r.pstring()?,
                },
            ));
        }
        let mut roommates = Vec::new();
        if head.has_trailing_list() {
            let n = r.u32()? as usize;
            let need = n.saturating_mul(4);
            if r.remaining() < need {
                return Err(CodecError::Truncated {
                    at: r.pos(),
                    need,
                    have: r.remaining(),
                });
            }
            for _ in 0..n {
                roommates.push(r.u32()?);
            }
        }
        Ok(Har {
            head,
            guest_header,
            guests,
            roommates,
        })
    }
    pub fn write(&self, w: &mut Writer) {
        self.head.write(w);
        w.u32(self.guest_header);
        for (key, g) in &self.guests {
            w.u32(*key);
            w.u32(g.item_storage_permission);
            w.pstring(&g.char_name);
        }
        if self.head.has_trailing_list() {
            w.u32(self.roommates.len() as u32);
            for id in &self.roommates {
                w.u32(*id);
            }
        }
    }
}

/// `RestrictionDB` (§3.18.6) — `HAR`'s idea attached to an *object*: the same
/// leading discipline, a `PackableHashTable<u32, u32>`, and NO trailing list.
/// Wire-confirmed on 114 retail messages (closing `messages-inbound.md` §5's
/// DERIVED-only item), all at version `0x10000002`, tables of 0–41 entries.
#[derive(Debug, Clone, PartialEq)]
pub struct RestrictionDb {
    pub head: AccessHead,
    /// The table's verbatim header word.
    pub table_header: u32,
    /// Character id → permission word, in wire order.
    pub entries: Vec<(u32, u32)>,
}

impl RestrictionDb {
    pub fn read(r: &mut Reader<'_>) -> Result<RestrictionDb, CodecError> {
        let head = AccessHead::read(r)?;
        let (table_header, count) = hash_header(r)?;
        let need = (count as usize).saturating_mul(8);
        if r.remaining() < need {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need,
                have: r.remaining(),
            });
        }
        let mut entries = Vec::with_capacity(count as usize);
        for _ in 0..count {
            entries.push((r.u32()?, r.u32()?));
        }
        Ok(RestrictionDb {
            head,
            table_header,
            entries,
        })
    }
    pub fn write(&self, w: &mut Writer) {
        self.head.write(w);
        w.u32(self.table_header);
        for (key, v) in &self.entries {
            w.u32(*key);
            w.u32(*v);
        }
    }
}

/// One decoded world-interaction inbound event (§3.18.1's table).
#[derive(Debug, Clone, PartialEq)]
pub enum InteractEvent {
    /// `0x021D` — a slumlord inspected: the terms of a house for sale.
    HouseProfile {
        slumlord: u32,
        profile: HouseProfile,
    },
    /// `0x0225` — the owner's own house.
    HouseData(HouseData),
    /// `0x0226` — the answer to the login probe. What `1119` *says* is UNKNOWN
    /// (the client passes the word to a notice; the text is string-table).
    HouseStatus { status: u32 },
    /// `0x0227` — ONE wire witness.
    UpdateRentTime { rent_time: i32 },
    /// `0x0228` — a fresh rent list, `paid` filled in.
    UpdateRentPayment { payments: Vec<HousePayment> },
    /// `0x0248` — **bare, sequenced, unaligned** (§3.18.2): an object came into
    /// view carrying restrictions. Not part of the login sequence.
    UpdateRestrictions {
        sequence: u8,
        object: u32,
        db: RestrictionDb,
    },
    /// `0x0257` — TWO wire witnesses.
    UpdateHAR(Har),
    /// `0x0259` — same COMDAT-folded handler as `0x0226` (§3.18.8).
    HouseTransaction { result: u32 },
    /// `0x0271` — the trailing word comes AFTER the list and equalled the list
    /// count in all 20 captured; what it adds beyond the count is UNKNOWN.
    AvailableHouses {
        house_type: u32,
        houses: Vec<u32>,
        num_available: i32,
    },
    /// `0x0274` — the question half of the client's only dialogue machinery.
    ConfirmationRequest {
        kind: i32,
        context: u32,
        text: PString,
    },
    /// `0x0276` — a close, not a cancel, usually (§3.18.9).
    ConfirmationDone { kind: i32, context: u32 },
}

impl InteractEvent {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            InteractEvent::HouseProfile { .. } => o::HOUSE_PROFILE,
            InteractEvent::HouseData(_) => o::HOUSE_DATA,
            InteractEvent::HouseStatus { .. } => o::HOUSE_STATUS,
            InteractEvent::UpdateRentTime { .. } => o::UPDATE_RENT_TIME,
            InteractEvent::UpdateRentPayment { .. } => o::UPDATE_RENT_PAYMENT,
            InteractEvent::UpdateRestrictions { .. } => o::UPDATE_RESTRICTIONS,
            InteractEvent::UpdateHAR(_) => o::UPDATE_HAR,
            InteractEvent::HouseTransaction { .. } => o::HOUSE_TRANSACTION,
            InteractEvent::AvailableHouses { .. } => o::AVAILABLE_HOUSES,
            InteractEvent::ConfirmationRequest { .. } => o::CONFIRMATION_REQUEST,
            InteractEvent::ConfirmationDone { .. } => o::CONFIRMATION_DONE,
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<InteractEvent, CodecError> {
        use self::opcode as o;
        Ok(match op {
            o::HOUSE_PROFILE => InteractEvent::HouseProfile {
                slumlord: r.u32()?,
                profile: HouseProfile::read(r)?,
            },
            o::HOUSE_DATA => InteractEvent::HouseData(HouseData::read(r)?),
            o::HOUSE_STATUS => InteractEvent::HouseStatus { status: r.u32()? },
            o::UPDATE_RENT_TIME => InteractEvent::UpdateRentTime {
                rent_time: r.i32()?,
            },
            o::UPDATE_RENT_PAYMENT => InteractEvent::UpdateRentPayment {
                payments: read_payments(r)?,
            },
            // §3.18.2: a byte, then a dword from the odd offset — no pad. The
            // reader never aligns unless asked, which is exactly right here.
            o::UPDATE_RESTRICTIONS => InteractEvent::UpdateRestrictions {
                sequence: r.u8()?,
                object: r.u32()?,
                db: RestrictionDb::read(r)?,
            },
            o::UPDATE_HAR => InteractEvent::UpdateHAR(Har::read(r)?),
            o::HOUSE_TRANSACTION => InteractEvent::HouseTransaction { result: r.u32()? },
            o::AVAILABLE_HOUSES => {
                let house_type = r.u32()?;
                let n = r.u32()? as usize;
                let need = n.saturating_mul(4);
                if r.remaining() < need {
                    return Err(CodecError::Truncated {
                        at: r.pos(),
                        need,
                        have: r.remaining(),
                    });
                }
                let mut houses = Vec::with_capacity(n);
                for _ in 0..n {
                    houses.push(r.u32()?);
                }
                // §3.18.7: the dispatcher reads the UPDATED cursor after the list
                // unpacks — the word is written after the list, not before it.
                InteractEvent::AvailableHouses {
                    house_type,
                    houses,
                    num_available: r.i32()?,
                }
            }
            o::CONFIRMATION_REQUEST => InteractEvent::ConfirmationRequest {
                kind: r.i32()?,
                context: r.u32()?,
                text: r.pstring()?,
            },
            o::CONFIRMATION_DONE => InteractEvent::ConfirmationDone {
                kind: r.i32()?,
                context: r.u32()?,
            },
            _ => unreachable!("decode() filtered on opcode::ALL"),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            InteractEvent::HouseProfile { slumlord, profile } => {
                w.u32(*slumlord);
                profile.write(w);
            }
            InteractEvent::HouseData(hd) => hd.write(w),
            InteractEvent::HouseStatus { status } => w.u32(*status),
            InteractEvent::UpdateRentTime { rent_time } => w.i32(*rent_time),
            InteractEvent::UpdateRentPayment { payments } => write_payments(payments, w),
            InteractEvent::UpdateRestrictions {
                sequence,
                object,
                db,
            } => {
                w.u8(*sequence);
                w.u32(*object);
                db.write(w);
            }
            InteractEvent::UpdateHAR(har) => har.write(w),
            InteractEvent::HouseTransaction { result } => w.u32(*result),
            InteractEvent::AvailableHouses {
                house_type,
                houses,
                num_available,
            } => {
                w.u32(*house_type);
                w.u32(houses.len() as u32);
                for h in houses {
                    w.u32(*h);
                }
                w.i32(*num_available);
            }
            InteractEvent::ConfirmationRequest {
                kind,
                context,
                text,
            } => {
                w.i32(*kind);
                w.u32(*context);
                w.pstring(text);
            }
            InteractEvent::ConfirmationDone { kind, context } => {
                w.i32(*kind);
                w.u32(*context);
            }
        }
    }
}

/// One band message as it arrived: `Some((iid, sequence))` for the ten wrapped in
/// a `WOrderHdr`, `None` for the bare `0x0248` (§3.18.2) — the same shape as
/// [`crate::answers::AnswerMessage`], and for the same reason.
#[derive(Debug, Clone, PartialEq)]
pub struct InteractEventMessage {
    pub header: Option<(u32, u32)>,
    pub event: InteractEvent,
}

impl InteractEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the eleven". Recognition is by wrapper **then**
    /// opcode for the ten, and by the leading `u32` for `0x0248` — a bare
    /// anything-else is simply not this band, and the parity walk's per-opcode
    /// counts are what would expose one existing. A WRAPPED `0x0248` is accepted
    /// too (item HB1, `docs/tools/ace/divergences.md` #33): ACE sends it under a
    /// `0xF7B0` where retail sends it bare, and retail's dispatcher reaches the
    /// same handler either way; the `header` records which framing arrived.
    pub fn decode(blob: &[u8]) -> Option<Result<InteractEventMessage, CodecError>> {
        let (mut r, header) =
            crate::inbound::event_preamble(blob, |o| opcode::ALL.contains(&o), opcode::is_bare)?;
        let op = match r.u32() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let event = match InteractEvent::read(op, &mut r) {
            Ok(a) => a,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(InteractEventMessage { header, event }))
    }

    /// The mirror of [`InteractEventMessage::decode`] — captured bytes come back
    /// exactly: every field is fixed-width or a verbatim-headed container, so the
    /// full round trip is available in this band.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        if let Some((iid, seq)) = self.header {
            w.u32(GAME_EVENT_MAGIC);
            w.u32(iid);
            w.u32(seq);
        }
        w.u32(self.event.opcode());
        self.event.write(&mut w);
        w.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::LandcellId;

    fn wrapped(event: InteractEvent) -> InteractEventMessage {
        InteractEventMessage {
            header: Some((0x5000_0001, 4)),
            event,
        }
    }

    fn roundtrip(m: InteractEventMessage) -> Vec<u8> {
        let bytes = m.encode();
        let back = InteractEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decoded");
        assert_eq!(back, m);
        assert_eq!(back.encode(), bytes, "re-encode not byte-identical");
        bytes
    }

    fn payment(wcid: u32, num: u32, paid: u32) -> HousePayment {
        HousePayment {
            num,
            paid,
            wcid,
            name: PString::new("Pyreal"),
            pname: PString::new(""),
        }
    }

    /// §3.18.3's trap at byte offsets: `num, paid, wcid` on the wire — with
    /// `num == paid` (a fully-paid line), the case where a `{wcid, num, paid}`
    /// codec produces plausible wrong bytes.
    #[test]
    fn house_payment_wire_order_is_num_paid_wcid() {
        let mut w = Writer::new();
        payment(273, 5_000, 5_000).write(&mut w);
        let b = w.into_inner();
        let word = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(0), 5_000); // num FIRST
        assert_eq!(word(1), 5_000); // paid
        assert_eq!(word(2), 273); // wcid THIRD (first in memory)
    }

    /// §3.18.4: the version-3 layout — nine scalars, then the name, then the two
    /// lists; the name is the TENTH field.
    #[test]
    fn house_profile_name_is_tenth_on_the_wire() {
        let hp = HouseProfile {
            id: 0x9000_0001,
            owner: 0,
            bitmask: house_bitmask::ACTIVE,
            min_level: 20,
            max_level: -1,
            min_alleg_rank: -1,
            max_alleg_rank: -1,
            maintenance_free: 0,
            house_type: 1,
            name: PString::new(""),
            buy: vec![payment(273, 5_000, 0)],
            rent: vec![payment(273, 1_000, 0)],
        };
        let bytes = roundtrip(wrapped(InteractEvent::HouseProfile {
            slumlord: 0x5000_0099,
            profile: hp,
        }));
        // 16 header+opcode, 4 slumlord, then the nine scalars = offset 20..56,
        // and the empty name (a 4-byte padded zero length) at 56.
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(3), opcode::HOUSE_PROFILE);
        assert_eq!(word(4), 0x5000_0099);
        assert_eq!(word(5), 0x9000_0001); // _id
        assert_eq!(word(13), 1); // _type is the ninth scalar
        assert_eq!(word(14), 0); // the name, empty, tenth
    }

    /// §3.18.5: `m_type` third, `m_maintenance_free` fourth, the 32-byte flag-less
    /// `Position` LAST.
    #[test]
    fn house_data_moves_three_fields() {
        let hd = HouseData {
            buy_time: 1_000_000,
            rent_time: 1_000_500,
            house_type: 4,
            maintenance_free: 0,
            buy: vec![],
            rent: vec![],
            position: Position {
                objcell: LandcellId(0xA9B4_0015),
                origin: [42.5, -17.25, 0.005],
                quat: [0.6, 0.0, 0.0, -0.8],
            },
        };
        let bytes = roundtrip(wrapped(InteractEvent::HouseData(hd)));
        // 16 + 4 scalars + 2 empty lists + 32 position.
        assert_eq!(bytes.len(), 16 + 16 + 8 + 32);
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(6), 4); // m_type third
        assert_eq!(word(7), 0); // m_maintenance_free fourth
        assert_eq!(word(10), 0xA9B4_0015); // the position starts after the lists
    }

    /// §3.18.6: the retail (versioned) form of both structures round-trips, the
    /// roommate list present for `HAR` and absent for `RestrictionDB`.
    #[test]
    fn har_and_restrictiondb_versioned_roundtrip() {
        let head = AccessHead::Versioned {
            version: AccessHead::RETAIL_VERSION,
            bitmask: 1,
            monarch: 0x5000_0002,
        };
        roundtrip(wrapped(InteractEvent::UpdateHAR(Har {
            head,
            guest_header: (4 << 16) | 1,
            guests: vec![(
                0x5000_0003,
                GuestInfo {
                    item_storage_permission: 1,
                    char_name: PString::new("Validus"),
                },
            )],
            roommates: vec![0x5000_0004, 0x5000_0005],
        })));
    }

    /// §3.18.6's trap: a leading dword with a zero high half is the OLD open-house
    /// boolean — one word, no bitmask, no monarch, no trailing list.
    #[test]
    fn legacy_head_is_one_word() {
        let har = Har {
            head: AccessHead::Legacy { open: 1 },
            guest_header: 0,
            guests: vec![],
            roommates: vec![],
        };
        let bytes = roundtrip(wrapped(InteractEvent::UpdateHAR(har)));
        // 16 + open + empty table header: 24 bytes, nothing else.
        assert_eq!(bytes.len(), 24);
    }

    /// §3.18.2, pinned at byte offsets: `0x0248` is BARE and its object id sits at
    /// the UNALIGNED offset 5, no pad.
    #[test]
    fn update_restrictions_is_bare_and_unaligned() {
        let m = InteractEventMessage {
            header: None,
            event: InteractEvent::UpdateRestrictions {
                sequence: 3,
                object: 0x9000_0001,
                db: RestrictionDb {
                    head: AccessHead::Versioned {
                        version: AccessHead::RETAIL_VERSION,
                        bitmask: 0,
                        monarch: 0,
                    },
                    table_header: 0,
                    entries: vec![],
                },
            },
        };
        let bytes = roundtrip(m);
        assert_eq!(&bytes[0..4], &0x0248u32.to_le_bytes());
        assert_eq!(bytes[4], 3);
        // The object id from offset 5 — a codec that pads reads it 3 bytes late.
        assert_eq!(
            u32::from_le_bytes(bytes[5..9].try_into().unwrap()),
            0x9000_0001
        );
        assert_eq!(bytes.len(), 4 + 1 + 4 + 12 + 4);

        // A WRAPPED 0x0248 — ACE's framing (divergences #33, item HB1) — reaches
        // the same handler, with the header recorded (pre-HB1 this asserted `None`).
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(1);
        w.u32(2);
        w.u32(opcode::UPDATE_RESTRICTIONS);
        w.u8(0);
        w.u32(0x9000_0001);
        w.u32(AccessHead::RETAIL_VERSION);
        w.u32(0);
        w.u32(0);
        w.u32(0);
        let m = InteractEventMessage::decode(&w.into_inner())
            .expect("this band")
            .expect("decodes");
        assert_eq!(m.header, Some((1, 2)));
        assert!(matches!(
            m.event,
            InteractEvent::UpdateRestrictions {
                sequence: 0,
                object: 0x9000_0001,
                ..
            }
        ));
    }

    /// §3.18.7's trap, pinned on the EMPTY list where a round trip alone is blind:
    /// the trailing word comes after the count word, not before it.
    #[test]
    fn available_houses_trailing_word_is_after_the_list() {
        let bytes = roundtrip(wrapped(InteractEvent::AvailableHouses {
            house_type: 2,
            houses: vec![],
            num_available: 0x7777,
        }));
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(4), 2); // house_type
        assert_eq!(word(5), 0); // the empty list's count word
        assert_eq!(word(6), 0x7777); // num_available LAST
    }

    /// §3.18.9: the confirmation pair, and exactness against a stray word.
    #[test]
    fn confirmation_messages_roundtrip_exactly() {
        roundtrip(wrapped(InteractEvent::ConfirmationRequest {
            kind: 7,
            context: 0xBEEF,
            text: PString::new("I can teach you the level one Creature Spells for an L note."),
        }));
        let bytes = roundtrip(wrapped(InteractEvent::ConfirmationDone {
            kind: 7,
            context: 0xBEEF,
        }));
        assert_eq!(bytes.len(), 24);

        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(1);
        w.u32(2);
        w.u32(opcode::CONFIRMATION_DONE);
        w.u32(7);
        w.u32(0xBEEF);
        w.u32(9); // a stray word: exact consumption fails
        assert!(matches!(
            InteractEventMessage::decode(&w.into_inner()),
            Some(Err(_))
        ));
    }
}

//! The fellowship band inbound — `specs/net/messages-inbound.md` §3.14
//! (`CM_Fellowship`'s dispatchers).
//!
//! `CM_Fellowship` owns **exactly seven** `DispatchUI_*` entry points and all seven are
//! here. That is a *read* fact, not an assumption: each opcode has exactly one case in
//! `ProcessNetBlobData` reaching only its own dispatcher, and each dispatcher has
//! exactly one `.text` call site (§6L `[A5]`) — including `0x01C9`, which is dispatched
//! by a **binary-search pivot** rather than a jump-table entry and which `10.1`'s
//! table-only reader therefore called undispatched.
//!
//! **Every one of the seven arrives on queue 9 under a 12-byte `0xF7B0 WOrderHdr`.**
//! Unlike the chat band (§3.13.1) this band has no bare member, and that is a **gate**,
//! not an observation: `0x00A3` and `0x00A4` are *also* outbound opcodes in this same
//! library with different payload meanings ([`crate::fellowship`]), so wrapper + queue
//! is the only thing that tells a departure from a disband request.
//!
//! ## The trap: `Fellow`'s wire order is not its struct order
//!
//! In memory the record runs `_name`, `_level`, `_cp_cache`, `_lum_cache`,
//! `_share_loot`, then the six vitals. **On the wire the two caches come first,
//! `_level` is third, `_share_loot` is the last word, and `_name` — at struct offset
//! `0x04` — is last of all.** A codec that packs the struct in declaration order
//! produces the right *length* and the wrong bytes for eight of the eleven fields, so
//! the length is no defence. [`Fellow`] declares its fields in **wire** order and the
//! struct order is recorded only in the doc comments.
//!
//! `Fellowship`, one section later, is the opposite: its wire order **is** its struct
//! order. That is exactly why both had to be read rather than assumed.
//!
//! ## The ninth field neither client build reads
//!
//! `0x02BE` carries one more container after everything `Fellowship::UnPack` consumes:
//! a `PackableHashTable<String, …>` of quest / access-lock names, `table_size` **32**,
//! 0…17 entries. `Fellowship::UnPack` stops before it and the dispatcher never checks
//! that the blob was fully consumed, so retail silently ignores it. **Because no client
//! code reads it, the binary offers no evidence for its layout**: the 20-byte value is
//! *measured* — the only reading under which all 2,432 full updates consume their
//! message exactly — and its interior is UNKNOWN. It is kept verbatim as
//! [`FellowshipLock::value`] so a re-encode is byte-exact, and named nothing.
//!
//! ## Two messages retail never sends
//!
//! `0x01C9 FellowUpdateDone` and `0x01CA FellowStatsDone` are fully dispatched — a
//! case, an opcode re-check, one `u32` read — and **both handlers are the same folded
//! stub that returns 0**. Neither has a witness anywhere in the corpus. Their word's
//! layout is CONFIRMED and its **meaning UNKNOWN**; they are decoded here rather than
//! left opaque precisely so that the absence stays a gate.
//!
//! What each message *does to the roster* is `ac_social::fellowship`'s (§3.14.5); this
//! crate owns byte layout only.
//!
//! Verified by `cargo xtask parity social-event`.

use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::chatevents`] and [`crate::magicevents`] decode.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The seven `CM_Fellowship` inbound opcodes (§3.14.1's table).
pub mod opcode {
    /// `{u32 fellow}` — **which fellow left**, not a disband flag. The outbound
    /// `0x00A3` of the same library means something else entirely.
    pub const QUIT: u32 = 0x00A3;
    /// `{u32 fellow}` — who was dismissed. Byte-identical handling to [`QUIT`] apart
    /// from the local notice raised.
    pub const DISMISS: u32 = 0x00A4;
    /// `{u32}` — dispatched by a binary-search **pivot**, handled by a folded stub,
    /// and never sent by retail.
    pub const FELLOW_UPDATE_DONE: u32 = 0x01C9;
    /// `{u32}` — the same stub, also never sent.
    pub const FELLOW_STATS_DONE: u32 = 0x01CA;
    /// `{Fellowship}` + a trailing table the client never reads.
    pub const FULL_UPDATE: u32 = 0x02BE;
    /// *(no payload)* — the only payload-less message in the band, in either
    /// direction: 16 bytes of wrapper and opcode, every time.
    pub const DISBAND: u32 = 0x02BF;
    /// `{u32 fellow_id, Fellow, u32 update_type}` — 96.5 % of the inbound band, and
    /// overwhelmingly a vitals stream.
    pub const UPDATE_FELLOW: u32 = 0x02C0;

    /// All seven in opcode order — the recognition set.
    pub const ALL: [u32; 7] = [
        QUIT,
        DISMISS,
        FELLOW_UPDATE_DONE,
        FELLOW_STATS_DONE,
        FULL_UPDATE,
        DISBAND,
        UPDATE_FELLOW,
    ];

    /// §3.14.1: **every** message of this band is wrapped. Stated as a function rather
    /// than a constant so the gate reads the same as the chat band's split does, and so
    /// that a future bare member would have somewhere to be recorded.
    pub fn is_wrapped(_op: u32) -> bool {
        true
    }
}

/// `0x02C0`'s trailing word — how much of the panel to repaint (§3.14.6).
///
/// The vocabulary is read out of the client's own consumer,
/// `gmFellowshipUI::FellowUpdated`, which has three compares and **no compare against
/// 0**: value 0 is defined by its absence. Kept as the raw `u32` on the wire — see
/// `ac_social::vocab::fellow_update_scope` for the naming, which is interpretation and
/// does not belong in a codec.
pub mod update_scope {
    /// No compare against this exists in the panel: it repaints nothing. Never
    /// observed on the wire.
    pub const UNDEF: u32 = 0;
    /// Rebuild the whole panel.
    pub const FULL: u32 = 1;
    /// One member's stats.
    pub const STATS: u32 = 2;
    /// One member's vitals — 108,351 of 110,499 captured messages.
    pub const VITALS: u32 = 3;
}

/// The per-member record (§3.14.3). **Declared in wire order**, which is not the
/// struct order.
///
/// Three fields are write-only from the client's point of view — `cp_cache`,
/// `lum_cache` and `share_loot` are unpacked and never read again by any fellowship
/// code path. They must still round-trip byte-exact. What the two caches are for is
/// **UNKNOWN** (both are almost always zero and nothing in either image reads them);
/// `share_loot` is different and is documented on the field.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fellow {
    /// Struct `0x0C`. 0 in 120,894 of 121,423 captured records. **UNKNOWN.**
    pub cp_cache: u32,
    /// Struct `0x10`. **0 in all 121,423.** UNKNOWN.
    pub lum_cache: u32,
    /// Struct `0x08`. 5…275 over 256 distinct values.
    pub level: u32,
    /// Struct `0x18`.
    pub max_health: u32,
    /// Struct `0x1C`.
    pub max_stamina: u32,
    /// Struct `0x20`.
    pub max_mana: u32,
    /// Struct `0x24`.
    pub current_health: u32,
    /// Struct `0x28`.
    pub current_stamina: u32,
    /// Struct `0x2C`.
    pub current_mana: u32,
    /// Struct `0x14`, and the **last word** on the wire. `{0, 1}` only.
    ///
    /// This is **that fellow's own Share Loot opt-in** — the per-player checkbox
    /// (`PlayerOption 0x11`, published on `CM_Character 0x0005`) echoed back by the
    /// server, per member. 391 of the 1,974 captured multi-member rosters carry a
    /// **mix**, so it cannot be a fellowship-wide flag. The client stores it and does
    /// nothing with it; corpse permission is the server's rule.
    pub share_loot: i32,
    /// Struct `0x04`, and **last of all** on the wire.
    pub name: PString,
}

impl Fellow {
    /// `Fellow::UnPack` refuses any buffer shorter than `0x28` — ten words, i.e.
    /// everything but the name — and returns failure without consuming anything.
    /// There is no upper bound.
    pub const MIN_BYTES: usize = 0x28;

    pub fn read(r: &mut Reader<'_>) -> Result<Fellow, CodecError> {
        if r.remaining() < Self::MIN_BYTES {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need: Self::MIN_BYTES,
                have: r.remaining(),
            });
        }
        Ok(Fellow {
            cp_cache: r.u32()?,
            lum_cache: r.u32()?,
            level: r.u32()?,
            max_health: r.u32()?,
            max_stamina: r.u32()?,
            max_mana: r.u32()?,
            current_health: r.u32()?,
            current_stamina: r.u32()?,
            current_mana: r.u32()?,
            share_loot: r.i32()?,
            name: r.pstring()?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.cp_cache);
        w.u32(self.lum_cache);
        w.u32(self.level);
        w.u32(self.max_health);
        w.u32(self.max_stamina);
        w.u32(self.max_mana);
        w.u32(self.current_health);
        w.u32(self.current_stamina);
        w.u32(self.current_mana);
        w.i32(self.share_loot);
        w.pstring(&self.name);
    }
}

/// `PackableHashTable<K,V>`'s one-word header — `(table_size << 16) | count`, both
/// halves capped at `0x10000` (`types/qualities.md` §3.3, re-read for
/// `PackableHashTable<u32, Fellow>` by §6L `[A8]`). Returns the header **verbatim**
/// alongside the count, because a byte-exact re-encode needs the bucket count the
/// reader itself does not.
fn hash_header(r: &mut Reader<'_>) -> Result<(u32, u32), CodecError> {
    let header = r.u32()?;
    let table_size = header >> 16;
    let count = header & 0xFFFF;
    if table_size > 0x1_0000 || count > 0x1_0000 || (table_size == 0 && count != 0) {
        return Err(CodecError::Unsupported {
            what: "PackableHashTable header out of bounds",
        });
    }
    Ok((header, count))
}

/// The whole fellowship (§3.14.4). Here the wire order **is** the struct order.
///
/// Both hash tables keep their header word and their entry order verbatim, for the
/// reason [`crate::chatevents::SquelchDb`] gives: `table_size` is the sender's bucket
/// count and is not derivable from the entry count, and entries arrive in bucket order,
/// which is not key order. A `BTreeMap` here could not re-encode byte-exact, and
/// byte-exact is the gate.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Fellowship {
    /// The roster's header word, verbatim. `table_size` is **16** in all 2,432
    /// captured full updates.
    pub roster_header: u32,
    /// Object id → member, **in wire order**. 1…9 entries (§3.14.7's cap).
    pub roster: Vec<(u32, Fellow)>,
    pub name: PString,
    /// The leader is a roster member in 2,431 of 2,432 full updates — the client
    /// itself tolerates the exception, so a parity client must not index the roster by
    /// this id without a miss path.
    pub leader: u32,
    pub share_xp: i32,
    /// The server's value, which the client **overwrites** after every roster change
    /// (§3.14.7 rule 2). Kept verbatim; `ac_social::fellowship` recomputes.
    pub even_xp_split: i32,
    pub open_fellow: i32,
    pub locked: i32,
    /// The departed table's header word, verbatim.
    pub departed_header: u32,
    /// `{object id → departure time}`; empty in 2,357 of 2,432, otherwise 1…7 entries.
    pub departed: Vec<(u32, i32)>,
}

impl Fellowship {
    pub fn read(r: &mut Reader<'_>) -> Result<Fellowship, CodecError> {
        let (roster_header, n) = hash_header(r)?;
        let mut roster = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let key = r.u32()?;
            roster.push((key, Fellow::read(r)?));
        }
        let name = r.pstring()?;
        let leader = r.u32()?;
        let share_xp = r.i32()?;
        let even_xp_split = r.i32()?;
        let open_fellow = r.i32()?;
        let locked = r.i32()?;
        let (departed_header, n) = hash_header(r)?;
        let mut departed = Vec::with_capacity(n as usize);
        for _ in 0..n {
            departed.push((r.u32()?, r.i32()?));
        }
        Ok(Fellowship {
            roster_header,
            roster,
            name,
            leader,
            share_xp,
            even_xp_split,
            open_fellow,
            locked,
            departed_header,
            departed,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.roster_header);
        for (k, v) in &self.roster {
            w.u32(*k);
            v.write(w);
        }
        w.pstring(&self.name);
        w.u32(self.leader);
        w.i32(self.share_xp);
        w.i32(self.even_xp_split);
        w.i32(self.open_fellow);
        w.i32(self.locked);
        w.u32(self.departed_header);
        for (k, v) in &self.departed {
            w.u32(*k);
            w.i32(*v);
        }
    }

    /// One member's record, or `None`. A linear scan over a table the client itself
    /// caps at nine.
    pub fn fellow(&self, id: u32) -> Option<&Fellow> {
        self.roster.iter().find(|(k, _)| *k == id).map(|(_, v)| v)
    }
}

/// One entry of the trailing table `0x02BE` carries and **neither client build reads**
/// (§3.14.4).
///
/// The key is a quest / access-lock name (28 distinct strings over the corpus:
/// `FellowshipTest`, `AccessColosseum`, …). The value's shape is **measured, not
/// derived** — 20 bytes is the only length under which every full update consumes
/// exactly — and its interior is **UNKNOWN**, so it is kept as bytes and named nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FellowshipLock {
    pub key: PString,
    /// Twenty opaque bytes. Word 0 is 0 in all 2,251 captured entries; word 3 reads as
    /// a plausible Unix timestamp and words 1–2 as an `f64`. None of that is named
    /// here, because no client code touches it.
    pub value: [u8; FellowshipLock::VALUE_BYTES],
}

impl FellowshipLock {
    /// Measured, not derived. See the struct docs.
    pub const VALUE_BYTES: usize = 20;
}

/// The trailing table itself: a header and its entries, kept verbatim so a re-emit is
/// byte-exact. A parity client must re-emit these bytes and may otherwise ignore them
/// exactly as retail does.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FellowshipLocks {
    /// `table_size` is **32** in all 2,432 captured full updates.
    pub header: u32,
    pub entries: Vec<FellowshipLock>,
}

impl FellowshipLocks {
    pub fn read(r: &mut Reader<'_>) -> Result<FellowshipLocks, CodecError> {
        let (header, n) = hash_header(r)?;
        let mut entries = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let key = r.pstring()?;
            let mut value = [0u8; FellowshipLock::VALUE_BYTES];
            value.copy_from_slice(r.bytes(FellowshipLock::VALUE_BYTES)?);
            entries.push(FellowshipLock { key, value });
        }
        Ok(FellowshipLocks { header, entries })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.header);
        for e in &self.entries {
            w.pstring(&e.key);
            w.bytes(&e.value);
        }
    }
}

/// One `CM_Fellowship` inbound event (§3.14.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FellowEvent {
    /// `0x00A3` — `fellow` left. If it is **your own player id** the fellowship is
    /// gone; there is no separate "you were removed" opcode.
    Quit { fellow: u32 },
    /// `0x00A4` — `fellow` was dismissed, with the same two-branch rule.
    Dismiss { fellow: u32 },
    /// `0x01C9` — never sent by retail; the handler is a folded stub. The word's
    /// meaning is **UNKNOWN**, and it may be ABSENT (§3.14.8.1, A·R242): the
    /// dispatcher reads `[msg+4]` without a length check and discards it, and the
    /// vanilla shard sends this event with no word after every Create. `None` = the
    /// message ended at its opcode (item ED2).
    FellowUpdateDone { unknown: Option<u32> },
    /// `0x01CA` — the same stub, the same UNKNOWN, the same optional word.
    FellowStatsDone { unknown: Option<u32> },
    /// `0x02BE` — replaces the whole fellowship. `locks` is the ninth field the client
    /// never reads; it is `None` only for a message that stops after the fellowship,
    /// which no captured full update does.
    FullUpdate {
        fellowship: Fellowship,
        locks: Option<FellowshipLocks>,
    },
    /// `0x02BF` — destroy the fellowship, unconditionally. No payload to qualify it.
    Disband,
    /// `0x02C0` — add or replace one member. The `Fellow` is replaced whole, never
    /// field-merged, and the mutation happens **even for `update_type` 0**, which the
    /// panel ignores.
    UpdateFellow {
        fellow_id: u32,
        fellow: Fellow,
        update_type: u32,
    },
}

impl FellowEvent {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            FellowEvent::Quit { .. } => o::QUIT,
            FellowEvent::Dismiss { .. } => o::DISMISS,
            FellowEvent::FellowUpdateDone { .. } => o::FELLOW_UPDATE_DONE,
            FellowEvent::FellowStatsDone { .. } => o::FELLOW_STATS_DONE,
            FellowEvent::FullUpdate { .. } => o::FULL_UPDATE,
            FellowEvent::Disband => o::DISBAND,
            FellowEvent::UpdateFellow { .. } => o::UPDATE_FELLOW,
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<FellowEvent, CodecError> {
        use self::opcode as o;
        Ok(match op {
            o::QUIT => FellowEvent::Quit { fellow: r.u32()? },
            o::DISMISS => FellowEvent::Dismiss { fellow: r.u32()? },
            // §3.14.8.1: the word is READ, not REQUIRED.
            o::FELLOW_UPDATE_DONE => FellowEvent::FellowUpdateDone {
                unknown: if r.remaining() >= 4 {
                    Some(r.u32()?)
                } else {
                    None
                },
            },
            o::FELLOW_STATS_DONE => FellowEvent::FellowStatsDone {
                unknown: if r.remaining() >= 4 {
                    Some(r.u32()?)
                } else {
                    None
                },
            },
            o::FULL_UPDATE => {
                let fellowship = Fellowship::read(r)?;
                // The client stops here and never checks that the blob was consumed.
                // This decoder does check, because exact consumption is the layout
                // test — so the ninth field is read verbatim rather than ignored.
                let locks = if r.remaining() > 0 {
                    Some(FellowshipLocks::read(r)?)
                } else {
                    None
                };
                FellowEvent::FullUpdate { fellowship, locks }
            }
            o::DISBAND => FellowEvent::Disband,
            o::UPDATE_FELLOW => FellowEvent::UpdateFellow {
                fellow_id: r.u32()?,
                fellow: Fellow::read(r)?,
                update_type: r.u32()?,
            },
            _ => unreachable!("decode() filtered on opcode::ALL"),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            FellowEvent::Quit { fellow } | FellowEvent::Dismiss { fellow } => w.u32(*fellow),
            FellowEvent::FellowUpdateDone { unknown }
            | FellowEvent::FellowStatsDone { unknown } => {
                if let Some(u) = unknown {
                    w.u32(*u);
                }
            }
            FellowEvent::FullUpdate { fellowship, locks } => {
                fellowship.write(w);
                if let Some(l) = locks {
                    l.write(w);
                }
            }
            FellowEvent::Disband => {}
            FellowEvent::UpdateFellow {
                fellow_id,
                fellow,
                update_type,
            } => {
                w.u32(*fellow_id);
                fellow.write(w);
                w.u32(*update_type);
            }
        }
    }
}

/// One fellowship-band message as it arrived: the wrapper it wore, and the event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FellowEventMessage {
    /// `Some((iid, sequence))`. Every message of this band is wrapped; `None` is
    /// decodable so that a bare arrival can be *counted and failed* rather than
    /// silently rejected as unrecognised.
    pub header: Option<(u32, u32)>,
    pub event: FellowEvent,
}

impl FellowEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the seven". Recognition is by wrapper **then** opcode,
    /// which is what keeps the outbound `0x00A3` / `0x00A4` — `0xF7B1` GameActions with
    /// entirely different payload meanings — from ever reaching this decoder.
    pub fn decode(blob: &[u8]) -> Option<Result<FellowEventMessage, CodecError>> {
        // A bare arrival is not this band. §3.14.1's wrapper column is a gate.
        let (mut r, header) =
            crate::inbound::event_preamble(blob, |o| opcode::ALL.contains(&o), |_| false)?;
        let op = match r.u32() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let event = match FellowEvent::read(op, &mut r) {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(FellowEventMessage { header, event }))
    }

    /// The mirror of [`FellowEventMessage::decode`] — captured bytes come back exactly.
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

    /// §3.14.1's wrapper claim, as a predicate the parity walk gates on.
    pub fn wrapper_is_correct(&self) -> bool {
        self.header.is_some() == opcode::is_wrapped(self.event.opcode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(e: FellowEvent) -> Vec<u8> {
        let m = FellowEventMessage {
            header: Some((0x5000_0001, 4)),
            event: e.clone(),
        };
        let bytes = m.encode();
        let back = FellowEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decoded");
        assert_eq!(back.event, e);
        assert!(back.wrapper_is_correct());
        bytes
    }

    fn a_fellow(name: &str) -> Fellow {
        Fellow {
            cp_cache: 0,
            lum_cache: 0,
            level: 126,
            max_health: 200,
            max_stamina: 210,
            max_mana: 220,
            current_health: 190,
            current_stamina: 205,
            current_mana: 215,
            share_loot: 1,
            name: PString::new(name),
        }
    }

    /// §3.14.1: `0x02BF Disband` is the only payload-less message in the band, in
    /// either direction — 16 bytes, every time.
    #[test]
    fn disband_is_sixteen_bytes() {
        assert_eq!(wrapped(FellowEvent::Disband).len(), 16);
    }

    /// **§3.14.3's trap, pinned at the field offsets.** A byte-exact round trip cannot
    /// see it: a codec that packs the struct in declaration order produces the same
    /// length. What separates the two orders is *where each value lands*.
    ///
    /// The wire order puts the two caches first, `_level` third, `_share_loot` last of
    /// the words and `_name` after everything.
    #[test]
    fn fellow_packs_in_wire_order_not_struct_order() {
        let mut w = Writer::new();
        let f = Fellow {
            cp_cache: 0xAA,
            lum_cache: 0xBB,
            level: 275,
            max_health: 1,
            max_stamina: 2,
            max_mana: 3,
            current_health: 4,
            current_stamina: 5,
            current_mana: 6,
            share_loot: 1,
            name: PString::new("Ib"),
        };
        f.write(&mut w);
        let b = w.into_inner();
        let word = |i: usize| u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(word(0), 0xAA, "cp_cache must lead");
        assert_eq!(word(1), 0xBB, "lum_cache must be second");
        assert_eq!(word(2), 275, "level must be third, not first");
        assert_eq!(word(9), 1, "share_loot must be the LAST word");
        // The name follows the ten words: 40 bytes in.
        assert_eq!(u16::from_le_bytes(b[40..42].try_into().unwrap()), 2);
        assert_eq!(&b[42..44], b"Ib");
        assert_eq!(b.len(), 44);
    }

    /// `Fellow::UnPack` refuses anything shorter than `0x28` before it reads a field.
    #[test]
    fn fellow_refuses_a_short_buffer() {
        let buf = [0u8; Fellow::MIN_BYTES - 1];
        let mut r = Reader::new(&buf);
        assert!(matches!(
            Fellow::read(&mut r),
            Err(CodecError::Truncated { .. })
        ));
        assert_eq!(r.pos(), 0, "the guard must not consume");
    }

    /// §3.14.1: a `0x02C0` is `{u32, Fellow, u32}` — the id leads and the scope trails.
    /// Reading it as `{Fellow, u32, u32}` consumes the same bytes and yields nonsense,
    /// so the offsets are the test.
    #[test]
    fn update_fellow_puts_the_id_first_and_the_scope_last() {
        let b = wrapped(FellowEvent::UpdateFellow {
            fellow_id: 0x5000_00AB,
            fellow: a_fellow("Ib"),
            update_type: update_scope::VITALS,
        });
        // 12 wrapper + 4 opcode, then the id.
        assert_eq!(
            u32::from_le_bytes(b[16..20].try_into().unwrap()),
            0x5000_00AB
        );
        let n = b.len();
        assert_eq!(
            u32::from_le_bytes(b[n - 4..].try_into().unwrap()),
            update_scope::VITALS
        );
    }

    /// §3.14.4: the ninth field round-trips verbatim and its absence is also legal.
    #[test]
    fn full_update_carries_the_table_no_client_reads() {
        let fellowship = Fellowship {
            roster_header: (16 << 16) | 1,
            roster: vec![(0x5000_0001, a_fellow("Ib"))],
            name: PString::new("Fellows"),
            leader: 0x5000_0001,
            share_xp: 1,
            even_xp_split: 1,
            open_fellow: 0,
            locked: 0,
            departed_header: 0,
            departed: vec![],
        };
        let locks = FellowshipLocks {
            header: (32 << 16) | 1,
            entries: vec![FellowshipLock {
                key: PString::new("AccessColosseum"),
                value: [7u8; FellowshipLock::VALUE_BYTES],
            }],
        };
        wrapped(FellowEvent::FullUpdate {
            fellowship: fellowship.clone(),
            locks: Some(locks),
        });
        wrapped(FellowEvent::FullUpdate {
            fellowship,
            locks: None,
        });
    }

    /// An empty roster and an empty departed table are both a single zero word.
    #[test]
    fn empty_tables_are_one_zero_word() {
        let mut w = Writer::new();
        Fellowship::default().write(&mut w);
        let b = w.into_inner();
        // roster header 4 + empty name 4 + leader/share/even/open/locked 20 + departed 4
        assert_eq!(b.len(), 32);
    }

    /// The outbound `0x00A3` is a `0xF7B1` GameAction; nothing bare or otherwise
    /// wrapped may reach this decoder (§3.14.1's gate).
    #[test]
    fn a_bare_blob_is_not_this_band() {
        let mut w = Writer::new();
        w.u32(opcode::QUIT);
        w.u32(0x5000_0001);
        assert!(FellowEventMessage::decode(&w.into_inner()).is_none());
    }

    /// The two messages retail never sends still decode, so that their absence can be
    /// gated rather than merely unobserved.
    #[test]
    fn the_two_never_sent_messages_decode() {
        for e in [
            FellowEvent::FellowUpdateDone { unknown: Some(1) },
            FellowEvent::FellowStatsDone { unknown: Some(2) },
        ] {
            assert_eq!(wrapped(e).len(), 20);
        }
    }
}

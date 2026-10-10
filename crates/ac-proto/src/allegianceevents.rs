//! The allegiance band inbound — `specs/net/messages-inbound.md` §3.15
//! (`CM_Allegiance`'s dispatchers, and the one that has none).
//!
//! Where [`crate::allegiance`] is the protocol's **largest** sender set (twenty-seven),
//! this is one of its smallest dispatcher sets: **four opcodes**, and one of the four
//! has no `DispatchUI_` at all.
//!
//! **`0x0020 AllegianceUpdate` is the finding.** Every other `CM_*` inbound message
//! reaches a `CM_Library::DispatchUI_Name` thunk. `0x0020` does not: its case body
//! *inside* `ProcessNetBlobData` builds the profile on its own stack and calls the
//! handler directly, and there is **no `DispatchUI_AllegianceUpdate` symbol in either
//! build**. A tool that enumerates this band by walking the library's `DispatchUI_*`
//! symbols — which is how the chat and fellowship bands were built — finds three of the
//! four and **misses the one message that carries the whole subsystem's state**.
//!
//! All four arrive **wrapped in a `0xF7B0 WOrderHdr` on queue 9**; nothing in this band
//! arrives bare.
//!
//! ## Three structures, two of whose wire orders are not their struct orders
//!
//! - **[`AllegianceProfile`]** packs its two counts **first** and the hierarchy last,
//!   where the struct puts the hierarchy at offset `0x04`. And the two counts are
//!   *allegiance-wide totals*, **not** the size of the node list: `_total_members`
//!   reaches 37,169 in the corpus while the node list never exceeds 15 records. A
//!   client that sizes its parse from `_total_members` reads off the end.
//! - **[`AllegianceData`]** carries three separate traps: `_cp_cached` and `_cp_tithed`
//!   are **transposed** relative to the struct, five fields are **narrower on the wire**
//!   than in memory (two `u8` and three `u16` where the struct has `u32`s), and `_name`
//!   **trails everything** despite sitting third in the struct.
//! - **[`AllegianceHierarchy`]**'s four broadcast words **interleave**: the wire runs
//!   monarch *time*, monarch *count*, spokes *time*, spokes *count*, where the struct
//!   stores both times then both counts. A codec written from the struct transposes
//!   two of the four.
//!
//! ## Two bitfield flags change the record's LENGTH and one changes a field's TYPE
//!
//! Without `HasPackedLevel` the level is simply absent. Without `HasAllegianceAge` the
//! two time words become a **single IEEE double** which the client `FLD`s and truncates
//! — the same eight bytes, a completely different type. That branch is taken by **0 of
//! 706,980** captured records, so it is the one decode path in the band with no witness
//! at all; it is implemented rather than refused so its absence stays a gate.
//!
//! ## The officer table's header is NOT `PackableHashTable`'s
//!
//! `types/qualities.md` §3.3 states a **16/16** split and every quality table uses it.
//! `PHashTable::StreamPack` uses **top-byte / low-24** instead, and the top byte is an
//! *index into the client's bucket-size table*, not a bucket count. The two agree only
//! by luck. [`officer_header`] is that reader, and §6M `[A8]` checks the **absence** of
//! the 16/16 form in the same body.
//!
//! ## What is not here
//!
//! The tree. The node list is **not** a flat array a client can store as it arrives —
//! it is fed record by record into `AllegianceHierarchy::Add`, whose five rules are the
//! real format (§3.15.7), and the client's own `Pack` is **not the inverse of its
//! `UnPack`** because insertion is at the head of each vassal list. So this module
//! decodes the node list as an **ordered list** and re-encodes it in that order, which
//! is what byte-exactness requires, and `ac_social::allegiance` builds the tree from it
//! as a separate step. The two decode-time mutations of §3.15.6 live there too, for the
//! same reason: a wire struct that mutated its own `bitfield` could not round-trip.
//!
//! Verified by `cargo xtask parity social-event`.

use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8).
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The four `CM_Allegiance` inbound opcodes (§3.15.1's table).
pub mod opcode {
    /// `{u32 reason}` — the client **discards** the word; its meaning is UNKNOWN from
    /// the client. Zero witnesses in the retail partition.
    pub const UPDATE_ABORTED: u32 = 0x0003;
    /// `{u32 rank, AllegianceProfile}` — the subscription answer and the state
    /// carrier. **Handled inline in `ProcessNetBlobData`, with no dispatcher thunk.**
    pub const UPDATE: u32 = 0x0020;
    /// `{u32 character, u32 logged_in}` — printed by looking the id up in the
    /// **stored** tree, and it does **not** update that character's `LoggedIn` flag.
    pub const LOGIN_NOTIFICATION: u32 = 0x027A;
    /// `{u32 character, AllegianceProfile}` — answers `@allegiance info <name>`. It is
    /// **display-only**: the handler prints and throws the profile away.
    pub const INFO_RESPONSE: u32 = 0x027C;

    /// All four in opcode order — the recognition set.
    pub const ALL: [u32; 4] = [UPDATE_ABORTED, UPDATE, LOGIN_NOTIFICATION, INFO_RESPONSE];

    /// §3.15.1: every message of this band is wrapped. A gate, stated as a predicate.
    pub fn is_wrapped(_op: u32) -> bool {
        true
    }
}

/// `AllegianceIndex` — [`AllegianceData::bitfield`]'s five bits (§3.15.6).
///
/// Two of them change the record's length and one changes a field's type, so this is
/// not decoration: it is the parse.
pub mod index {
    /// The character is online. This is what the `*` in the info listing renders.
    pub const LOGGED_IN: u32 = 0x01;
    /// **Never observed set** over 706,980 records.
    pub const UPDATE: u32 = 0x02;
    /// `time_online` is a `u32` and `allegiance_age` is present. Clear it and the two
    /// become a single IEEE double.
    pub const HAS_ALLEGIANCE_AGE: u32 = 0x04;
    /// `level` is present.
    pub const HAS_PACKED_LEVEL: u32 = 0x08;
    /// Set locally at decode time on a record with no level, and cleared on the
    /// monarch after the node loop — both in `ac_social::allegiance`, not here.
    pub const MAY_PASSUP_EXPERIENCE: u32 = 0x10;
}

/// The eleven-rung `AllegianceVersion` ladder (§3.15.4). `Pack` always writes
/// [`NEWEST`], so the client only ever emits version 11 — and every captured profile
/// is version 11, which makes all ten older rungs decodable and **unwitnessed**.
pub mod version {
    /// Adds the now-dead `u32` that version 6 replaces.
    pub const SPOKESPERSON_ADDED: u32 = 1;
    /// Adds the four broadcast words.
    pub const POOLS_ADDED: u32 = 2;
    /// Adds `motd` and `motd_set_by`.
    pub const MOTD_ADDED: u32 = 3;
    /// Adds `chat_room_id`.
    pub const CHAT_ROOM_ID_ADDED: u32 = 4;
    /// Adds **nothing to this structure** — the ban list is only ever a chat answer.
    pub const BANNED_CHARACTERS_ADDED: u32 = 5;
    /// **Replaces** the dead `u32` with the officer table, which is why the two
    /// branches are `if`/`else` and not two `if`s.
    pub const MULTIPLE_ALLEGIANCE_OFFICERS_ADDED: u32 = 6;
    /// Adds `bind_point`.
    pub const BINDSTONES: u32 = 7;
    /// Adds `allegiance_name` and `name_last_set_time`.
    pub const ALLEGIANCE_NAME: u32 = 8;
    /// Adds `officer_titles`.
    pub const OFFICERS_TITLES_ADDED: u32 = 9;
    /// Adds `is_locked`.
    pub const LOCKED_STATE: u32 = 10;
    /// Adds `approved_vassal`. `Newest == ApprovedVassal == 11`.
    pub const APPROVED_VASSAL: u32 = 11;
    /// What `AllegianceHierarchy::Pack` always writes.
    pub const NEWEST: u32 = APPROVED_VASSAL;
}

/// `_time_online` and `_allegiance_age`, whose *shape* is chosen by
/// [`index::HAS_ALLEGIANCE_AGE`] (§3.15.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeOnline {
    /// `HasAllegianceAge` set: two `u32`s. **All 706,980 captured records.**
    Words {
        time_online: u32,
        allegiance_age: u32,
    },
    /// `HasAllegianceAge` clear: the same eight bytes as **one IEEE double**, which
    /// the client `FLD`s and truncates to a long into `_time_online`, leaving
    /// `_allegiance_age` zero.
    ///
    /// Stored as raw bits rather than an `f64` so that the round trip is exact for
    /// every bit pattern including NaNs — this branch has **no wire witness**, so
    /// nothing else pins it. [`TimeOnline::as_f64`] is the value the client sees.
    Double(u64),
}

impl TimeOnline {
    /// The double, for the branch that carries one.
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            TimeOnline::Double(bits) => Some(f64::from_bits(bits)),
            TimeOnline::Words { .. } => None,
        }
    }
}

/// The per-character record (§3.15.6). **Declared in wire order.**
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllegianceData {
    /// Struct `0x04`. A record whose id is 0 is refused by `Add` (§3.15.7 rule 1).
    pub id: u32,
    /// Struct `0x24` — **before** `cp_tithed`, which sits at `0x20`. The transposition
    /// is the trap.
    pub cp_cached: u32,
    /// Struct `0x20`.
    pub cp_tithed: u32,
    /// Struct `0x1C`. See [`index`]. Kept **verbatim**: retail mutates two of its bits
    /// at decode time, and doing that here would break the round trip.
    pub bitfield: u32,
    /// Struct `0x0C`, a `u32` in memory and a **`u8`** on the wire. `{1, 2}` over the
    /// corpus — never 0, never 3.
    pub gender: u8,
    /// Struct `0x10`, a `u32` in memory and a **`u8`** on the wire. Heritage group,
    /// `1`…`11` — exactly the eleven `AllegianceSystem::GetTitle` can name.
    pub hg: u8,
    /// Struct `0x14`, a `u32` in memory and a **`u16`** on the wire. `1`…`10`.
    pub rank: u16,
    /// Struct `0x18`. Present **only if [`index::HAS_PACKED_LEVEL`]**.
    pub level: Option<u32>,
    /// Struct `0x28`, a `u32` in memory and a **`u16`** on the wire. ≤ 419 observed,
    /// under `AllegianceSystem::MaxEffectiveLoyalty` = 582.
    pub loyalty: u16,
    /// Struct `0x2C`, a `u32` in memory and a **`u16`** on the wire. ≤ 531 observed.
    pub leadership: u16,
    /// Struct `0x30` / `0x34` — one field or two, by [`index::HAS_ALLEGIANCE_AGE`].
    pub time_online: TimeOnline,
    /// Struct `0x08`, and **last of all** on the wire. 2–32 bytes.
    pub name: PString,
}

impl AllegianceData {
    /// `AllegianceData::UnPack` refuses a record shorter than `0x20` — the short
    /// form's minimum — before it reads anything.
    pub const MIN_BYTES: usize = 0x20;

    /// Is `bit` (an [`index`] constant) set in the **wire** bitfield?
    ///
    /// This is the value as it arrived. The two decode-time mutations of §3.15.6 are
    /// applied by `ac_social::allegiance` when it builds the tree, which is where the
    /// client's own in-memory state lives.
    pub fn has(&self, bit: u32) -> bool {
        self.bitfield & bit != 0
    }

    pub fn read(r: &mut Reader<'_>) -> Result<AllegianceData, CodecError> {
        if r.remaining() < Self::MIN_BYTES {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need: Self::MIN_BYTES,
                have: r.remaining(),
            });
        }
        let id = r.u32()?;
        let cp_cached = r.u32()?;
        let cp_tithed = r.u32()?;
        let bitfield = r.u32()?;
        let gender = r.u8()?;
        let hg = r.u8()?;
        let rank = r.u16()?;
        let level = if bitfield & index::HAS_PACKED_LEVEL != 0 {
            Some(r.u32()?)
        } else {
            None
        };
        let loyalty = r.u16()?;
        let leadership = r.u16()?;
        let time_online = if bitfield & index::HAS_ALLEGIANCE_AGE != 0 {
            TimeOnline::Words {
                time_online: r.u32()?,
                allegiance_age: r.u32()?,
            }
        } else {
            TimeOnline::Double(r.u64()?)
        };
        let name = r.pstring()?;
        Ok(AllegianceData {
            id,
            cp_cached,
            cp_tithed,
            bitfield,
            gender,
            hg,
            rank,
            level,
            loyalty,
            leadership,
            time_online,
            name,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.id);
        w.u32(self.cp_cached);
        w.u32(self.cp_tithed);
        w.u32(self.bitfield);
        w.u8(self.gender);
        w.u8(self.hg);
        w.u16(self.rank);
        if let Some(l) = self.level {
            w.u32(l);
        }
        w.u16(self.loyalty);
        w.u16(self.leadership);
        match self.time_online {
            TimeOnline::Words {
                time_online,
                allegiance_age,
            } => {
                w.u32(time_online);
                w.u32(allegiance_age);
            }
            TimeOnline::Double(bits) => w.u64(bits),
        }
        w.pstring(&self.name);
    }
}

/// A `Position` as `types/qualities.md` §3.3 defines it: an objcell id and a `Frame`,
/// **32 bytes, no flags**. Version 7 `Bindstones` adds one to the hierarchy header.
///
/// Re-stated here rather than borrowed because the dependency runs the other way —
/// `ac-object` sits *on* `ac-proto`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BindPoint {
    pub objcell_id: u32,
    pub origin: [f32; 3],
    /// `(w, x, y, z)`.
    pub quat: [f32; 4],
}

impl BindPoint {
    pub const BYTES: usize = 32;

    pub fn read(r: &mut Reader<'_>) -> Result<BindPoint, CodecError> {
        Ok(BindPoint {
            objcell_id: r.u32()?,
            origin: [r.f32()?, r.f32()?, r.f32()?],
            quat: [r.f32()?, r.f32()?, r.f32()?, r.f32()?],
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.objcell_id);
        for v in self.origin {
            w.f32(v);
        }
        for v in self.quat {
            w.f32(v);
        }
    }
}

/// `PHashTable`'s header — **`bucket_size_index << 24 | count`**, the count in the
/// **low 24 bits** (§3.15.5).
///
/// This is *not* `types/qualities.md` §3.3's 16/16 `PackableHashTable` split, and the
/// difference is catastrophic rather than cosmetic: the two agree only when the
/// writer's bucket count happens to be a multiple of 256. The top byte takes two values
/// over the corpus — `1` and `0x40` — neither of which is a bucket count.
///
/// Returns the header verbatim beside the count, because a byte-exact re-encode needs
/// the top byte the reader itself does not use.
fn officer_header(r: &mut Reader<'_>) -> Result<(u32, u32), CodecError> {
    let header = r.u32()?;
    let count = header & 0x00FF_FFFF;
    // The officer table is empty in every captured profile and the officer level space
    // is three values; a count that cannot fit the remaining bytes is a mis-frame.
    if count as usize * 8 > r.remaining() {
        return Err(CodecError::Unsupported {
            what: "PHashTable officer count exceeds the message",
        });
    }
    Ok((header, count))
}

/// The version-gated header and the pre-order node list (§3.15.4).
///
/// The node list is kept as an **ordered** list of `(patron, record)` because the
/// client's own `Pack` is not the inverse of its `UnPack` (§3.15.7 rule 5 inserts at
/// the head of each vassal list, so re-packing a tree reverses every sibling run). The
/// tree is built separately, by `ac_social::allegiance`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AllegianceHierarchy {
    /// `version << 16 | node_count`, verbatim. The node count is the **low 16 bits**.
    pub header: u32,
    /// Version ≥ 6: the officer table's header word, verbatim (see [`officer_header`]).
    /// Zero, and not on the wire, below that rung — which is the version's job to say,
    /// so this is a plain word rather than an `Option` that could disagree with it.
    pub officers_header: u32,
    /// Version ≥ 6: `{character id → officer level}`, in wire order. **Empty in all
    /// 131,980 captured profiles**, so the entry form is unwitnessed.
    pub officers: Vec<(u32, u32)>,
    /// Version 1…5 only: the `u32` version 6 replaces. The client skips it and never
    /// stores it; it is kept so an old-version message could re-encode. **Unwitnessed.**
    pub obsolete: u32,
    /// Version ≥ 9: a `PSmartArray<PStringBase<char>>` — a plain `u32` count then that
    /// many strings. No header split, no bucket byte. Empty in all captured profiles.
    pub officer_titles: Vec<PString>,
    /// Version ≥ 2, **interleaved**: monarch time, monarch count, spokes time, spokes
    /// count. The struct stores both times then both counts.
    pub monarch_broadcast_time: u32,
    pub monarch_broadcasts_today: u32,
    pub spokes_broadcast_time: u32,
    pub spokes_broadcasts_today: u32,
    /// Version ≥ 3.
    pub motd: PString,
    /// Version ≥ 3.
    pub motd_set_by: PString,
    /// Version ≥ 4. Non-zero in 128,286 of 131,980 captured profiles.
    pub chat_room_id: u32,
    /// Version ≥ 7. Zeroed, and not on the wire, below that rung.
    pub bind_point: BindPoint,
    /// Version ≥ 8. 0–31 bytes, empty in 43,268 captured profiles.
    pub allegiance_name: PString,
    /// Version ≥ 8.
    pub name_last_set_time: u32,
    /// Version ≥ 10. `0` in all captured profiles.
    pub is_locked: u32,
    /// Version ≥ 11. Zero in all captured profiles.
    pub approved_vassal: u32,
    /// The node list in **wire order**, which §3.15.7 proves is a pre-order
    /// depth-first traversal. The **first record carries no patron word** — the count
    /// of `u32` prefixes is `node_count - 1`, not `node_count`, and getting that wrong
    /// shifts every subsequent field by four bytes.
    pub nodes: Vec<(Option<u32>, AllegianceData)>,
}

impl AllegianceHierarchy {
    /// The version half of the header word.
    pub fn version(&self) -> u32 {
        self.header >> 16
    }

    /// The node count — the **low 16 bits**.
    pub fn node_count(&self) -> u32 {
        self.header & 0xFFFF
    }

    pub fn read(r: &mut Reader<'_>) -> Result<AllegianceHierarchy, CodecError> {
        let header = r.u32()?;
        let v = header >> 16;
        let count = header & 0xFFFF;

        let mut h = AllegianceHierarchy {
            header,
            ..Default::default()
        };

        // Version 6 REPLACES the dead u32 rather than appending, which is why these
        // are if/else and not two ifs.
        if v >= version::MULTIPLE_ALLEGIANCE_OFFICERS_ADDED {
            let (oh, n) = officer_header(r)?;
            h.officers_header = oh;
            for _ in 0..n {
                h.officers.push((r.u32()?, r.u32()?));
            }
        } else if v >= version::SPOKESPERSON_ADDED {
            h.obsolete = r.u32()?;
        }
        if v >= version::OFFICERS_TITLES_ADDED {
            let n = r.u32()?;
            if n as usize * 2 > r.remaining() {
                return Err(CodecError::Unsupported {
                    what: "officer-title count exceeds the message",
                });
            }
            for _ in 0..n {
                h.officer_titles.push(r.pstring()?);
            }
        }
        if v >= version::POOLS_ADDED {
            h.monarch_broadcast_time = r.u32()?;
            h.monarch_broadcasts_today = r.u32()?;
            h.spokes_broadcast_time = r.u32()?;
            h.spokes_broadcasts_today = r.u32()?;
        }
        if v >= version::MOTD_ADDED {
            h.motd = r.pstring()?;
            h.motd_set_by = r.pstring()?;
        }
        if v >= version::CHAT_ROOM_ID_ADDED {
            h.chat_room_id = r.u32()?;
        }
        if v >= version::BINDSTONES {
            h.bind_point = BindPoint::read(r)?;
        }
        if v >= version::ALLEGIANCE_NAME {
            h.allegiance_name = r.pstring()?;
            h.name_last_set_time = r.u32()?;
        }
        if v >= version::LOCKED_STATE {
            h.is_locked = r.u32()?;
        }
        if v >= version::APPROVED_VASSAL {
            h.approved_vassal = r.u32()?;
        }

        for i in 0..count {
            // The FIRST record carries no patron word. This is the single most likely
            // way to mis-parse the message (§3.15.7 rule 2).
            let patron = if i == 0 { None } else { Some(r.u32()?) };
            h.nodes.push((patron, AllegianceData::read(r)?));
        }
        Ok(h)
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.header);
        let v = self.version();
        if v >= version::MULTIPLE_ALLEGIANCE_OFFICERS_ADDED {
            w.u32(self.officers_header);
            for (id, level) in &self.officers {
                w.u32(*id);
                w.u32(*level);
            }
        } else if v >= version::SPOKESPERSON_ADDED {
            w.u32(self.obsolete);
        }
        if v >= version::OFFICERS_TITLES_ADDED {
            w.u32(self.officer_titles.len() as u32);
            for t in &self.officer_titles {
                w.pstring(t);
            }
        }
        if v >= version::POOLS_ADDED {
            w.u32(self.monarch_broadcast_time);
            w.u32(self.monarch_broadcasts_today);
            w.u32(self.spokes_broadcast_time);
            w.u32(self.spokes_broadcasts_today);
        }
        if v >= version::MOTD_ADDED {
            w.pstring(&self.motd);
            w.pstring(&self.motd_set_by);
        }
        if v >= version::CHAT_ROOM_ID_ADDED {
            w.u32(self.chat_room_id);
        }
        if v >= version::BINDSTONES {
            self.bind_point.write(w);
        }
        if v >= version::ALLEGIANCE_NAME {
            w.pstring(&self.allegiance_name);
            w.u32(self.name_last_set_time);
        }
        if v >= version::LOCKED_STATE {
            w.u32(self.is_locked);
        }
        if v >= version::APPROVED_VASSAL {
            w.u32(self.approved_vassal);
        }
        for (patron, data) in &self.nodes {
            if let Some(p) = patron {
                w.u32(*p);
            }
            data.write(w);
        }
    }
}

/// The profile (§3.15.3). **The two counts pack first and the hierarchy last.**
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AllegianceProfile {
    /// An **allegiance-wide** total, not a node count — it reaches 37,169 over the
    /// corpus against a node list that never exceeds 15.
    pub total_members: u32,
    /// Likewise allegiance-wide.
    pub total_vassals: u32,
    pub hierarchy: AllegianceHierarchy,
}

impl AllegianceProfile {
    pub fn read(r: &mut Reader<'_>) -> Result<AllegianceProfile, CodecError> {
        Ok(AllegianceProfile {
            total_members: r.u32()?,
            total_vassals: r.u32()?,
            hierarchy: AllegianceHierarchy::read(r)?,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.total_members);
        w.u32(self.total_vassals);
        self.hierarchy.write(w);
    }
}

/// One `CM_Allegiance` inbound event (§3.15.1).
#[derive(Debug, Clone, PartialEq)]
pub enum AllegianceEvent {
    /// `0x0003` — the client passes the word to a notice whose only listener ignores
    /// it. **UNKNOWN**, and zero witnesses.
    UpdateAborted { reason: u32 },
    /// `0x0020` — the state carrier. `rank` is your own rank in the allegiance; the
    /// panel ignores it and re-reads the rank from your own node instead (the two
    /// agree in 55,380 of 55,384 measured profiles, and the four disagreements are
    /// real and unexplained).
    Update {
        rank: u32,
        profile: AllegianceProfile,
    },
    /// `0x027A` — `{character, logged_in}`. Rendered by looking the id up in the
    /// **stored** tree, so it shows nothing for a character the last `0x0020` did not
    /// carry, and it does **not** refresh that character's `LoggedIn` bit.
    LoginNotification { character: u32, logged_in: u32 },
    /// `0x027C` — **display-only.** The handler prints the character's patron and
    /// vassals and throws the profile away; it does not replace the stored tree.
    InfoResponse {
        character: u32,
        profile: AllegianceProfile,
    },
}

impl AllegianceEvent {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            AllegianceEvent::UpdateAborted { .. } => o::UPDATE_ABORTED,
            AllegianceEvent::Update { .. } => o::UPDATE,
            AllegianceEvent::LoginNotification { .. } => o::LOGIN_NOTIFICATION,
            AllegianceEvent::InfoResponse { .. } => o::INFO_RESPONSE,
        }
    }

    /// The profile this event carries, for the two that carry one. **Only `0x0020`'s
    /// replaces the stored tree** — `0x027C`'s is display-only — so a caller must not
    /// treat these alike; `ac_social::allegiance::AllegianceModel` is where that
    /// distinction is enforced.
    pub fn profile(&self) -> Option<&AllegianceProfile> {
        match self {
            AllegianceEvent::Update { profile, .. }
            | AllegianceEvent::InfoResponse { profile, .. } => Some(profile),
            _ => None,
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<AllegianceEvent, CodecError> {
        use self::opcode as o;
        Ok(match op {
            o::UPDATE_ABORTED => AllegianceEvent::UpdateAborted { reason: r.u32()? },
            o::UPDATE => AllegianceEvent::Update {
                rank: r.u32()?,
                profile: AllegianceProfile::read(r)?,
            },
            o::LOGIN_NOTIFICATION => AllegianceEvent::LoginNotification {
                character: r.u32()?,
                logged_in: r.u32()?,
            },
            o::INFO_RESPONSE => AllegianceEvent::InfoResponse {
                character: r.u32()?,
                profile: AllegianceProfile::read(r)?,
            },
            _ => unreachable!("decode() filtered on opcode::ALL"),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            AllegianceEvent::UpdateAborted { reason } => w.u32(*reason),
            AllegianceEvent::Update { rank, profile } => {
                w.u32(*rank);
                profile.write(w);
            }
            AllegianceEvent::LoginNotification {
                character,
                logged_in,
            } => {
                w.u32(*character);
                w.u32(*logged_in);
            }
            AllegianceEvent::InfoResponse { character, profile } => {
                w.u32(*character);
                profile.write(w);
            }
        }
    }
}

/// One allegiance-band message as it arrived.
#[derive(Debug, Clone, PartialEq)]
pub struct AllegianceEventMessage {
    /// `Some((iid, sequence))`. Every message of this band is wrapped.
    pub header: Option<(u32, u32)>,
    pub event: AllegianceEvent,
}

impl AllegianceEventMessage {
    /// Decode one complete reassembled queue-9 blob. `None` means "not one of the
    /// four". Recognition is by wrapper **then** opcode.
    pub fn decode(blob: &[u8]) -> Option<Result<AllegianceEventMessage, CodecError>> {
        if blob.len() < 16 {
            return None;
        }
        let lead = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 4"));
        if lead != GAME_EVENT_MAGIC {
            return None;
        }
        let op = u32::from_le_bytes(blob[12..16].try_into().expect("checked"));
        if !opcode::ALL.contains(&op) {
            return None;
        }
        let mut r = Reader::new(blob);
        let _magic = r.u32().ok()?;
        let iid = r.u32().ok()?;
        let seq = r.u32().ok()?;
        let _op = r.u32().ok()?;
        let event = match AllegianceEvent::read(op, &mut r) {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(AllegianceEventMessage {
            header: Some((iid, seq)),
            event,
        }))
    }

    /// The mirror of [`AllegianceEventMessage::decode`].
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

    /// §3.15.1's wrapper claim, as a predicate the parity walk gates on.
    pub fn wrapper_is_correct(&self) -> bool {
        self.header.is_some() == opcode::is_wrapped(self.event.opcode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a_record(id: u32, bitfield: u32) -> AllegianceData {
        AllegianceData {
            id,
            cp_cached: 111,
            cp_tithed: 222,
            bitfield,
            gender: 1,
            hg: 3,
            rank: 7,
            level: (bitfield & index::HAS_PACKED_LEVEL != 0).then_some(126),
            loyalty: 419,
            leadership: 531,
            time_online: if bitfield & index::HAS_ALLEGIANCE_AGE != 0 {
                TimeOnline::Words {
                    time_online: 5_000,
                    allegiance_age: 6_000,
                }
            } else {
                TimeOnline::Double(f64::to_bits(5_000.0))
            },
            name: PString::new("Ib"),
        }
    }

    fn round_trip(e: AllegianceEvent) -> Vec<u8> {
        let m = AllegianceEventMessage {
            header: Some((0x5000_0001, 9)),
            event: e.clone(),
        };
        let bytes = m.encode();
        let back = AllegianceEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decoded");
        assert_eq!(back.event, e);
        assert!(back.wrapper_is_correct());
        bytes
    }

    /// **§3.15.6's traps, pinned at the field offsets.** A byte-exact round trip is
    /// blind to the `cp_cached`/`cp_tithed` transposition (both `u32`) and it cannot
    /// tell a codec that widened the five narrow fields *and* re-narrowed them
    /// consistently. The offsets can.
    #[test]
    fn allegiance_data_packs_in_wire_order_with_narrowed_fields() {
        let mut w = Writer::new();
        let d = a_record(
            0x5000_00AA,
            index::HAS_ALLEGIANCE_AGE | index::HAS_PACKED_LEVEL,
        );
        d.write(&mut w);
        let b = w.into_inner();
        let word = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        assert_eq!(word(0), 0x5000_00AA);
        assert_eq!(word(4), 111, "cp_cached must come BEFORE cp_tithed");
        assert_eq!(word(8), 222);
        assert_eq!(
            word(12),
            index::HAS_ALLEGIANCE_AGE | index::HAS_PACKED_LEVEL
        );
        // Three narrow fields share one word: u8 gender, u8 hg, u16 rank.
        assert_eq!(b[16], 1);
        assert_eq!(b[17], 3);
        assert_eq!(u16::from_le_bytes(b[18..20].try_into().unwrap()), 7);
        assert_eq!(word(20), 126, "the packed level sits after the rank word");
        assert_eq!(u16::from_le_bytes(b[24..26].try_into().unwrap()), 419);
        assert_eq!(u16::from_le_bytes(b[26..28].try_into().unwrap()), 531);
        assert_eq!(word(28), 5_000);
        assert_eq!(word(32), 6_000);
        // The name is LAST, at 36 = 0x24 — GetPackSize's own figure.
        assert_eq!(u16::from_le_bytes(b[36..38].try_into().unwrap()), 2);
        assert_eq!(&b[38..40], b"Ib");
    }

    /// The two length-changing bits, both branches, including the one **0 of 706,980**
    /// captured records take.
    #[test]
    fn the_bitfield_changes_the_record_length_and_a_field_type() {
        let long = a_record(1, index::HAS_ALLEGIANCE_AGE | index::HAS_PACKED_LEVEL);
        let no_level = a_record(1, index::HAS_ALLEGIANCE_AGE);
        let short = a_record(1, 0);
        let size = |d: &AllegianceData| {
            let mut w = Writer::new();
            d.write(&mut w);
            w.into_inner().len()
        };
        assert_eq!(size(&long), 40);
        assert_eq!(size(&no_level), 36, "no packed level drops four bytes");
        // The short form is the same EIGHT time bytes read as one double, so it is the
        // level and only the level that changes the length — the second flag changes a
        // field's *type* at the same byte count, which is why nothing on the wire
        // catches it.
        assert_eq!(size(&short), 36);
        assert_eq!(short.time_online.as_f64(), Some(5_000.0));
        assert_eq!(long.time_online.as_f64(), None);

        for d in [long, no_level, short] {
            let mut w = Writer::new();
            d.write(&mut w);
            let bytes = w.into_inner();
            let mut r = Reader::new(&bytes);
            assert_eq!(AllegianceData::read(&mut r).unwrap(), d);
            r.finish().unwrap();
        }
    }

    /// `AllegianceData::UnPack`'s own guard, at `0x20`.
    #[test]
    fn allegiance_data_refuses_a_short_buffer() {
        let buf = [0u8; AllegianceData::MIN_BYTES - 1];
        let mut r = Reader::new(&buf);
        assert!(matches!(
            AllegianceData::read(&mut r),
            Err(CodecError::Truncated { .. })
        ));
        assert_eq!(r.pos(), 0);
    }

    /// **§3.15.7 rule 2, pinned in bytes**: the first record carries no patron word, so
    /// the id prefixes number `node_count - 1`. Off by one here and every subsequent
    /// field shifts by four.
    #[test]
    fn the_first_node_carries_no_patron_word() {
        let mut h = AllegianceHierarchy {
            header: (version::NEWEST << 16) | 2,
            officers_header: 1 << 24,
            ..Default::default()
        };
        let bits = index::HAS_ALLEGIANCE_AGE | index::HAS_PACKED_LEVEL;
        h.nodes.push((None, a_record(10, bits)));
        h.nodes.push((Some(10), a_record(11, bits)));
        let mut w = Writer::new();
        h.write(&mut w);
        let bytes = w.into_inner();
        let mut r = Reader::new(&bytes);
        let back = AllegianceHierarchy::read(&mut r).unwrap();
        r.finish().unwrap();
        assert_eq!(back, h);
        assert_eq!(back.version(), 11);
        assert_eq!(back.node_count(), 2);
        assert_eq!(back.nodes[0].0, None);
        assert_eq!(back.nodes[1].0, Some(10));
    }

    /// §3.15.4: every one of the eleven version rungs round-trips, so the ten the
    /// corpus never witnesses are decodable rather than merely declared.
    #[test]
    fn every_version_rung_round_trips() {
        for v in 0..=version::NEWEST {
            let h = AllegianceHierarchy {
                header: (v << 16) | 1,
                officers_header: if v >= 6 { 1 << 24 } else { 0 },
                obsolete: if (1..6).contains(&v) { 0xDEAD } else { 0 },
                motd: PString::new("m"),
                motd_set_by: PString::new("s"),
                allegiance_name: PString::new("a"),
                nodes: vec![(
                    None,
                    a_record(1, index::HAS_ALLEGIANCE_AGE | index::HAS_PACKED_LEVEL),
                )],
                ..Default::default()
            };
            let mut w = Writer::new();
            h.write(&mut w);
            let bytes = w.into_inner();
            let mut r = Reader::new(&bytes);
            let back = AllegianceHierarchy::read(&mut r).expect("decode");
            r.finish().expect("exact consumption");
            // Fields below the version's rung are not on the wire and come back as
            // their defaults; the ones at or above it must survive.
            assert_eq!(back.header, h.header);
            assert_eq!(back.nodes, h.nodes);
            if v >= version::MOTD_ADDED {
                assert_eq!(back.motd, h.motd);
            }
            assert_eq!(back.bind_point, h.bind_point);
        }
    }

    /// §3.15.5: the officer header is a top-byte / low-24 split, **not** the 16/16 one
    /// every quality table uses. A 16/16 reader would read `0x40` × 2^24 + 0 as a
    /// count of `0x4000` × 65536 — the point of the section.
    #[test]
    fn the_officer_header_is_a_top_byte_split() {
        let mut w = Writer::new();
        w.u32((0x40 << 24) | 2);
        w.u32(0x5000_0001);
        w.u32(3);
        w.u32(0x5000_0002);
        w.u32(1);
        let bytes = w.into_inner();
        let mut r = Reader::new(&bytes);
        let (header, count) = officer_header(&mut r).unwrap();
        assert_eq!(header, (0x40 << 24) | 2);
        assert_eq!(count, 2, "the count is the LOW 24 bits");
        assert_ne!(count, header >> 16, "the 16/16 reading must not agree");
    }

    /// §3.15.1: all four opcodes, wrapped, on the ordinary event path.
    #[test]
    fn the_four_opcodes_round_trip() {
        let profile = AllegianceProfile {
            total_members: 37_169,
            total_vassals: 12,
            hierarchy: AllegianceHierarchy {
                header: (version::NEWEST << 16) | 1,
                officers_header: 1 << 24,
                nodes: vec![(
                    None,
                    a_record(10, index::HAS_ALLEGIANCE_AGE | index::HAS_PACKED_LEVEL),
                )],
                ..Default::default()
            },
        };
        round_trip(AllegianceEvent::UpdateAborted { reason: 1 });
        round_trip(AllegianceEvent::Update {
            rank: 7,
            profile: profile.clone(),
        });
        round_trip(AllegianceEvent::LoginNotification {
            character: 0x5000_0001,
            logged_in: 1,
        });
        round_trip(AllegianceEvent::InfoResponse {
            character: 0x5000_0001,
            profile,
        });
    }

    /// §3.15.3: the two counts pack **first**. The struct puts the hierarchy at `0x04`.
    #[test]
    fn the_profile_packs_its_counts_first() {
        let b = round_trip(AllegianceEvent::Update {
            rank: 7,
            profile: AllegianceProfile {
                total_members: 37_169,
                total_vassals: 12,
                hierarchy: AllegianceHierarchy {
                    header: version::NEWEST << 16,
                    officers_header: 1 << 24,
                    ..Default::default()
                },
            },
        });
        // 12 wrapper + 4 opcode + 4 rank, then the two counts, then the header.
        assert_eq!(u32::from_le_bytes(b[20..24].try_into().unwrap()), 37_169);
        assert_eq!(u32::from_le_bytes(b[24..28].try_into().unwrap()), 12);
        assert_eq!(
            u32::from_le_bytes(b[28..32].try_into().unwrap()),
            version::NEWEST << 16
        );
    }

    /// A bare blob is not this band.
    #[test]
    fn a_bare_blob_is_not_this_band() {
        let mut w = Writer::new();
        w.u32(opcode::UPDATE);
        w.u32(0);
        assert!(AllegianceEventMessage::decode(&w.into_inner()).is_none());
    }
}

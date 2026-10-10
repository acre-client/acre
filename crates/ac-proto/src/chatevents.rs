//! The chat band inbound — `specs/net/messages-inbound.md` §3.13
//! (`CM_Communication`'s dispatchers).
//!
//! `CM_Communication` owns **exactly fifteen** `DispatchUI_*` entry points. Ten are
//! here. The other five are already decoded elsewhere and §3.13.1 says so explicitly —
//! "those five rows are unchanged and are not re-specified here": `0x028A WeenieError`
//! and `0x028B WeenieErrorWithString` (§3.10.3), `0x02BB HearSpeech` (§3.10.4) and
//! `0xF7E0 TextboxString` (§3.10.6) are [`crate::magicevents`]'s, and
//! `0x02EB TransientString` (§3.8.7) is [`crate::answers`]'s. Re-decoding any of them
//! here would be the second source of truth the specs keep warning about.
//!
//! ## The three traps
//!
//! **1. The band is split bare/wrapped, and the split is not where you would guess.**
//! The four *ambient* speech messages — `HearSpeech`, `HearEmote`, `HearSoulEmote`,
//! `HearRangedSpeech` — arrive **bare**: their leading `u32` *is* the opcode. Everything
//! else in the band, **including the tell**, arrives under a 12-byte `0xF7B0 WOrderHdr`.
//! Local chatter is unordered; a message addressed to *you* is ordered.
//! [`opcode::is_wrapped`] is that table, and `net-chat` gates every message against it.
//!
//! **2. Three of the six speech-shaped messages lead with a `u32` and three trail it.**
//!
//! | | leading `u32` | then | then |
//! |---|---|---|---|
//! | `0x02BB HearSpeech` | — | `words`, `speaker_name` | `speaker_id`, `chat_type` |
//! | `0x02BC HearRangedSpeech` | — | `message`, `speaker_name` | `speaker_id`, `f32 range`, `chat_type` |
//! | `0x02BD HearDirectSpeech` | — | `message`, `speaker_name` | four `u32` |
//! | `0x01E0 HearEmote` | **`sender_id`** | `sender_name`, `text` | — |
//! | `0x01E2 HearSoulEmote` | **`sender_id`** | `sender_name`, `text` | — |
//! | `0x0147 ChannelBroadcast` | **`channel`** | `sender_name`, `message` | — |
//!
//! A decoder that assumes one shape for the family consumes the right number of bytes
//! on the wrong fields forever — `HearEmote`'s `sender_id` would be read as a string
//! length. The split is not visible in a byte count; §6K `[A6]` reads it out of each
//! dispatcher's own cursor arithmetic.
//!
//! **3. `0x02BD`'s `chat_type` is the FIFTH word, not the sixth**, and this is the one
//! ordering the wire cannot settle on its own (both are `u32`, and 0 is a legal chat
//! type). It is read out of the handler's stack arithmetic. The trailing sixth word is
//! `0` in all 49,217 captured tells and nothing in the handler reads it: it is recorded
//! **UNKNOWN**, not named — see [`ChatEvent::HearDirectSpeech`]'s `unknown`.
//!
//! ## Two structures whose wire order is not their struct order
//!
//! - **`SquelchInfo`** packs `(vlong, name, zone)` — the flag **last**, not in the
//!   middle where the struct puts it. Same class of trap as `CBaseQualities` and
//!   `ArmorProfile`: a decoder written from the struct consumes the right byte count
//!   and puts the name in the flag.
//! - **`ChatRoomTracker`** packs ten room ids in an order that is **not** the
//!   `ChatTypeEnum` order — Olthoi is value 10 and is packed **sixth**, ahead of the
//!   four society rooms. The class carries no bit header and no length; there is
//!   nothing on the wire to catch the mistake, and every captured message is exactly
//!   40 bytes either way.
//!
//! ## The two answers that no capture has ever carried
//!
//! `0x0148 ChannelList` and `0x0149 ChannelIndex` are the **same wire shape** — a
//! `PackableList<PStringBase<char>>` — and differ only in what they list. Neither
//! appears anywhere in the 3,685-capture retail partition, in either direction, so the
//! layout is CONFIRMED from both dispatchers and **not captured**. They are decoded
//! here rather than left as `Other` precisely so that the absence is a gate: `net-chat`
//! fails if either acquires a witness.
//!
//! Verified by `cargo xtask parity net-chat`.

use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::answers`], [`crate::combatevents`] and [`crate::magicevents`] decode.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The ten `CM_Communication` inbound opcodes this module owns (§3.13.1's table).
pub mod opcode {
    /// `{String}` — the modal notice: the login welcome / patch-notes box. The
    /// **numerically lowest** opcode in the whole band.
    pub const POP_UP_STRING: u32 = 0x0004;
    /// `{u32 channel, String sender_name, String message}` — the server inserts the
    /// speaker, which is one string more than the outbound message of the same opcode.
    pub const CHANNEL_BROADCAST: u32 = 0x0147;
    /// `{PackableList<String>}` — the **character names** listening on a channel.
    pub const CHANNEL_LIST: u32 = 0x0148;
    /// `{PackableList<String>}` — the **channel names** available to you.
    pub const CHANNEL_INDEX: u32 = 0x0149;
    /// **Bare.** `{u32 sender_id, String sender_name, String text}` — the `u32` LEADS.
    pub const HEAR_EMOTE: u32 = 0x01E0;
    /// **Bare.** Same three fields; a soul emote *is* an emote with a `^` marker.
    pub const HEAR_SOUL_EMOTE: u32 = 0x01E2;
    /// `{SquelchDb}` — the server owns the filter and sends the whole of it.
    pub const SET_SQUELCH_DB: u32 = 0x01F4;
    /// Ten `u32` Turbine room ids, fixed 40 bytes, in an order that is not the enum's.
    pub const RECV_CHAT_ROOM_TRACKER: u32 = 0x0295;
    /// **Bare.** `{String, String, u32, f32 range, u32}` — carries a float.
    pub const HEAR_RANGED_SPEECH: u32 = 0x02BC;
    /// `{String, String, u32 speaker, u32 target, u32 chat_type, u32 unknown}` — the
    /// tell, and the one message of the band addressed to *you*, hence **wrapped**.
    pub const HEAR_DIRECT_SPEECH: u32 = 0x02BD;

    /// All ten in opcode order — the recognition set.
    pub const ALL: [u32; 10] = [
        POP_UP_STRING,
        CHANNEL_BROADCAST,
        CHANNEL_LIST,
        CHANNEL_INDEX,
        HEAR_EMOTE,
        HEAR_SOUL_EMOTE,
        SET_SQUELCH_DB,
        RECV_CHAT_ROOM_TRACKER,
        HEAR_RANGED_SPEECH,
        HEAR_DIRECT_SPEECH,
    ];

    /// The **ambient** speech messages of this module, which arrive bare. `0x02BB
    /// HearSpeech` is the fourth and is [`crate::magicevents`]'s.
    pub const BARE: [u32; 3] = [HEAR_EMOTE, HEAR_SOUL_EMOTE, HEAR_RANGED_SPEECH];

    /// Does §3.13.1's table say this opcode wears a `0xF7B0 WOrderHdr`?
    ///
    /// Answers for the whole band, `0x02BB` included, so a caller can gate every
    /// message it routes here without a second table. Anything unknown answers `true`,
    /// which is the majority rule of the inbound protocol; callers filter on
    /// [`ALL`] first.
    pub fn is_wrapped(op: u32) -> bool {
        !BARE.contains(&op) && op != crate::magicevents::opcode::HEAR_SPEECH
    }
}

/// `AC1Legacy::vlong` — a variable-length bignum: `u32 word_count`, then that many
/// `u32` words.
///
/// In `SquelchInfo` it is used as a **bitmask over chat types**, bit *n* meaning "chat
/// type *n* is squelched for this target". The words are kept verbatim so a re-encode
/// is byte-identical even for a value with leading zero words.
///
/// `vlong::UnPack` carries a **4-byte minimum** — it refuses a buffer that cannot hold
/// the count. The `0x1000`-word cap is this decoder's own bound, and it is what stops a
/// mis-framed message from allocating a gigabyte and decoding into something
/// plausible-looking (§6K `[B]`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VLong {
    pub words: Vec<u32>,
}

impl VLong {
    /// The decoder's sanity bound. A squelch mask needs four words for 128 bits; this
    /// is three orders of magnitude of slack and still refuses a framing error.
    pub const MAX_WORDS: usize = 0x1000;

    pub fn read(r: &mut Reader<'_>) -> Result<VLong, CodecError> {
        let n = r.u32()? as usize;
        if n > Self::MAX_WORDS {
            return Err(CodecError::Unsupported {
                what: "vlong word count above the 0x1000 cap",
            });
        }
        let mut words = Vec::with_capacity(n);
        for _ in 0..n {
            words.push(r.u32()?);
        }
        Ok(VLong { words })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.words.len() as u32);
        for v in &self.words {
            w.u32(*v);
        }
    }

    /// Bit *n*, little-endian across the words. Out-of-range bits are clear.
    pub fn bit(&self, n: u32) -> bool {
        let (word, bit) = (n as usize / 32, n % 32);
        self.words.get(word).is_some_and(|w| w & (1 << bit) != 0)
    }

    /// How many bits are set. §3.13.5's census: 128 (a total squelch) ×3,979,
    /// 1 ×75, 2 ×4.
    pub fn bit_count(&self) -> u32 {
        self.words.iter().map(|w| w.count_ones()).sum()
    }
}

/// One target's squelch state (§3.13.5).
///
/// **The wire order is not the struct order.** The struct is
/// `{vlong _squelch_msgs @ +0x04, int _is_zone_squelch @ +0x10, PStringBase _name @
/// +0x14}` and `Pack`/`UnPack` write **vlong, name, zone** — the flag last, not in the
/// middle. The field order here is the *wire* order for exactly that reason.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SquelchInfo {
    /// A bitmask over chat types. See [`SquelchInfo::is_squelched`].
    pub squelch_msgs: VLong,
    pub name: PString,
    /// The client's `int`, kept as one: it is a flag on the wire and the corpus shows
    /// only 0 and 1, but a re-encode must reproduce whatever arrived.
    pub is_zone: i32,
}

impl SquelchInfo {
    pub fn read(r: &mut Reader<'_>) -> Result<SquelchInfo, CodecError> {
        // vlong, name, zone — NOT the struct order.
        let squelch_msgs = VLong::read(r)?;
        let name = r.pstring()?;
        let is_zone = r.i32()?;
        Ok(SquelchInfo {
            squelch_msgs,
            name,
            is_zone,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        self.squelch_msgs.write(w);
        w.pstring(&self.name);
        w.i32(self.is_zone);
    }

    /// `SquelchInfo::IsSquelched(t)` — bit *t*, **except** for `t == 1` (`All`), which
    /// is true only when **all 128 bits 0…0x7F** are set.
    ///
    /// Chat type 1 is a wildcard, not a channel: it is the one value the client's name
    /// table names that `IsLegalChannel` refuses, and "squelch this player entirely" is
    /// what a `0x0058` carrying it means.
    pub fn is_squelched(&self, chat_type: u32) -> bool {
        if chat_type == 1 {
            return (0..0x80).all(|b| self.squelch_msgs.bit(b));
        }
        self.squelch_msgs.bit(chat_type)
    }
}

/// The whole squelch database (§3.13.5), as the server sends it.
///
/// ```text
/// SquelchDB := account_hash : PackableHashTable<PStringBase<char>, u32>
///              char_hash    : PackableHashTable<u32, SquelchInfo>
///              global       : SquelchInfo
/// ```
///
/// The client does **not** maintain its own list: it sends the three §3.12.3
/// modifications and the server answers with the entire database, installed wholesale.
/// `SquelchDB::UnPack` refuses a message shorter than **16 bytes** before it reads
/// anything, and that minimum is enforced here.
///
/// **The account table is empty in every one of the 1,762 captured databases**, so its
/// *entry* form is DERIVED from a single build and never exercised by retail traffic;
/// only the empty header is wire-verified. It is decoded rather than skipped so that
/// the absence stays a gate.
///
/// **Both tables keep their header word and their entry order verbatim**, which is a
/// deliberate difference from `ac_object::packed::hash_table`'s `BTreeMap`. `table_size`
/// is the sender's *bucket count*, and it is not derivable from the entry count:
/// retail's databases carry headers whose two halves differ. Entries arrive in the
/// sender's bucket order, which is likewise not the key order. A model that dropped
/// either could not re-encode byte-exact, and byte-exact is the gate — so lookup is a
/// short linear scan ([`SquelchDb::character`]) over tables the corpus caps at 30
/// entries, rather than a map that would have thrown the wire away.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SquelchDb {
    /// The account table's `(table_size << 16) | count` word, verbatim.
    pub accounts_header: u32,
    /// Account name → the client's `unsigned long` value, **in wire order**. Never
    /// non-empty on the retail wire.
    pub accounts: Vec<(Vec<u8>, u32)>,
    /// The character table's header word, verbatim.
    pub characters_header: u32,
    /// Character object id → that character's squelch state, **in wire order**.
    pub characters: Vec<(u32, SquelchInfo)>,
    /// The global entry — what you have muted for everyone. Its `name` is empty and
    /// its zone flag is 0 in all 1,762 captured databases.
    pub global: SquelchInfo,
}

impl SquelchDb {
    /// `SquelchDB::UnPack`'s own guard, before it reads anything.
    pub const MIN_BYTES: usize = 16;

    pub fn read(r: &mut Reader<'_>) -> Result<SquelchDb, CodecError> {
        if r.remaining() < Self::MIN_BYTES {
            return Err(CodecError::Truncated {
                at: r.pos(),
                need: Self::MIN_BYTES,
                have: r.remaining(),
            });
        }
        let (accounts_header, n) = hash_header(r)?;
        let mut accounts = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let key = r.pstring()?;
            accounts.push((key.0, r.u32()?));
        }
        let (characters_header, n) = hash_header(r)?;
        let mut characters = Vec::with_capacity(n as usize);
        for _ in 0..n {
            let key = r.u32()?;
            characters.push((key, SquelchInfo::read(r)?));
        }
        let global = SquelchInfo::read(r)?;
        Ok(SquelchDb {
            accounts_header,
            accounts,
            characters_header,
            characters,
            global,
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.accounts_header);
        for (k, v) in &self.accounts {
            w.pstring(&PString(k.clone()));
            w.u32(*v);
        }
        w.u32(self.characters_header);
        for (k, v) in &self.characters {
            w.u32(*k);
            v.write(w);
        }
        self.global.write(w);
    }

    /// One character's entry, or `None`.
    pub fn character(&self, id: u32) -> Option<&SquelchInfo> {
        self.characters
            .iter()
            .find(|(k, _)| *k == id)
            .map(|(_, v)| v)
    }

    /// Is this account name in the account table?
    pub fn has_account(&self, name: &[u8]) -> bool {
        self.accounts.iter().any(|(k, _)| k == name)
    }

    /// `SquelchDB::IsSquelched` — global first, then the account table, then the
    /// character table, with the account table **skipped entirely for chat type `0x11`
    /// Spellcasting**.
    ///
    /// The account lookup needs a name this message does not carry (the database is
    /// keyed by account and the wire identifies a speaker by object id), so a caller
    /// that can resolve one passes it; `None` means "I cannot, skip that table" — which
    /// is also what retail's traffic does, since the table is always empty.
    pub fn is_squelched(
        &self,
        sender_id: u32,
        chat_type: u32,
        sender_account: Option<&[u8]>,
    ) -> bool {
        if self.global.is_squelched(chat_type) {
            return true;
        }
        if chat_type != 0x11 {
            if let Some(acct) = sender_account {
                if self.has_account(acct) {
                    return true;
                }
            }
        }
        self.character(sender_id)
            .is_some_and(|i| i.is_squelched(chat_type))
    }
}

/// `PackableHashTable<K,V>`'s one-word header — `(table_size << 16) | count`, both
/// halves capped at `0x10000`, an empty table a single zero word. Returns the header
/// **verbatim** alongside the count, because a byte-exact re-encode needs the bucket
/// count the reader itself does not.
///
/// This is `types/qualities.md` §3.2's container. It is re-stated here rather than
/// borrowed from `ac_object::packed` because the dependency runs the other way —
/// `ac-object` sits *on* `ac-proto` — and because the key type varies (the account
/// table is string-keyed, which `ac_object::packed::hash_table` cannot express). The
/// bounds are the ones the client itself checks.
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

/// The ten Turbine chat-room ids (§3.13.6), **in wire order**.
///
/// The wire order is *not* the `ChatTypeEnum` order: `Olthoi` is enum value 10 and is
/// packed **sixth**, ahead of the four society rooms. A decoder that fills the struct by
/// enum value puts the Olthoi room id in the society slot and vice versa, at the right
/// byte count, forever — the class carries no bit header and no length, so there is
/// nothing on the wire to catch it.
///
/// **Zero means "no such room for you."** Allegiance is 0 in 15,468 of 35,590 captured
/// trackers (the character is in no allegiance) and society in 30,996.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChatRoomTracker {
    /// Indexed by [`ChatRoomTracker::slot`]'s wire positions, 0…9.
    pub rooms: [u32; 10],
}

impl ChatRoomTracker {
    /// The fixed size — `ChatRoomTracker::GetPackSize` is a two-instruction
    /// `return 0x28`.
    pub const PACK_SIZE: usize = 40;

    /// Wire slot → field name, in wire order. The sixth entry is the trap.
    pub const SLOT_NAMES: [&'static str; 10] = [
        "allegiance",
        "general",
        "trade",
        "lfg",
        "roleplay",
        "olthoi",
        "society",
        "society_celhan",
        "society_eldweb",
        "society_radblo",
    ];

    /// The rooms whose id is a **per-world constant** — every slot except `allegiance`
    /// (0) and `society` (6). They take 27 distinct values each across the corpus and
    /// are zero in only 219 trackers each, against `allegiance`'s 225 values / 15,468
    /// zeros and `society`'s 40 / 30,996.
    ///
    /// **This is eight slots, not the six `messages-inbound.md` §3.13.6's prose names.**
    /// The three *society branch* rooms — Celestial Hand, Eldrytch Web, Radiant Blood —
    /// behave exactly like the four global rooms and Olthoi: per-world constants. It is
    /// `society` **itself**, slot 6, that is per-group. `net-chat` measures all nine
    /// non-allegiance slots and `client/docs/BACKLOG.md` carries the spec note.
    pub const PER_WORLD_SLOTS: [usize; 8] = [1, 2, 3, 4, 5, 7, 8, 9];

    /// The two slots whose id is per-**group** rather than per-world.
    pub const PER_GROUP_SLOTS: [usize; 2] = [0, 6];

    pub fn read(r: &mut Reader<'_>) -> Result<ChatRoomTracker, CodecError> {
        let mut rooms = [0u32; 10];
        for slot in rooms.iter_mut() {
            *slot = r.u32()?;
        }
        Ok(ChatRoomTracker { rooms })
    }

    pub fn write(&self, w: &mut Writer) {
        for id in self.rooms {
            w.u32(id);
        }
    }

    /// The room id in the named wire slot, `None` for a name that is not one.
    pub fn slot(&self, name: &str) -> Option<u32> {
        Self::SLOT_NAMES
            .iter()
            .position(|n| *n == name)
            .map(|i| self.rooms[i])
    }

    pub fn allegiance(&self) -> u32 {
        self.rooms[0]
    }
    /// Wire slot **6**, not 5 — slot 5 is Olthoi.
    pub fn society(&self) -> u32 {
        self.rooms[6]
    }
    pub fn olthoi(&self) -> u32 {
        self.rooms[5]
    }
}

/// One of §3.13's ten inbound chat messages.
///
/// `PartialEq` and no `Eq`: `HearRangedSpeech` carries an `f32`. The float keeps its
/// exact bytes through the round trip (it is read and written verbatim), so the
/// re-encode is still a byte identity — but equality on it is `f32`'s.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// `0x0004` — the modal notice. A single Windows-ANSI string with **embedded
    /// newlines**; the corpus's newline-bearing strings are almost all this message.
    PopUpString { text: PString },
    /// `0x0147` — **the `u32` leads.** An **empty `sender_name` means your own echo**:
    /// the client renders *"You say to your <channel>, …"* rather than
    /// *"<name> says to your <channel>, …"*. 6,645 of 22,071 captured broadcasts.
    ChannelBroadcast {
        channel: u32,
        sender_name: PString,
        message: PString,
    },
    /// `0x0148` — the **character names** currently listening on a channel. **Zero
    /// captured**, in either direction.
    ChannelList(Vec<PString>),
    /// `0x0149` — the **channel names** available to you. Same wire shape as
    /// [`ChatEvent::ChannelList`] and told apart only by the opcode. **Zero captured.**
    ChannelIndex(Vec<PString>),
    /// `0x01E0` — **bare, and the `u32` leads.** The squelch-filtered one: the handler
    /// calls `CanHear(sender_id, 0x0C)` and renders nothing when that is false.
    HearEmote {
        sender_id: u32,
        sender_name: PString,
        text: PString,
    },
    /// `0x01E2` — **bare, `u32` first.** Not really a separate render path: the handler
    /// drops the message when `sender_id` is the local player, and otherwise prefixes
    /// the name with `"^"` and calls the `HearEmote` handler. The `^` / `&` decorations
    /// live **inside the name string** on the wire.
    HearSoulEmote {
        sender_id: u32,
        sender_name: PString,
        text: PString,
    },
    /// `0x01F4` — the whole squelch database, installed wholesale.
    SetSquelchDb(Box<SquelchDb>),
    /// `0x0295` — the ten Turbine room ids. Re-sent whenever allegiance or society
    /// membership could have changed, not only at login (35,590 across 3,685 captures).
    RecvChatRoomTracker(ChatRoomTracker),
    /// `0x02BC` — **bare, strings first.** Between `speaker_id` and `chat_type` sits an
    /// `f32` the client keeps as the audible **range**. Rare (679 captured) and every
    /// observed instance came from an NPC; the layout is CONFIRMED and the *meaning* of
    /// the float is DERIVED from the handler's parameter.
    HearRangedSpeech {
        message: PString,
        speaker_name: PString,
        speaker_id: u32,
        range: f32,
        chat_type: u32,
    },
    /// `0x02BD` — the tell. **Wrapped**, unlike the three above it.
    ///
    /// `target_id` is always the receiving character (equal to the `WOrderHdr`'s iid in
    /// 49,217 of 49,217), `chat_type` is the **fifth** word and `0x03 Tell` in every
    /// one, and `unknown` is the trailing sixth word: `0` in all 49,217, read by
    /// nothing in the handler, and deliberately **not named**.
    ///
    /// The handler two-branches on `speaker_id == target_id` — the "you told yourself"
    /// case, 95 of the 49,217.
    HearDirectSpeech {
        message: PString,
        speaker_name: PString,
        speaker_id: u32,
        target_id: u32,
        chat_type: u32,
        unknown: u32,
    },
}

impl ChatEvent {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            ChatEvent::PopUpString { .. } => o::POP_UP_STRING,
            ChatEvent::ChannelBroadcast { .. } => o::CHANNEL_BROADCAST,
            ChatEvent::ChannelList(_) => o::CHANNEL_LIST,
            ChatEvent::ChannelIndex(_) => o::CHANNEL_INDEX,
            ChatEvent::HearEmote { .. } => o::HEAR_EMOTE,
            ChatEvent::HearSoulEmote { .. } => o::HEAR_SOUL_EMOTE,
            ChatEvent::SetSquelchDb(_) => o::SET_SQUELCH_DB,
            ChatEvent::RecvChatRoomTracker(_) => o::RECV_CHAT_ROOM_TRACKER,
            ChatEvent::HearRangedSpeech { .. } => o::HEAR_RANGED_SPEECH,
            ChatEvent::HearDirectSpeech { .. } => o::HEAR_DIRECT_SPEECH,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            ChatEvent::PopUpString { .. } => "PopUpString",
            ChatEvent::ChannelBroadcast { .. } => "ChannelBroadcast",
            ChatEvent::ChannelList(_) => "ChannelList",
            ChatEvent::ChannelIndex(_) => "ChannelIndex",
            ChatEvent::HearEmote { .. } => "HearEmote",
            ChatEvent::HearSoulEmote { .. } => "HearSoulEmote",
            ChatEvent::SetSquelchDb(_) => "SetSquelchDB",
            ChatEvent::RecvChatRoomTracker(_) => "Recv_ChatRoomTracker",
            ChatEvent::HearRangedSpeech { .. } => "HearRangedSpeech",
            ChatEvent::HearDirectSpeech { .. } => "HearDirectSpeech",
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<ChatEvent, CodecError> {
        use self::opcode as o;
        Ok(match op {
            o::POP_UP_STRING => ChatEvent::PopUpString { text: r.pstring()? },
            // The u32 LEADS, and the server inserted the speaker.
            o::CHANNEL_BROADCAST => ChatEvent::ChannelBroadcast {
                channel: r.u32()?,
                sender_name: r.pstring()?,
                message: r.pstring()?,
            },
            o::CHANNEL_LIST => ChatEvent::ChannelList(read_string_list(r)?),
            o::CHANNEL_INDEX => ChatEvent::ChannelIndex(read_string_list(r)?),
            o::HEAR_EMOTE => ChatEvent::HearEmote {
                sender_id: r.u32()?,
                sender_name: r.pstring()?,
                text: r.pstring()?,
            },
            o::HEAR_SOUL_EMOTE => ChatEvent::HearSoulEmote {
                sender_id: r.u32()?,
                sender_name: r.pstring()?,
                text: r.pstring()?,
            },
            o::SET_SQUELCH_DB => ChatEvent::SetSquelchDb(Box::new(SquelchDb::read(r)?)),
            o::RECV_CHAT_ROOM_TRACKER => ChatEvent::RecvChatRoomTracker(ChatRoomTracker::read(r)?),
            // Strings FIRST here, and a float in the middle of the trailing words.
            o::HEAR_RANGED_SPEECH => ChatEvent::HearRangedSpeech {
                message: r.pstring()?,
                speaker_name: r.pstring()?,
                speaker_id: r.u32()?,
                range: r.f32()?,
                chat_type: r.u32()?,
            },
            // chat_type is word FIVE. The sixth is UNKNOWN.
            o::HEAR_DIRECT_SPEECH => ChatEvent::HearDirectSpeech {
                message: r.pstring()?,
                speaker_name: r.pstring()?,
                speaker_id: r.u32()?,
                target_id: r.u32()?,
                chat_type: r.u32()?,
                unknown: r.u32()?,
            },
            _ => return Err(CodecError::UnknownObjectOpcode { opcode: op }),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            ChatEvent::PopUpString { text } => w.pstring(text),
            ChatEvent::ChannelBroadcast {
                channel,
                sender_name,
                message,
            } => {
                w.u32(*channel);
                w.pstring(sender_name);
                w.pstring(message);
            }
            ChatEvent::ChannelList(v) | ChatEvent::ChannelIndex(v) => write_string_list(w, v),
            ChatEvent::HearEmote {
                sender_id,
                sender_name,
                text,
            }
            | ChatEvent::HearSoulEmote {
                sender_id,
                sender_name,
                text,
            } => {
                w.u32(*sender_id);
                w.pstring(sender_name);
                w.pstring(text);
            }
            ChatEvent::SetSquelchDb(db) => db.write(w),
            ChatEvent::RecvChatRoomTracker(t) => t.write(w),
            ChatEvent::HearRangedSpeech {
                message,
                speaker_name,
                speaker_id,
                range,
                chat_type,
            } => {
                w.pstring(message);
                w.pstring(speaker_name);
                w.u32(*speaker_id);
                w.f32(*range);
                w.u32(*chat_type);
            }
            ChatEvent::HearDirectSpeech {
                message,
                speaker_name,
                speaker_id,
                target_id,
                chat_type,
                unknown,
            } => {
                w.pstring(message);
                w.pstring(speaker_name);
                w.u32(*speaker_id);
                w.u32(*target_id);
                w.u32(*chat_type);
                w.u32(*unknown);
            }
        }
    }
}

/// `PackableList<PStringBase<char>>` — `{i32 count}` then that many strings. The count
/// is a **signed** compare, so a negative count is an empty list rather than an error,
/// exactly as [`crate::magicevents`]'s key list reads it.
fn read_string_list(r: &mut Reader<'_>) -> Result<Vec<PString>, CodecError> {
    let count = r.i32()?;
    if count <= 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(count as usize);
    for _ in 0..count {
        out.push(r.pstring()?);
    }
    Ok(out)
}

fn write_string_list(w: &mut Writer, v: &[PString]) {
    w.i32(v.len() as i32);
    for s in v {
        w.pstring(s);
    }
}

/// One chat-band message as it arrived: the wrapper it wore, and the event itself.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatEventMessage {
    /// `Some((iid, sequence))` for the seven wrapped ones; `None` for the three bare.
    /// Kept verbatim so a re-encode is byte-exact — and the tell's `target_id` is
    /// compared against this `iid`, which is how §3.13.3's law is checked at all.
    pub header: Option<(u32, u32)>,
    pub event: ChatEvent,
}

impl ChatEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the ten" — the caller's other q9 decoders get it.
    /// Recognition is by wrapper **then** opcode for the wrapped set and by the leading
    /// `u32` for the bare ones, so the outbound `0x0147 ChannelBroadcast` (a `0xF7B1`
    /// GameAction with a different payload) can never be mistaken for the inbound one.
    pub fn decode(blob: &[u8]) -> Option<Result<ChatEventMessage, CodecError>> {
        let (mut r, header) = crate::inbound::event_preamble(
            blob,
            |o| opcode::ALL.contains(&o),
            |o| opcode::ALL.contains(&o),
        )?;
        let op = match r.u32() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let event = match ChatEvent::read(op, &mut r) {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        // Exact consumption is the layout check. This is what catches a `0x0295`
        // decoded as if it carried a count, and a tell read with five words.
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(ChatEventMessage { header, event }))
    }

    /// The mirror of [`ChatEventMessage::decode`] — captured bytes come back exactly.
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

    /// Does this message's wrapper match what §3.13.1's split states? A wrapped opcode
    /// arriving bare (or the reverse) is a wire fact worth failing on.
    pub fn wrapper_is_correct(&self) -> bool {
        self.header.is_some() == opcode::is_wrapped(self.event.opcode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(e: ChatEvent) -> ChatEventMessage {
        ChatEventMessage {
            header: Some((0x5000_0001, 3)),
            event: e,
        }
    }
    fn bare(e: ChatEvent) -> ChatEventMessage {
        ChatEventMessage {
            header: None,
            event: e,
        }
    }
    fn round_trip(m: ChatEventMessage) -> Vec<u8> {
        let bytes = m.encode();
        let back = ChatEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decoded");
        assert_eq!(back, m);
        assert!(back.wrapper_is_correct());
        bytes
    }

    /// §3.13.1's split, as a table test: the three ambient messages this module owns
    /// arrive bare, the seven others wrapped.
    #[test]
    fn the_wrapper_split_is_the_specs() {
        for op in opcode::BARE {
            assert!(!opcode::is_wrapped(op), "{op:#06x} should be bare");
        }
        for op in opcode::ALL {
            if !opcode::BARE.contains(&op) {
                assert!(opcode::is_wrapped(op), "{op:#06x} should be wrapped");
            }
        }
        // The fourth ambient message is `magicevents`', and the table has to know it.
        assert!(!opcode::is_wrapped(crate::magicevents::opcode::HEAR_SPEECH));
    }

    /// **The trap.** `HearEmote` puts its `u32` FIRST and `HearRangedSpeech` puts its
    /// `u32`s LAST — the same family, opposite shapes.
    #[test]
    fn three_lead_with_a_u32_and_three_trail_it() {
        let bytes = round_trip(bare(ChatEvent::HearEmote {
            sender_id: 0x5000_0abc,
            sender_name: PString::new("Ish"),
            text: PString::new("waves"),
        }));
        assert_eq!(&bytes[0..4], &opcode::HEAR_EMOTE.to_le_bytes());
        assert_eq!(
            &bytes[4..8],
            &0x5000_0abcu32.to_le_bytes(),
            "the sender id is the FIRST payload word"
        );
        assert_eq!(&bytes[8..10], &3u16.to_le_bytes(), "then the name");

        let bytes = round_trip(bare(ChatEvent::HearRangedSpeech {
            message: PString::new("hm"),
            speaker_name: PString::new("NPC"),
            speaker_id: 0x8000_0001,
            range: 40.0,
            chat_type: 0x0C,
        }));
        assert_eq!(&bytes[0..4], &opcode::HEAR_RANGED_SPEECH.to_le_bytes());
        assert_eq!(
            &bytes[4..6],
            &2u16.to_le_bytes(),
            "the STRING is first here"
        );
        // opcode(4) + "hm"(2+2 pad to 4) + "NPC"(2+3 pad to 8) = 16, then three words.
        assert_eq!(&bytes[16..20], &0x8000_0001u32.to_le_bytes());
        assert_eq!(&bytes[20..24], &40.0f32.to_le_bytes(), "the range float");
        assert_eq!(&bytes[24..28], &0x0Cu32.to_le_bytes());
        assert_eq!(bytes.len(), 28);
    }

    /// §3.13.3: `chat_type` is the **fifth** word and the sixth is UNKNOWN. Both are
    /// `u32`, so only the offsets can say so.
    #[test]
    fn the_tell_puts_chat_type_in_word_five() {
        let bytes = round_trip(wrapped(ChatEvent::HearDirectSpeech {
            message: PString::new("hi"),
            speaker_name: PString::new("Bob"),
            speaker_id: 0x5000_0002,
            target_id: 0x5000_0001,
            chat_type: 3,
            unknown: 0,
        }));
        // header(12) + opcode(4) + "hi"(4) + "Bob"(8) = 28.
        assert_eq!(&bytes[28..32], &0x5000_0002u32.to_le_bytes(), "speaker");
        assert_eq!(&bytes[32..36], &0x5000_0001u32.to_le_bytes(), "target");
        assert_eq!(
            &bytes[36..40],
            &3u32.to_le_bytes(),
            "chat_type is word FIVE"
        );
        assert_eq!(&bytes[40..44], &0u32.to_le_bytes(), "the sixth is UNKNOWN");
        assert_eq!(bytes.len(), 44);
    }

    /// §3.13.6: forty bytes, and Olthoi is packed **sixth** though its enum value is
    /// ten. The accessors are what a caller should use; indexing by enum value is the
    /// mistake this test exists to make visible.
    #[test]
    fn the_room_tracker_is_forty_bytes_and_olthoi_is_sixth() {
        let t = ChatRoomTracker {
            rooms: [1, 0x0F65, 0x0F66, 0x0F67, 0x0F68, 0xAA, 0xBB, 0, 0, 0],
        };
        let bytes = round_trip(wrapped(ChatEvent::RecvChatRoomTracker(t)));
        assert_eq!(bytes.len(), 12 + 4 + ChatRoomTracker::PACK_SIZE);
        assert_eq!(t.allegiance(), 1);
        assert_eq!(t.olthoi(), 0xAA, "wire slot 5");
        assert_eq!(t.society(), 0xBB, "wire slot 6, NOT 5");
        assert_eq!(t.slot("society_celhan"), Some(0));
        assert_eq!(t.slot("nope"), None);
    }

    /// §3.13.5: the write order is (vlong, name, zone) and **not** the struct order.
    #[test]
    fn squelch_info_writes_the_flag_last() {
        let info = SquelchInfo {
            squelch_msgs: VLong { words: vec![0xFF] },
            name: PString::new("X"),
            is_zone: 1,
        };
        let mut w = Writer::new();
        info.write(&mut w);
        let b = w.into_inner();
        assert_eq!(&b[0..4], &1u32.to_le_bytes(), "vlong word count");
        assert_eq!(&b[4..8], &0xFFu32.to_le_bytes());
        assert_eq!(&b[8..10], &1u16.to_le_bytes(), "then the NAME");
        assert_eq!(&b[12..16], &1i32.to_le_bytes(), "the zone flag is LAST");
        assert_eq!(b.len(), 16);
    }

    /// The wildcard: chat type 1 is squelched only when **all 128 bits** are set.
    #[test]
    fn chat_type_one_is_a_wildcard_not_a_bit() {
        let total = SquelchInfo {
            squelch_msgs: VLong {
                words: vec![u32::MAX; 4],
            },
            ..SquelchInfo::default()
        };
        assert!(total.is_squelched(1));
        assert!(total.is_squelched(0x11));

        let one_bit = SquelchInfo {
            squelch_msgs: VLong {
                words: vec![1 << 2],
            },
            ..SquelchInfo::default()
        };
        assert!(one_bit.is_squelched(2));
        assert!(
            !one_bit.is_squelched(1),
            "bit 1 is clear and so is the wildcard"
        );
        assert_eq!(one_bit.squelch_msgs.bit_count(), 1);
    }

    /// An empty database is two zero table headers plus an empty `SquelchInfo` — 20
    /// bytes. `UnPack`'s own 16-byte guard is a *lower bound* checked before anything is
    /// read, not the size of an empty message, and this pins the relationship between
    /// them so neither drifts.
    #[test]
    fn an_empty_squelch_db_round_trips_above_the_guard() {
        let db = SquelchDb::default();
        let mut w = Writer::new();
        db.write(&mut w);
        let b = w.into_inner();
        assert_eq!(b.len(), 20, "2 headers + vlong + empty name + zone flag");
        assert!(b.len() >= SquelchDb::MIN_BYTES);
        let mut r = Reader::new(&b);
        assert_eq!(SquelchDb::read(&mut r).expect("read"), db);
    }

    #[test]
    fn a_short_squelch_db_is_refused_before_anything_is_read() {
        let short = [0u8; 12];
        let mut r = Reader::new(&short);
        assert!(SquelchDb::read(&mut r).is_err());
    }

    /// The `0x1000` cap: a mis-framed message cannot decode into a plausible bignum.
    #[test]
    fn a_vlong_beyond_the_cap_is_refused() {
        let mut w = Writer::new();
        w.u32(0x2000);
        let b = w.into_inner();
        let mut r = Reader::new(&b);
        assert!(VLong::read(&mut r).is_err());
    }

    /// The two list answers are the same shape and differ only by opcode — which is
    /// exactly why getting the pair backwards is invisible.
    #[test]
    fn the_two_list_answers_are_the_same_shape() {
        let entries = vec![PString::new("Ish"), PString::new("Bob")];
        let a = round_trip(wrapped(ChatEvent::ChannelList(entries.clone())));
        let b = round_trip(wrapped(ChatEvent::ChannelIndex(entries)));
        assert_eq!(a.len(), b.len());
        assert_eq!(a[16..], b[16..], "only the opcode differs");
    }

    #[test]
    fn an_unrelated_blob_is_not_recognised() {
        // A `0xF7B0`-wrapped opcode this module does not own.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(1);
        w.u32(2);
        w.u32(0x01C7);
        assert!(ChatEventMessage::decode(&w.into_inner()).is_none());
        // And a bare leading word that is not one of the three.
        assert!(ChatEventMessage::decode(&0x02BBu32.to_le_bytes()).is_none());
    }

    #[test]
    fn the_broadcast_echo_is_an_empty_sender_name() {
        let bytes = round_trip(wrapped(ChatEvent::ChannelBroadcast {
            channel: 0x0000_0800,
            sender_name: PString::default(),
            message: PString::new("hi"),
        }));
        assert_eq!(&bytes[16..20], &0x0000_0800u32.to_le_bytes());
        assert_eq!(&bytes[20..22], &0u16.to_le_bytes(), "the empty echo name");
    }

    #[test]
    fn pop_up_string_carries_its_newlines() {
        let m = wrapped(ChatEvent::PopUpString {
            text: PString::new("Welcome!\nPatch notes follow.\n"),
        });
        round_trip(m);
    }
}

//! The magic **inbound** band — `specs/net/messages-inbound.md` §3.10 + §3.11.
//!
//! `messages-outbound.md` §3.10 is what the client sends; this is what comes back.
//!
//! ## The finding that shapes the whole module: **there is no cast message**
//!
//! Walking `ProcessNetBlobData`'s switch and keeping every case whose body reaches a
//! `CM_Magic` dispatcher gives **exactly ten**, and they split cleanly in two: **two
//! spellbook messages** (`0x02C1` / `0x01A8`), which say *you have learned / forgotten
//! a spell* and have nothing to do with casting one, and **eight
//! enchantment-registry messages** (`0x02C2`–`0x02C8`, `0x0312`).
//!
//! **No cast enqueue, no windup, no fizzle, no spell-launched and no cast-done message
//! exists.** The whole cast sequence rides messages specified elsewhere, and each of
//! the ten dispatchers has exactly one call site in `.text`, inside the switch — so
//! the absence is a *read*, not a gap in the evidence.
//!
//! What that means for a client, concretely:
//!
//! - **The fizzle is `0x028A WeenieError` with `error == 1026`.** Not a flag, not a
//!   field, not an opcode. There is a second signal — a `PS_Fizzle` effect on the
//!   caster's own object — but that is the animation, and it arrives on the *other*
//!   dispatcher.
//! - **Every cast ends with `0x01C7 UseDone`, and `0x01C7` is not a magic message.**
//!   It is §3.8.7's generic "your last Use-class action is finished", shared with item
//!   uses, and this module deliberately does **not** decode it — [`crate::answers`]
//!   already does. 446,773 of the 1,882,765 on the wire belong to no cast at all.
//! - **`UseDone.result` is 0 even when the cast was refused.** The refusal is a
//!   *separate*, earlier `0x028A`. A client that reads only `UseDone.result` sees
//!   every cast succeed.
//! - **Three casts in four are refused with `0x028A 29` and that is normal**: the
//!   client has no cast gate, so it sends the next cast before the last is answered
//!   and the server says "not yet". Adding a client-side gate to avoid it changes the
//!   traffic away from retail.
//! - **A cast spans two dispatchers.** Five of the ten §3.10 carriers are `0xF7B0`
//!   game events on q9, two are **bare** on q9, and three are **bare on the q10 object
//!   dispatch** ([`CastEffect`]). A client that reads only queue 9 sees a cast with no
//!   gesture, no fizzle animation and no explosion.
//!
//! ## The enchantment half (§3.11)
//!
//! All eight are `0xF7B0`-wrapped on queue 9. The record they carry is §3.11.2's
//! [`Enchantment`] — the *same* record the login `0x0013 PlayerDescription` delivers
//! the whole registry in, which is why it lives here and `ac-object::qualities`
//! re-exports it rather than keeping a second copy. Two carriers, one record.
//!
//! Traps a codec gets wrong by default:
//!
//! - **`0x02C6` and `0x0312` carry no payload at all** — their dispatchers make no
//!   call and no cursor move. A decoder that expects a length or a flag word will
//!   over-read the next message.
//! - **The record is 60 bytes at version 0 and 64 at version 1**; retail always sends
//!   1, so `spell_set_id` is always present, and the tail must track the version field
//!   exactly.
//! - **The two `f64` time fields are OFFSETS, not timestamps.** The client stores
//!   `Timer::cur_time + wire`; for a buff that has been running a while the wire value
//!   is *negative*. This module keeps the wire value, and rebasing is the caller's.
//! - **`0x02C4 UpdateMultipleEnchantments` has a case in both builds and zero captured
//!   messages.** It is specified from the dispatch alone; retail sends the singular
//!   form one per enchantment instead.
//! - **`0x02C3`/`0x02C5` (Remove) and `0x02C7`/`0x02C8` (Dispel) are one code path.**
//!   The Dispel handlers are 15-byte forwarders that push a literal `0` where Remove
//!   pushes `1`, and that flag controls exactly one thing: whether the client writes
//!   *"<spell> has expired."* to the chat scroll. The registry effect is identical.
//!   [`MagicEvent::removal_is_announced`] is that flag.
//!
//! Verified by `cargo xtask parity magic-event`.

use crate::wire::{CodecError, PString, Reader, Writer};

/// The inbound ordered-event wrapper (`fragments.md` §3.8) — the same 12 bytes
/// [`crate::answers`] and [`crate::combatevents`] decode.
pub use crate::inbound::GAME_EVENT_MAGIC;

/// The magic-band inbound opcodes (§3.10.1's table and §3.11.1's).
///
/// `0x01C7 UseDone` and `0x02EB TransientString` are deliberately **absent**: they
/// are §3.8's, already decoded by [`crate::answers`], and re-decoding them here would
/// be the second source of truth §3.10.2 warns about.
pub mod opcode {
    // --- §3.10, the cast carriers this module owns ---------------------------------
    /// **Inbound** *"a spell is gone from your book"*. The outbound `0x01A8` is
    /// [`crate::magic`]'s delete-spell request — same opcode, same 4-byte payload,
    /// opposite direction, separated only by the wrapper.
    pub const MAGIC_REMOVE_SPELL: u32 = 0x01A8;
    /// `{u32 error}` — and `error == 1026` is **the fizzle**.
    pub const WEENIE_ERROR: u32 = 0x028A;
    /// `{u32 error, String text}` — the same refusal with a name substituted in.
    pub const WEENIE_ERROR_WITH_STRING: u32 = 0x028B;
    /// **Bare.** `{String words, String speaker, u32 speaker_id, u32 chat_type}` —
    /// how a cast's syllables reach everyone nearby, the caster included.
    pub const HEAR_SPEECH: u32 = 0x02BB;
    /// `{u32 spell_id}` — *you have learned a spell*.
    pub const MAGIC_UPDATE_SPELL: u32 = 0x02C1;
    /// **Bare.** `{String text, u32 chat_type}` — the top-level chat line.
    pub const TEXTBOX_STRING: u32 = 0xF7E0;

    // --- §3.11, the enchantment registry ------------------------------------------
    pub const MAGIC_UPDATE_ENCHANTMENT: u32 = 0x02C2;
    pub const MAGIC_REMOVE_ENCHANTMENT: u32 = 0x02C3;
    /// Zero captured, both builds have the case (§3.11.1).
    pub const MAGIC_UPDATE_MULTIPLE_ENCHANTMENTS: u32 = 0x02C4;
    pub const MAGIC_REMOVE_MULTIPLE_ENCHANTMENTS: u32 = 0x02C5;
    /// **Zero-byte payload.**
    pub const MAGIC_PURGE_ENCHANTMENTS: u32 = 0x02C6;
    pub const MAGIC_DISPEL_ENCHANTMENT: u32 = 0x02C7;
    pub const MAGIC_DISPEL_MULTIPLE_ENCHANTMENTS: u32 = 0x02C8;
    /// **Zero-byte payload.**
    pub const MAGIC_PURGE_BAD_ENCHANTMENTS: u32 = 0x0312;

    /// The two §3.10 carriers that arrive **bare** — their leading `u32` is the
    /// opcode itself, like `0x019E PlayerKilled` (§3.9.1).
    pub const BARE: [u32; 2] = [HEAR_SPEECH, TEXTBOX_STRING];

    /// The twelve that ride a `WOrderHdr` on queue 9.
    pub const WRAPPED: [u32; 12] = [
        MAGIC_REMOVE_SPELL,
        WEENIE_ERROR,
        WEENIE_ERROR_WITH_STRING,
        MAGIC_UPDATE_SPELL,
        MAGIC_UPDATE_ENCHANTMENT,
        MAGIC_REMOVE_ENCHANTMENT,
        MAGIC_UPDATE_MULTIPLE_ENCHANTMENTS,
        MAGIC_REMOVE_MULTIPLE_ENCHANTMENTS,
        MAGIC_PURGE_ENCHANTMENTS,
        MAGIC_DISPEL_ENCHANTMENT,
        MAGIC_DISPEL_MULTIPLE_ENCHANTMENTS,
        MAGIC_PURGE_BAD_ENCHANTMENTS,
    ];

    /// The eight §3.11 enchantment-registry opcodes, in opcode order.
    pub const ENCHANTMENT: [u32; 8] = [
        MAGIC_UPDATE_ENCHANTMENT,
        MAGIC_REMOVE_ENCHANTMENT,
        MAGIC_UPDATE_MULTIPLE_ENCHANTMENTS,
        MAGIC_REMOVE_MULTIPLE_ENCHANTMENTS,
        MAGIC_PURGE_ENCHANTMENTS,
        MAGIC_DISPEL_ENCHANTMENT,
        MAGIC_DISPEL_MULTIPLE_ENCHANTMENTS,
        MAGIC_PURGE_BAD_ENCHANTMENTS,
    ];

    /// The two spellbook messages — §3.10.7, and **not part of a cast**.
    pub const SPELLBOOK: [u32; 2] = [MAGIC_UPDATE_SPELL, MAGIC_REMOVE_SPELL];

    pub fn is_wrapped(op: u32) -> bool {
        WRAPPED.contains(&op)
    }
    pub fn is_bare(op: u32) -> bool {
        BARE.contains(&op)
    }
}

/// The three q10 **object-dispatch** opcodes a cast rides (§3.10.5). `objects.rs`
/// lists them in its dispatch switch and leaves them opaque; §3.10.5 is where their
/// payloads are specified, so their codec lives here beside the rest of the cast.
pub mod effect_opcode {
    /// `{u32 gid, s32 sound, f32 volume}` — 12 bytes.
    pub const SOUND_EVENT: u32 = 0xF750;
    /// `{u32 gid, u32 script_did}` — 8 bytes. **Zero captured**, in either partition.
    pub const PLAY_SCRIPT_ID: u32 = 0xF754;
    /// `{u32 gid, s32 script, f32 speed}` — 12 bytes. `script` is `PScriptType`.
    pub const PLAY_SCRIPT_TYPE: u32 = 0xF755;

    pub const ALL: [u32; 3] = [SOUND_EVENT, PLAY_SCRIPT_ID, PLAY_SCRIPT_TYPE];
}

// --- §3.11.2: the `Enchantment` record ------------------------------------------------

/// Which quality an enchantment moves and by how much (§3.11.2). `kind` is a
/// **composite** word (`EnchantmentTypeEnum`), not a plain property id — it is what
/// routes the record, and decomposing it is `ac_magic::enums`'.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StatMod {
    /// `_smod.type` at record offset +48.
    pub kind: u32,
    /// `_smod.key` — which quality it moves (an attribute / vital / skill / property).
    pub key: u32,
    /// `_smod.val` — **added** if Additive, **multiplied** if Multiplicative.
    pub value: f32,
}

/// One active enchantment — **60 bytes at version 0, 64 at version 1** (§3.11.2).
///
/// The unpacker refuses a payload under [`ENCHANTMENT_MIN_SIZE`] (its fixed head,
/// before the 12-byte `StatMod`) and the packer's fixed part is
/// [`ENCHANTMENT_PACK_SIZE`]. Retail always sends version 1, so every captured record
/// carries `spell_set_id` and is 64 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Enchantment {
    /// `_id` — **one `u32` key**, and the identity test is a compare of the whole
    /// dword. Compare 32 bits or you will remove the wrong entry (§3.11.3). Three
    /// places in the client split it (low 16 = spell id, high 16 = layer) and all
    /// three reject a spell id at or above `0x8000`, which is what a cooldown carries.
    pub id: u32,
    /// `_spell_category` — the stacking family; the low half of the second word.
    /// **Stack on the family you are SENT**, not on the one the local DAT gives that
    /// spell: 223 of 432,476 disagree because retail re-assigned them after the
    /// pinned portal shipped (`enums.md` §7.4 finding 15).
    pub category: u16,
    /// The high half of the second word. `1` means the `spell_set_id` tail is present,
    /// and every one of the 442,250 captured records is version 1.
    pub version: u16,
    /// `_power_level` — the same-category duel's first key (§3.11.6.5).
    pub power_level: i32,
    /// **The wire value.** The client stores `Timer::cur_time + wire`; the wire value
    /// is negative for an already-running effect.
    pub start_time_wire: f64,
    /// Seconds. **`-1.0` marks a permanent effect** and is the only non-positive value
    /// on the wire — no zero, no NaN, no other negative (§3.11.7).
    pub duration: f64,
    /// The caster's InstanceID — an item's id for an item enchantment.
    pub caster: u32,
    pub degrade_modifier: f32,
    pub degrade_limit: f32,
    /// **The wire value**, rebased exactly like [`Enchantment::start_time_wire`].
    pub last_time_degraded_wire: f64,
    /// `_start_time` AS STORED (`net/messages-inbound.md` §3.11.2): `Timer::cur_time + wire`,
    /// taken at the moment the message is read — [`Enchantment::rebase`], run by whoever
    /// unpacks the record into a registry (item ES1). The decoder has no clock and leaves
    /// it at the wire value (a clock of 0) until then.
    pub start_time: f64,
    /// `_last_time_degraded` as stored, rebased with the same clock.
    pub last_time_degraded: f64,
    pub stat_mod: StatMod,
    /// Present only when `version >= 1`.
    pub spell_set_id: Option<u32>,
}

/// §3.11.2 / §6I `[A7]`: `Enchantment::UnPack` refuses a payload under 48 bytes — its
/// fixed head, before the 12-byte `StatMod`.
pub const ENCHANTMENT_MIN_SIZE: usize = 48;
/// §6I `[A7]`: `GetPackSize`'s fixed part. 52 + the 8-byte `StatMod` tail the packer
/// writes separately gives the 60-byte version-0 record.
pub const ENCHANTMENT_PACK_SIZE: usize = 52;
/// `INVALID_TIME`, read out of the compared global rather than assumed (§6I `[A6]`).
/// A `_duration` equal to this marks a **permanent** effect: it never restacks, never
/// displaces one, and survives both purges.
pub const INVALID_TIME: f64 = -1.0;

impl Enchantment {
    pub fn read(r: &mut Reader<'_>) -> Result<Enchantment, CodecError> {
        let id = r.u32()?;
        let packed = r.u32()?;
        let version = (packed >> 16) as u16;
        Ok(Enchantment {
            id,
            category: (packed & 0xFFFF) as u16,
            version,
            power_level: r.i32()?,
            start_time_wire: r.f64()?,
            duration: r.f64()?,
            caster: r.u32()?,
            degrade_modifier: r.f32()?,
            degrade_limit: r.f32()?,
            last_time_degraded_wire: r.f64()?,
            // The stored pair, until [`Enchantment::rebase`] stamps them (a clock of 0).
            start_time: 0.0,
            last_time_degraded: 0.0,
            stat_mod: StatMod {
                kind: r.u32()?,
                key: r.u32()?,
                value: r.f32()?,
            },
            // §6I [B] gates that this tail tracks the version field exactly.
            spell_set_id: if version >= 1 { Some(r.u32()?) } else { None },
        })
    }

    pub fn write(&self, w: &mut Writer) {
        w.u32(self.id);
        w.u32(((self.version as u32) << 16) | self.category as u32);
        w.i32(self.power_level);
        w.f64(self.start_time_wire);
        w.f64(self.duration);
        w.u32(self.caster);
        w.f32(self.degrade_modifier);
        w.f32(self.degrade_limit);
        w.f64(self.last_time_degraded_wire);
        w.u32(self.stat_mod.kind);
        w.u32(self.stat_mod.key);
        w.f32(self.stat_mod.value);
        if let Some(s) = self.spell_set_id {
            w.u32(s);
        }
    }

    /// 60 or 64 — the two sizes §3.11.2 pins out of both images.
    pub fn wire_len(&self) -> usize {
        if self.spell_set_id.is_some() {
            64
        } else {
            60
        }
    }

    /// **The low 16 bits of `_id`.** The three client sites that split the key mask
    /// exactly this way; the whole dword remains the identity (§3.11.3).
    pub fn spell_id(&self) -> u16 {
        (self.id & 0xFFFF) as u16
    }

    /// **The high 16 bits of `_id`** — ACE calls it the layer, and the wire agrees it
    /// behaves like a re-cast counter. The client never interprets it; nothing bounds
    /// it, so a `u16` is the only safe type.
    pub fn layer(&self) -> u16 {
        (self.id >> 16) as u16
    }

    /// §3.11.3: a spell id at or above `0x8000` **is not a spell** — it is a cooldown
    /// pseudo-id the spell table cannot resolve, which is exactly why all three
    /// masking sites reject the range. The consequence a client must reproduce: **a
    /// cooldown that ends prints nothing**, because the chat line needs a name.
    pub fn spell_id_is_resolvable(&self) -> bool {
        self.spell_id() < 0x8000
    }

    /// §3.11.7: `-1.0` and nothing else. Tested by bit pattern, because the claim is
    /// about the constant the client compares against.
    pub fn is_permanent(&self) -> bool {
        self.duration.to_bits() == INVALID_TIME.to_bits()
    }

    /// What retail stores: `Timer::cur_time + wire` (§3.11.2), for a given clock. The
    /// **only** place in the whole band the clock is read — see §3.11.7.
    pub fn start_time_at(&self, cur_time: f64) -> f64 {
        cur_time + self.start_time_wire
    }
    /// Likewise for the degrade clock.
    pub fn last_time_degraded_at(&self, cur_time: f64) -> f64 {
        cur_time + self.last_time_degraded_wire
    }

    /// `Enchantment::UnPack`'s two rebases (§3.11.2 / §3.11.7): the stored
    /// [`Enchantment::start_time`] / [`Enchantment::last_time_degraded`] :=
    /// `Timer::cur_time + wire`, with `cur_time` the clock when the message is READ —
    /// every add, every refresh (a record re-sent under the same id re-stamps), every
    /// login-registry record.
    pub fn rebase(&mut self, cur_time: f64) {
        self.start_time = self.start_time_at(cur_time);
        self.last_time_degraded = self.last_time_degraded_at(cur_time);
    }
}

/// `PackableList<Enchantment>` — `{u32 count, count × Enchantment}` (§3.11.1).
fn read_enchantment_list(r: &mut Reader<'_>) -> Result<Vec<Enchantment>, CodecError> {
    let count = r.u32()? as usize;
    // A bogus count is a lie about the message, not a reason to allocate gigabytes:
    // check the *minimum* each element needs before reserving.
    let need = count.saturating_mul(ENCHANTMENT_MIN_SIZE);
    if r.remaining() < need {
        return Err(CodecError::Truncated {
            at: r.pos(),
            need,
            have: r.remaining(),
        });
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(Enchantment::read(r)?);
    }
    Ok(out)
}

fn write_enchantment_list(w: &mut Writer, list: &[Enchantment]) {
    w.u32(list.len() as u32);
    for e in list {
        e.write(w);
    }
}

fn read_key_list(r: &mut Reader<'_>) -> Result<Vec<u32>, CodecError> {
    let count = r.u32()? as usize;
    let need = count.saturating_mul(4);
    if r.remaining() < need {
        return Err(CodecError::Truncated {
            at: r.pos(),
            need,
            have: r.remaining(),
        });
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.u32()?);
    }
    Ok(out)
}

fn write_key_list(w: &mut Writer, keys: &[u32]) {
    w.u32(keys.len() as u32);
    for k in keys {
        w.u32(*k);
    }
}

// --- the events ------------------------------------------------------------------------

/// One decoded magic-band message (§3.10.1's and §3.11.1's tables).
///
/// The floats are carried as values and encoded by bit reinterpretation, so a
/// re-encode is a **byte identity** and not a float normalisation — §6I `[B]`'s bar.
#[derive(Debug, Clone, PartialEq)]
pub enum MagicEvent {
    // --- §3.10: the cast carriers -------------------------------------------------
    /// `0x028A` — the refusal. **`error == 1026` is the fizzle**; `29` (the dominant
    /// code, 89.3 % of all of them) is the server serialising casts and is *normal*.
    WeenieError { error: u32 },
    /// `0x028B` — the same refusal with a name substituted into the sentence.
    WeenieErrorWithString { error: u32, text: PString },
    /// `0x02BB` (**bare**) — the spell's words, and the general local-speech message.
    ///
    /// **The two strings come before the two ids, and `words` comes before
    /// `speaker`.** Both are `PStringBase<char>`, so the wire cannot settle it; the
    /// order is read out of the dispatcher, which unpacks two strings and only then
    /// the two trailing dwords (§6H `[A3]`). A cast uses `chat_type == 0x11`.
    HearSpeech {
        words: PString,
        speaker: PString,
        speaker_id: u32,
        chat_type: u32,
    },
    /// `0xF7E0` (**bare**) — *"You cast … on …"*. A chat line and nothing more: the
    /// client renders it and writes no state. A cast uses `chat_type == 0x07`.
    TextboxString { text: PString, chat_type: u32 },
    /// `0x02C1` — *you have learned a spell*. **Not part of a cast**: exactly one of
    /// the 1,450,057 measured casts had one in its window.
    MagicUpdateSpell { spell_id: u32 },
    /// `0x01A8` — *you have forgotten a spell*. The same body as the add outside the
    /// relocation mask; only the call slots differ.
    MagicRemoveSpell { spell_id: u32 },

    // --- §3.11: the enchantment registry ------------------------------------------
    /// `0x02C2` — **64 bytes and nothing else** over 262,919 captured records.
    MagicUpdateEnchantment(Box<Enchantment>),
    /// `0x02C3` — remove one key, **and announce it** ("… has expired.").
    MagicRemoveEnchantment { key: u32 },
    /// `0x02C4` — the plural form of `0x02C2`. A case in both builds, **zero captured
    /// messages**; specified from the dispatch alone.
    MagicUpdateMultipleEnchantments(Vec<Enchantment>),
    /// `0x02C5` — remove a list of keys, announced. Observed 2–12 keys.
    MagicRemoveMultipleEnchantments(Vec<u32>),
    /// `0x02C6` — **no payload**. Clears the mult and add lists of everything
    /// temporary; spares the cooldown list, vitae, and every permanent.
    MagicPurgeEnchantments,
    /// `0x02C7` — the **silent** twin of `0x02C3`. Same registry effect.
    MagicDispelEnchantment { key: u32 },
    /// `0x02C8` — the silent twin of `0x02C5`. Observed 1–49 keys.
    MagicDispelMultipleEnchantments(Vec<u32>),
    /// `0x0312` — **no payload**. Like `0x02C6` but spares `Beneficial` records too.
    MagicPurgeBadEnchantments,
}

impl MagicEvent {
    pub fn opcode(&self) -> u32 {
        use opcode as o;
        match self {
            MagicEvent::WeenieError { .. } => o::WEENIE_ERROR,
            MagicEvent::WeenieErrorWithString { .. } => o::WEENIE_ERROR_WITH_STRING,
            MagicEvent::HearSpeech { .. } => o::HEAR_SPEECH,
            MagicEvent::TextboxString { .. } => o::TEXTBOX_STRING,
            MagicEvent::MagicUpdateSpell { .. } => o::MAGIC_UPDATE_SPELL,
            MagicEvent::MagicRemoveSpell { .. } => o::MAGIC_REMOVE_SPELL,
            MagicEvent::MagicUpdateEnchantment(_) => o::MAGIC_UPDATE_ENCHANTMENT,
            MagicEvent::MagicRemoveEnchantment { .. } => o::MAGIC_REMOVE_ENCHANTMENT,
            MagicEvent::MagicUpdateMultipleEnchantments(_) => o::MAGIC_UPDATE_MULTIPLE_ENCHANTMENTS,
            MagicEvent::MagicRemoveMultipleEnchantments(_) => o::MAGIC_REMOVE_MULTIPLE_ENCHANTMENTS,
            MagicEvent::MagicPurgeEnchantments => o::MAGIC_PURGE_ENCHANTMENTS,
            MagicEvent::MagicDispelEnchantment { .. } => o::MAGIC_DISPEL_ENCHANTMENT,
            MagicEvent::MagicDispelMultipleEnchantments(_) => o::MAGIC_DISPEL_MULTIPLE_ENCHANTMENTS,
            MagicEvent::MagicPurgeBadEnchantments => o::MAGIC_PURGE_BAD_ENCHANTMENTS,
        }
    }

    /// The client symbol, for logs and the parity census.
    pub fn name(&self) -> &'static str {
        match self {
            MagicEvent::WeenieError { .. } => "WeenieError",
            MagicEvent::WeenieErrorWithString { .. } => "WeenieErrorWithString",
            MagicEvent::HearSpeech { .. } => "HearSpeech",
            MagicEvent::TextboxString { .. } => "TextboxString",
            MagicEvent::MagicUpdateSpell { .. } => "MagicUpdateSpell",
            MagicEvent::MagicRemoveSpell { .. } => "MagicRemoveSpell",
            MagicEvent::MagicUpdateEnchantment(_) => "MagicUpdateEnchantment",
            MagicEvent::MagicRemoveEnchantment { .. } => "MagicRemoveEnchantment",
            MagicEvent::MagicUpdateMultipleEnchantments(_) => "MagicUpdateMultipleEnchantments",
            MagicEvent::MagicRemoveMultipleEnchantments(_) => "MagicRemoveMultipleEnchantments",
            MagicEvent::MagicPurgeEnchantments => "MagicPurgeEnchantments",
            MagicEvent::MagicDispelEnchantment { .. } => "MagicDispelEnchantment",
            MagicEvent::MagicDispelMultipleEnchantments(_) => "MagicDispelMultipleEnchantments",
            MagicEvent::MagicPurgeBadEnchantments => "MagicPurgeBadEnchantments",
        }
    }

    /// Is this one of §3.11's eight?
    pub fn is_enchantment(&self) -> bool {
        opcode::ENCHANTMENT.contains(&self.opcode())
    }

    /// §3.11.4: Remove and Dispel are **one code path**; the only difference is
    /// whether the client writes *"<spell name> has expired."* to the chat scroll.
    /// `None` for anything that removes nothing.
    ///
    /// Being blunt about the direction, because the names invite the opposite reading:
    /// `0x02C3` is not "the server removing a buff" and `0x02C7` "the player
    /// dispelling one". Both are the server removing a buff; one announces it.
    pub fn removal_is_announced(&self) -> Option<bool> {
        match self {
            MagicEvent::MagicRemoveEnchantment { .. }
            | MagicEvent::MagicRemoveMultipleEnchantments(_) => Some(true),
            MagicEvent::MagicDispelEnchantment { .. }
            | MagicEvent::MagicDispelMultipleEnchantments(_) => Some(false),
            _ => None,
        }
    }

    /// The keys this event removes, in wire order — one for the singular forms, many
    /// for the list forms, none for anything else. A key that matches nothing is not
    /// an error (§3.11.6.3).
    pub fn removal_keys(&self) -> &[u32] {
        match self {
            MagicEvent::MagicRemoveEnchantment { key }
            | MagicEvent::MagicDispelEnchantment { key } => std::slice::from_ref(key),
            MagicEvent::MagicRemoveMultipleEnchantments(k)
            | MagicEvent::MagicDispelMultipleEnchantments(k) => k,
            _ => &[],
        }
    }

    /// The records this event applies, in wire order.
    pub fn applied(&self) -> &[Enchantment] {
        match self {
            MagicEvent::MagicUpdateEnchantment(e) => std::slice::from_ref(e),
            MagicEvent::MagicUpdateMultipleEnchantments(v) => v,
            _ => &[],
        }
    }

    fn read(op: u32, r: &mut Reader<'_>) -> Result<MagicEvent, CodecError> {
        use opcode as o;
        Ok(match op {
            o::WEENIE_ERROR => MagicEvent::WeenieError { error: r.u32()? },
            o::WEENIE_ERROR_WITH_STRING => MagicEvent::WeenieErrorWithString {
                error: r.u32()?,
                text: r.pstring()?,
            },
            // Two strings, THEN the two ids -- §6H [A3]'s UnPack count.
            o::HEAR_SPEECH => MagicEvent::HearSpeech {
                words: r.pstring()?,
                speaker: r.pstring()?,
                speaker_id: r.u32()?,
                chat_type: r.u32()?,
            },
            o::TEXTBOX_STRING => MagicEvent::TextboxString {
                text: r.pstring()?,
                chat_type: r.u32()?,
            },
            o::MAGIC_UPDATE_SPELL => MagicEvent::MagicUpdateSpell { spell_id: r.u32()? },
            o::MAGIC_REMOVE_SPELL => MagicEvent::MagicRemoveSpell { spell_id: r.u32()? },
            o::MAGIC_UPDATE_ENCHANTMENT => {
                MagicEvent::MagicUpdateEnchantment(Box::new(Enchantment::read(r)?))
            }
            o::MAGIC_REMOVE_ENCHANTMENT => MagicEvent::MagicRemoveEnchantment { key: r.u32()? },
            o::MAGIC_UPDATE_MULTIPLE_ENCHANTMENTS => {
                MagicEvent::MagicUpdateMultipleEnchantments(read_enchantment_list(r)?)
            }
            o::MAGIC_REMOVE_MULTIPLE_ENCHANTMENTS => {
                MagicEvent::MagicRemoveMultipleEnchantments(read_key_list(r)?)
            }
            // Reads nothing. The dispatcher makes no call and tail-jumps.
            o::MAGIC_PURGE_ENCHANTMENTS => MagicEvent::MagicPurgeEnchantments,
            o::MAGIC_DISPEL_ENCHANTMENT => MagicEvent::MagicDispelEnchantment { key: r.u32()? },
            o::MAGIC_DISPEL_MULTIPLE_ENCHANTMENTS => {
                MagicEvent::MagicDispelMultipleEnchantments(read_key_list(r)?)
            }
            o::MAGIC_PURGE_BAD_ENCHANTMENTS => MagicEvent::MagicPurgeBadEnchantments,
            _ => return Err(CodecError::UnknownObjectOpcode { opcode: op }),
        })
    }

    fn write(&self, w: &mut Writer) {
        match self {
            MagicEvent::WeenieError { error } => w.u32(*error),
            MagicEvent::WeenieErrorWithString { error, text } => {
                w.u32(*error);
                w.pstring(text);
            }
            MagicEvent::HearSpeech {
                words,
                speaker,
                speaker_id,
                chat_type,
            } => {
                w.pstring(words);
                w.pstring(speaker);
                w.u32(*speaker_id);
                w.u32(*chat_type);
            }
            MagicEvent::TextboxString { text, chat_type } => {
                w.pstring(text);
                w.u32(*chat_type);
            }
            MagicEvent::MagicUpdateSpell { spell_id }
            | MagicEvent::MagicRemoveSpell { spell_id } => w.u32(*spell_id),
            MagicEvent::MagicUpdateEnchantment(e) => e.write(w),
            MagicEvent::MagicRemoveEnchantment { key }
            | MagicEvent::MagicDispelEnchantment { key } => w.u32(*key),
            MagicEvent::MagicUpdateMultipleEnchantments(v) => write_enchantment_list(w, v),
            MagicEvent::MagicRemoveMultipleEnchantments(k)
            | MagicEvent::MagicDispelMultipleEnchantments(k) => write_key_list(w, k),
            MagicEvent::MagicPurgeEnchantments | MagicEvent::MagicPurgeBadEnchantments => {}
        }
    }
}

/// One magic-band message as it arrived: the wrapper it wore, and the event itself.
#[derive(Debug, Clone, PartialEq)]
pub struct MagicEventMessage {
    /// `Some((iid, sequence))` for the twelve wrapped in a `WOrderHdr`; `None` for the
    /// two bare ones. Kept verbatim so a re-encode is byte-exact.
    pub header: Option<(u32, u32)>,
    pub event: MagicEvent,
}

impl MagicEventMessage {
    /// Decode one complete reassembled queue-9 blob.
    ///
    /// `None` means "not one of the fourteen" — the caller's other q9 decoders get it.
    /// Recognition is by wrapper **then** opcode for the wrapped set, and by the
    /// leading `u32` for the bare pair; nothing is read from a guessed offset.
    pub fn decode(blob: &[u8]) -> Option<Result<MagicEventMessage, CodecError>> {
        let (mut r, header) =
            crate::inbound::event_preamble(blob, opcode::is_wrapped, opcode::is_bare)?;
        let op = match r.u32() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let event = match MagicEvent::read(op, &mut r) {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        // Exact consumption is the layout check: a short read is `Truncated`, a long
        // one `TrailingBytes`. This is what catches a purge decoded as if it carried
        // a count, and a 60-byte read of a 64-byte record.
        if let Err(e) = r.finish() {
            return Some(Err(e));
        }
        Some(Ok(MagicEventMessage { header, event }))
    }

    /// The mirror of [`MagicEventMessage::decode`] — captured bytes come back exactly.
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

    /// Does this opcode's wrapper class match what §3.10.1 / §3.11.1 state? A wrapped
    /// opcode arriving bare (or the reverse) is a wire fact worth failing on.
    pub fn wrapper_is_correct(&self) -> bool {
        self.header.is_some() == opcode::is_wrapped(self.event.opcode())
    }
}

// --- §3.10.5: the three q10 effects -----------------------------------------------------

/// One of the three **bare, q10 object-dispatch** effect messages a cast rides
/// (§3.10.5).
///
/// The handlers look the object up in `CObjectMaint`; if it is not there yet the blob
/// is **re-queued for that object** rather than dropped — so an effect can legitimately
/// arrive before the thing it plays on. Nothing in `0xF755` or `0xF750` says "this is
/// yours" except the `gid`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CastEffect {
    /// `0xF755` — 12 bytes. `script` is the client's own `PScriptType`; `PS_Fizzle`
    /// (`0x51`) is the *animation* of the fizzle `0x028A 1026` states. `speed` is the
    /// INTENSITY `GetScript` selects a rung by (§3.10.5's A·R271 correction — not a
    /// multiplier), `1.0` in 6,630,781 of the captured messages.
    PlayScriptType { gid: u32, script: i32, speed: f32 },
    /// `0xF750` — 12 bytes. The **same shape**: the two handlers are byte-identical
    /// outside the relocation mask in both builds, which is exactly why the two
    /// messages have the same layout.
    SoundEvent { gid: u32, sound: i32, volume: f32 },
    /// `0xF754` — 8 bytes. Names the script by DAT id rather than by type. **Zero
    /// captured**, in either partition; specified from the dispatch alone.
    PlayScriptId { gid: u32, script_did: u32 },
}

impl CastEffect {
    pub fn opcode(&self) -> u32 {
        use effect_opcode as o;
        match self {
            CastEffect::PlayScriptType { .. } => o::PLAY_SCRIPT_TYPE,
            CastEffect::SoundEvent { .. } => o::SOUND_EVENT,
            CastEffect::PlayScriptId { .. } => o::PLAY_SCRIPT_ID,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            CastEffect::PlayScriptType { .. } => "PlayScriptType",
            CastEffect::SoundEvent { .. } => "SoundEvent",
            CastEffect::PlayScriptId { .. } => "PlayScriptID",
        }
    }

    /// The object the effect plays on.
    pub fn gid(&self) -> u32 {
        match *self {
            CastEffect::PlayScriptType { gid, .. }
            | CastEffect::SoundEvent { gid, .. }
            | CastEffect::PlayScriptId { gid, .. } => gid,
        }
    }

    /// 12 / 12 / 8 — §6H `[A5]`'s payload word counts plus the opcode.
    pub fn blob_len(&self) -> usize {
        match self {
            CastEffect::PlayScriptType { .. } | CastEffect::SoundEvent { .. } => 16,
            CastEffect::PlayScriptId { .. } => 12,
        }
    }

    /// Decode one complete reassembled q10 blob. `None` means "not one of the three".
    pub fn decode(blob: &[u8]) -> Option<Result<CastEffect, CodecError>> {
        use effect_opcode as o;
        if blob.len() < 4 {
            return None;
        }
        let op = u32::from_le_bytes(blob[0..4].try_into().expect("len >= 4"));
        if !o::ALL.contains(&op) {
            return None;
        }
        let mut r = Reader::new(blob);
        let go = || -> Result<CastEffect, CodecError> {
            let _ = r.u32()?;
            let e = match op {
                o::PLAY_SCRIPT_TYPE => CastEffect::PlayScriptType {
                    gid: r.u32()?,
                    script: r.i32()?,
                    speed: r.f32()?,
                },
                o::SOUND_EVENT => CastEffect::SoundEvent {
                    gid: r.u32()?,
                    sound: r.i32()?,
                    volume: r.f32()?,
                },
                _ => CastEffect::PlayScriptId {
                    gid: r.u32()?,
                    script_did: r.u32()?,
                },
            };
            r.finish()?;
            Ok(e)
        };
        Some(go())
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.u32(self.opcode());
        match *self {
            CastEffect::PlayScriptType { gid, script, speed } => {
                w.u32(gid);
                w.i32(script);
                w.f32(speed);
            }
            CastEffect::SoundEvent { gid, sound, volume } => {
                w.u32(gid);
                w.i32(sound);
                w.f32(volume);
            }
            CastEffect::PlayScriptId { gid, script_did } => {
                w.u32(gid);
                w.u32(script_did);
            }
        }
        w.into_inner()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ench(id: u32, kind: u32, duration: f64) -> Enchantment {
        Enchantment {
            id,
            category: 331,
            version: 1,
            power_level: 4,
            start_time_wire: -12.5,
            duration,
            caster: 0x5000_0001,
            degrade_modifier: 0.0,
            degrade_limit: 0.0,
            last_time_degraded_wire: -12.5,
            start_time: 0.0,
            last_time_degraded: 0.0,
            stat_mod: StatMod {
                kind,
                key: 1,
                value: 30.0,
            },
            spell_set_id: Some(0),
        }
    }

    fn wrapped(e: MagicEvent) -> MagicEventMessage {
        MagicEventMessage {
            header: Some((0x1234_5678, 9)),
            event: e,
        }
    }
    fn bare(e: MagicEvent) -> MagicEventMessage {
        MagicEventMessage {
            header: None,
            event: e,
        }
    }

    fn roundtrip(m: MagicEventMessage) -> Vec<u8> {
        let bytes = m.encode();
        let back = MagicEventMessage::decode(&bytes)
            .expect("recognised")
            .expect("decodes");
        assert_eq!(back, m);
        assert_eq!(back.encode(), bytes, "re-encode not byte-identical");
        assert!(back.wrapper_is_correct(), "{m:?} wore the wrong wrapper");
        bytes
    }

    #[test]
    fn every_opcode_roundtrips_in_the_wrapper_class_the_spec_states() {
        // §3.10.1 + §3.11.1: twelve wrapped, two bare, and nothing else.
        for e in [
            MagicEvent::WeenieError { error: 1026 },
            MagicEvent::WeenieErrorWithString {
                error: 1307,
                text: PString::new("Olthoi Soldier"),
            },
            MagicEvent::MagicUpdateSpell { spell_id: 2083 },
            MagicEvent::MagicRemoveSpell { spell_id: 2083 },
            MagicEvent::MagicUpdateEnchantment(Box::new(ench(0x0001_0823, 0x0200_9001, 1800.0))),
            MagicEvent::MagicRemoveEnchantment { key: 0x0001_0823 },
            MagicEvent::MagicUpdateMultipleEnchantments(vec![
                ench(0x0001_0823, 0x0200_9001, 1800.0),
                ench(0x0002_0824, 0x0000_5008, INVALID_TIME),
            ]),
            MagicEvent::MagicRemoveMultipleEnchantments(vec![1, 2, 3]),
            MagicEvent::MagicPurgeEnchantments,
            MagicEvent::MagicDispelEnchantment { key: 0x0001_0823 },
            MagicEvent::MagicDispelMultipleEnchantments(vec![9]),
            MagicEvent::MagicPurgeBadEnchantments,
        ] {
            roundtrip(wrapped(e));
        }
        for e in [
            MagicEvent::HearSpeech {
                words: PString::new("Malar Ealoi"),
                speaker: PString::new("Ashen Keeper"),
                speaker_id: 0x5000_0001,
                chat_type: 0x11,
            },
            MagicEvent::TextboxString {
                text: PString::new("You cast Incantation of Focus Self"),
                chat_type: 0x07,
            },
        ] {
            roundtrip(bare(e));
        }
    }

    #[test]
    fn the_two_purges_are_the_opcode_alone() {
        // §3.11.1: their dispatchers make no call and no cursor move. A decoder that
        // expects a length or a flag word over-reads the next message -- so the
        // wrapped blob must be exactly the 12-byte header plus the 4-byte opcode.
        for e in [
            MagicEvent::MagicPurgeEnchantments,
            MagicEvent::MagicPurgeBadEnchantments,
        ] {
            assert_eq!(roundtrip(wrapped(e)).len(), 16);
        }
    }

    #[test]
    fn a_purge_carrying_a_count_word_is_refused() {
        // The exact-consumption gate is what proves "zero-byte payload": append four
        // bytes and the decode must fail rather than silently ignore them.
        let mut bytes = wrapped(MagicEvent::MagicPurgeEnchantments).encode();
        bytes.extend_from_slice(&0u32.to_le_bytes());
        assert!(MagicEventMessage::decode(&bytes)
            .expect("recognised")
            .is_err());
    }

    #[test]
    fn the_enchantment_record_is_64_bytes_at_version_1_and_60_at_version_0() {
        // §3.11.2, and §6I [B] gates that the tail tracks the version field exactly.
        let mut e = ench(1, 0x0000_9004, 60.0);
        assert_eq!(e.wire_len(), 64);
        let wrapped_len = roundtrip(wrapped(MagicEvent::MagicUpdateEnchantment(Box::new(e)))).len();
        assert_eq!(wrapped_len, 16 + 64);

        e.version = 0;
        e.spell_set_id = None;
        assert_eq!(e.wire_len(), 60);
        let wrapped_len = roundtrip(wrapped(MagicEvent::MagicUpdateEnchantment(Box::new(e)))).len();
        assert_eq!(wrapped_len, 16 + 60);
    }

    #[test]
    fn the_key_is_one_dword_that_splits_two_ways() {
        // §3.11.3: the identity is the whole `u32`; the three masking sites take the
        // low 16 as the spell and reject 0x8000 and up, which is what a cooldown is.
        let e = ench(0x0003_0823, 0x0000_9004, 60.0);
        assert_eq!(e.spell_id(), 0x0823);
        assert_eq!(e.layer(), 3);
        assert!(e.spell_id_is_resolvable());

        let cooldown = ench(0x0000_8001, 0x0100_0000, 60.0);
        assert!(
            !cooldown.spell_id_is_resolvable(),
            "a cooldown's pseudo-id is not a spell, which is why its end prints nothing"
        );

        // The whole dword is the identity: two records sharing a spell id but not a
        // layer are different entries.
        assert_ne!(ench(0x0001_0823, 0, 1.0).id, ench(0x0002_0823, 0, 1.0).id);
    }

    #[test]
    fn permanent_is_minus_one_by_bit_pattern_and_nothing_else() {
        // §3.11.7: the only non-positive duration on the wire is the marker itself.
        assert!(ench(1, 0, INVALID_TIME).is_permanent());
        for d in [0.0f64, 1.0, 60.0, -2.0, f64::NAN] {
            assert!(!ench(1, 0, d).is_permanent(), "{d}");
        }
    }

    #[test]
    fn remove_and_dispel_differ_only_in_whether_the_client_speaks() {
        // §3.11.4: one code path, one flag, and the flag is a chat line.
        let key = 0x0001_0823;
        assert_eq!(
            MagicEvent::MagicRemoveEnchantment { key }.removal_is_announced(),
            Some(true)
        );
        assert_eq!(
            MagicEvent::MagicDispelEnchantment { key }.removal_is_announced(),
            Some(false)
        );
        assert_eq!(
            MagicEvent::MagicRemoveEnchantment { key }.removal_keys(),
            MagicEvent::MagicDispelEnchantment { key }.removal_keys()
        );
        assert_eq!(
            MagicEvent::MagicPurgeEnchantments.removal_is_announced(),
            None
        );
    }

    #[test]
    fn hear_speech_is_two_strings_then_two_ids() {
        // §6H [A3]: both strings are PStringBase<char>, so a byte-exact round trip is
        // satisfied with them swapped. Pin the order by decoding a hand-built blob
        // and checking which string landed in which field.
        let m = bare(MagicEvent::HearSpeech {
            words: PString::new("Malar"),
            speaker: PString::new("Xy"),
            speaker_id: 0x5000_0001,
            chat_type: 0x11,
        });
        let bytes = roundtrip(m);
        // opcode, then the first string's u16 length prefix immediately after it.
        assert_eq!(&bytes[0..4], &opcode::HEAR_SPEECH.to_le_bytes());
        assert_eq!(u16::from_le_bytes(bytes[4..6].try_into().unwrap()), 5);
        assert_eq!(&bytes[6..11], b"Malar");
    }

    #[test]
    fn the_inbound_remove_spell_is_recognised_only_through_the_f7b0_wrapper() {
        // §3.10.7: same opcode in both directions, same 4-byte payload. A decoder
        // that keys on the opcode alone mixes them and nothing else catches it.
        let bytes = roundtrip(wrapped(MagicEvent::MagicRemoveSpell { spell_id: 157 }));
        assert_eq!(&bytes[0..4], &GAME_EVENT_MAGIC.to_le_bytes());
        let mut outbound = bytes.clone();
        outbound[0..4].copy_from_slice(&0xF7B1u32.to_le_bytes());
        assert!(
            MagicEventMessage::decode(&outbound).is_none(),
            "an 0xF7B1-wrapped 0x01A8 is the outbound request, not this"
        );
    }

    #[test]
    fn the_three_q10_effects_roundtrip_at_their_specced_sizes() {
        // §3.10.5: 12 / 12 / 8 bytes of payload.
        for (e, len) in [
            (
                CastEffect::PlayScriptType {
                    gid: 0x5000_0001,
                    script: 0x51,
                    speed: 1.0,
                },
                16,
            ),
            (
                CastEffect::SoundEvent {
                    gid: 0x8000_0001,
                    sound: 12,
                    volume: 1.0,
                },
                16,
            ),
            (
                CastEffect::PlayScriptId {
                    gid: 0x8000_0001,
                    script_did: 0x0100_0001,
                },
                12,
            ),
        ] {
            let bytes = e.encode();
            assert_eq!(bytes.len(), len, "{e:?}");
            assert_eq!(e.blob_len(), len);
            let back = CastEffect::decode(&bytes)
                .expect("recognised")
                .expect("decodes");
            assert_eq!(back, e);
            assert_eq!(back.encode(), bytes);
        }
        assert!(CastEffect::decode(&0xF74Cu32.to_le_bytes()).is_none());
    }

    #[test]
    fn the_floats_are_a_byte_identity_not_a_round_trip() {
        // §6I [B]: the re-encode cannot be passed by a lossy conversion, so every bit
        // pattern must survive -- including ones no real duration produces.
        for bits in [
            0x0000_0000_0000_0000u64,
            0x8000_0000_0000_0000, // -0.0, which is NOT the permanent marker
            0xBFF0_0000_0000_0000, // -1.0, which is
            0x7FF8_0000_0000_0001, // a signalling NaN
            0x0000_0000_0000_0001, // the smallest subnormal
        ] {
            let mut e = ench(1, 0x0000_9004, f64::from_bits(bits));
            e.start_time_wire = f64::from_bits(bits);
            let mut w = Writer::new();
            e.write(&mut w);
            let buf = w.into_inner();
            let mut r = Reader::new(&buf);
            let back = Enchantment::read(&mut r).expect("decodes");
            let mut w2 = Writer::new();
            back.write(&mut w2);
            assert_eq!(w2.into_inner(), buf, "{bits:#018x} re-encoded differently");
        }
    }

    #[test]
    fn a_hostile_list_count_does_not_allocate() {
        // A count of 0xFFFFFFFF with no elements behind it is Truncated, not an OOM.
        let mut w = Writer::new();
        w.u32(GAME_EVENT_MAGIC);
        w.u32(0);
        w.u32(0);
        w.u32(opcode::MAGIC_UPDATE_MULTIPLE_ENCHANTMENTS);
        w.u32(u32::MAX);
        let bytes = w.into_inner();
        assert!(MagicEventMessage::decode(&bytes)
            .expect("recognised")
            .is_err());
    }
}

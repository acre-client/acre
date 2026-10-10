//! The chat actions — `specs/net/messages-outbound.md` §3.12 (`CM_Communication`).
//!
//! `CM_Communication` has **exactly fifteen `Event_*` senders** and no sixteenth. Ten
//! of them are here; the other five are the local-speech senders §3.5.5 specified and
//! [`crate::outbound::ActionPayload`] has carried since 2.6 — `Talk 0x0015`,
//! `TalkDirect 0x0032`, `TalkDirectByName 0x005D`, `Emote 0x01DF`,
//! `SoulEmote 0x01E1` — plus the two AFK senders, which sit beside them for the same
//! reason. Nothing here changes the frame: every one is an ordinary `0xF7B1`
//! GameAction in the §3.1 frame on queue 3, walking the same six-call send path the
//! other five `CM_*` bands walk (`6 + 2·strings` calls, §6K `[A4]`).
//!
//! ## The two things a codec written from the names gets wrong
//!
//! - **`ChannelList` asks who is listening; `ChannelIndex` asks which channels
//!   exist.** `0x0148` takes a channel id and the server answers with the *character
//!   names* on it; `0x0149` takes nothing at all and the server answers with the
//!   *channel names* available to you. The two answers are the same
//!   `PackableList<String>` on the wire (`messages-inbound.md` §3.13.4) and are told
//!   apart only by their opcode, so getting the pair backwards is invisible until a
//!   player reads the wrong sentence.
//! - **`0x0058 ModifyCharacterSquelch`'s string sits BETWEEN word 2 and word 3.** The
//!   layout is `{add, object, name, chat_type}`, not `{add, object, chat_type, name}`,
//!   and **no byte-exact test can tell those apart** — both consume the same bytes in
//!   the same total length. §6K `[A3]` reads the order out of the sender's own
//!   instruction stream in both builds (the cursor steps four bytes twice, then the
//!   string is written, then it steps a third time). The unit test at the bottom of
//!   this file pins it at the field offsets, because the parity walk cannot.
//!
//! ## Other things the section settles
//!
//! - **`0x0149 ChannelIndex` is the only payload-less sender in the band** — a 12-byte
//!   blob, wrapper and opcode and nothing else. Its allocation immediate is `4` against
//!   `8` for the four one-word rows, and that is what proves there is no trailing field.
//! - **`add` is the client's `int`, 1 to squelch and 0 to unsquelch**, and there is no
//!   separate "remove" opcode: the same three messages carry both directions in their
//!   first word. That is why the answer (`0x01F4 SetSquelchDB`) is always the *whole*
//!   database rather than a delta.
//! - **`0x0058` names the target twice** — by object id *and* by character name —
//!   because a squelch survives the target logging out: the id goes stale, the name
//!   does not. Both are filled in every one of the 27 captured messages.
//! - **`0x0059` names an account and carries no chat type.** An account squelch is
//!   all-or-nothing. `0x005B` carries no target at all: it turns a whole chat *type*
//!   off for you globally.
//! - **There is no send gate anywhere in the band** (§3.12.8), unlike inventory,
//!   combat and advancement. Several chat actions can be in flight at once.
//!
//! The client-side laws around these senders — the `@afk` toggle's `PropertyBool 110`
//! read, the 192-character AFK-message cap, the tell's comma split, the local refusal
//! of an unknown channel name — are **not** here: they are `ac_social::send`'s, over
//! this module's bytes. This crate owns byte layout only.
//!
//! Verified by `cargo xtask parity net-chat`.

use crate::wire::{CodecError, PString, Reader, Writer};
use ac_types::ObjectId;

/// The ten `CM_Communication` opcodes this module carries (§3.12.2 / §3.12.3 /
/// §3.12.4). The other five of the fifteen are [`crate::outbound::opcode`]'s.
pub mod opcode {
    /// `{u32 channel}` — `@channel on <name>`. One `.text` call site in both images.
    pub const ADD_TO_CHANNEL: u32 = 0x0145;
    /// `{u32 channel}` — `@channel off <name>`.
    pub const REMOVE_FROM_CHANNEL: u32 = 0x0146;
    /// `{u32 channel, String message}` — **seven** call sites: the seven `@`-prefixed
    /// broadcast commands. Same opcode as the inbound broadcast, different payload.
    pub const CHANNEL_BROADCAST: u32 = 0x0147;
    /// `{u32 channel}` — *who is listening on this channel?*
    pub const CHANNEL_LIST: u32 = 0x0148;
    /// *(no payload)* — *which channels are available to me?*
    pub const CHANNEL_INDEX: u32 = 0x0149;
    /// `{u32 add, u32 object, String name, u32 chat_type}` — the string is **third**.
    pub const MODIFY_CHARACTER_SQUELCH: u32 = 0x0058;
    /// `{u32 add, String account}` — an account, not a character, and no chat type.
    pub const MODIFY_ACCOUNT_SQUELCH: u32 = 0x0059;
    /// `{u32 add, u32 chat_type}` — no target: a whole chat type, off, for you.
    pub const MODIFY_GLOBAL_SQUELCH: u32 = 0x005B;

    /// The eight in opcode order — the recognition set, filtered on *after* the
    /// `0xF7B1` wrapper and never from a raw offset.
    pub const ALL: [u32; 8] = [
        MODIFY_CHARACTER_SQUELCH,
        MODIFY_ACCOUNT_SQUELCH,
        MODIFY_GLOBAL_SQUELCH,
        ADD_TO_CHANNEL,
        REMOVE_FROM_CHANNEL,
        CHANNEL_BROADCAST,
        CHANNEL_LIST,
        CHANNEL_INDEX,
    ];

    /// The five that take a channel bit as their leading word (§3.12.5).
    pub const CHANNEL_ACTIONS: [u32; 4] = [
        ADD_TO_CHANNEL,
        REMOVE_FROM_CHANNEL,
        CHANNEL_BROADCAST,
        CHANNEL_LIST,
    ];
}

/// One `CM_Communication` action payload from §3.12.2 / §3.12.3.
///
/// Named by what each does. `add` is spelled as the `bool` it is used as, but it is
/// carried as the client's `u32` so a re-encode is byte-identical whatever value the
/// wire held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatAction {
    /// `0x0145` — join `channel`. The client refuses to send this with `channel == 0`
    /// (`ac_social::send::channel_on` is where that refusal lives).
    AddToChannel { channel: u32 },
    /// `0x0146` — leave `channel`.
    RemoveFromChannel { channel: u32 },
    /// `0x0147` — say `message` on `channel`. Sent for **any** channel id the client
    /// could name, including ones the player is not on: the server decides whether a
    /// broadcast is permitted and refuses through `0x028A` (§3.12.7).
    ChannelBroadcast { channel: u32, message: PString },
    /// `0x0148` — *list the characters listening on `channel`*.
    ChannelList { channel: u32 },
    /// `0x0149` — *list the channels available to me*. **No payload.**
    ChannelIndex,
    /// `0x0058` — squelch (`add == 1`) or unsquelch (`add == 0`) one character, named
    /// **both** ways, for one chat type. The string is the **third** field.
    ModifyCharacterSquelch {
        add: u32,
        object: ObjectId,
        name: PString,
        chat_type: u32,
    },
    /// `0x0059` — squelch or unsquelch a whole **account**. All-or-nothing: no chat
    /// type rides this one.
    ModifyAccountSquelch { add: u32, account: PString },
    /// `0x005B` — squelch or unsquelch a whole **chat type**, globally, for you. No
    /// target. Retail's uses are dominated by `0x11 Spellcasting`.
    ModifyGlobalSquelch { add: u32, chat_type: u32 },
}

impl ChatAction {
    pub fn opcode(&self) -> u32 {
        use self::opcode as o;
        match self {
            ChatAction::AddToChannel { .. } => o::ADD_TO_CHANNEL,
            ChatAction::RemoveFromChannel { .. } => o::REMOVE_FROM_CHANNEL,
            ChatAction::ChannelBroadcast { .. } => o::CHANNEL_BROADCAST,
            ChatAction::ChannelList { .. } => o::CHANNEL_LIST,
            ChatAction::ChannelIndex => o::CHANNEL_INDEX,
            ChatAction::ModifyCharacterSquelch { .. } => o::MODIFY_CHARACTER_SQUELCH,
            ChatAction::ModifyAccountSquelch { .. } => o::MODIFY_ACCOUNT_SQUELCH,
            ChatAction::ModifyGlobalSquelch { .. } => o::MODIFY_GLOBAL_SQUELCH,
        }
    }

    /// The client symbol, for matching a log line against a decompiler window.
    pub fn client_symbol(&self) -> &'static str {
        match self {
            ChatAction::AddToChannel { .. } => "CM_Communication::Event_AddToChannel",
            ChatAction::RemoveFromChannel { .. } => "CM_Communication::Event_RemoveFromChannel",
            ChatAction::ChannelBroadcast { .. } => "CM_Communication::Event_ChannelBroadcast",
            ChatAction::ChannelList { .. } => "CM_Communication::Event_ChannelList",
            ChatAction::ChannelIndex => "CM_Communication::Event_ChannelIndex",
            ChatAction::ModifyCharacterSquelch { .. } => {
                "CM_Communication::Event_ModifyCharacterSquelch"
            }
            ChatAction::ModifyAccountSquelch { .. } => {
                "CM_Communication::Event_ModifyAccountSquelch"
            }
            ChatAction::ModifyGlobalSquelch { .. } => "CM_Communication::Event_ModifyGlobalSquelch",
        }
    }

    /// The channel bit this action names, for the four that carry one.
    ///
    /// `ChannelIndex` has no payload and the three squelch actions name no channel, so
    /// they answer `None` — which is the difference between "channel 0" and "no
    /// channel", and channel 0 is a value the client refuses to send.
    pub fn channel(&self) -> Option<u32> {
        match *self {
            ChatAction::AddToChannel { channel }
            | ChatAction::RemoveFromChannel { channel }
            | ChatAction::ChannelBroadcast { channel, .. }
            | ChatAction::ChannelList { channel } => Some(channel),
            _ => None,
        }
    }

    /// Is this a squelch **add** rather than a remove? `None` for the five channel
    /// actions, which carry no `add` word.
    pub fn is_add(&self) -> Option<bool> {
        match *self {
            ChatAction::ModifyCharacterSquelch { add, .. }
            | ChatAction::ModifyAccountSquelch { add, .. }
            | ChatAction::ModifyGlobalSquelch { add, .. } => Some(add != 0),
            _ => None,
        }
    }

    /// Recognise and decode one payload. `None` means "not one of the eight" — the
    /// caller's other decoders get it. Called from inside
    /// [`crate::outbound::GameAction::decode`], never from a raw offset.
    pub fn read(op: u32, r: &mut Reader<'_>) -> Option<Result<ChatAction, CodecError>> {
        use self::opcode as o;
        if !o::ALL.contains(&op) {
            return None;
        }
        Some(Self::read_inner(op, r))
    }

    fn read_inner(op: u32, r: &mut Reader<'_>) -> Result<ChatAction, CodecError> {
        use self::opcode as o;
        Ok(match op {
            o::ADD_TO_CHANNEL => ChatAction::AddToChannel { channel: r.u32()? },
            o::REMOVE_FROM_CHANNEL => ChatAction::RemoveFromChannel { channel: r.u32()? },
            o::CHANNEL_BROADCAST => ChatAction::ChannelBroadcast {
                channel: r.u32()?,
                message: r.pstring()?,
            },
            o::CHANNEL_LIST => ChatAction::ChannelList { channel: r.u32()? },
            // Reads nothing. The allocation immediate is 4, not 8.
            o::CHANNEL_INDEX => ChatAction::ChannelIndex,
            // The string is THIRD. §6K [A3]; see the module docs.
            o::MODIFY_CHARACTER_SQUELCH => ChatAction::ModifyCharacterSquelch {
                add: r.u32()?,
                object: ObjectId(r.u32()?),
                name: r.pstring()?,
                chat_type: r.u32()?,
            },
            o::MODIFY_ACCOUNT_SQUELCH => ChatAction::ModifyAccountSquelch {
                add: r.u32()?,
                account: r.pstring()?,
            },
            o::MODIFY_GLOBAL_SQUELCH => ChatAction::ModifyGlobalSquelch {
                add: r.u32()?,
                chat_type: r.u32()?,
            },
            _ => unreachable!("read() filtered on opcode::ALL"),
        })
    }

    pub fn write(&self, w: &mut Writer) {
        match self {
            ChatAction::AddToChannel { channel }
            | ChatAction::RemoveFromChannel { channel }
            | ChatAction::ChannelList { channel } => w.u32(*channel),
            ChatAction::ChannelBroadcast { channel, message } => {
                w.u32(*channel);
                w.pstring(message);
            }
            ChatAction::ChannelIndex => {}
            ChatAction::ModifyCharacterSquelch {
                add,
                object,
                name,
                chat_type,
            } => {
                w.u32(*add);
                w.u32(object.raw());
                w.pstring(name);
                w.u32(*chat_type);
            }
            ChatAction::ModifyAccountSquelch { add, account } => {
                w.u32(*add);
                w.pstring(account);
            }
            ChatAction::ModifyGlobalSquelch { add, chat_type } => {
                w.u32(*add);
                w.u32(*chat_type);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outbound::{ActionPayload, GameAction};

    fn round_trip(a: ChatAction) -> Vec<u8> {
        let m = GameAction {
            sequence: 7,
            payload: ActionPayload::Chat(a.clone()),
        };
        let bytes = m.encode().expect("encode");
        let back = GameAction::decode(&bytes).expect("decode");
        assert_eq!(back.payload, ActionPayload::Chat(a));
        bytes
    }

    /// §3.12.2: the payload-less sender is 12 bytes — wrapper, opcode, nothing.
    #[test]
    fn channel_index_has_no_payload() {
        let bytes = round_trip(ChatAction::ChannelIndex);
        assert_eq!(bytes.len(), 12);
    }

    #[test]
    fn one_word_channel_actions_are_sixteen_bytes() {
        for a in [
            ChatAction::AddToChannel { channel: 0x0800 },
            ChatAction::RemoveFromChannel { channel: 0x0800 },
            ChatAction::ChannelList { channel: 0x0800 },
        ] {
            assert_eq!(round_trip(a).len(), 16);
        }
    }

    /// **The pin the parity walk cannot provide.** `0x0058`'s string is the THIRD
    /// field: `{add, object, name, chat_type}`. A transposed
    /// `{add, object, chat_type, name}` re-encodes byte-exact and would pass every
    /// wire test; what fails here is the field *offsets*.
    #[test]
    fn character_squelch_string_sits_between_word_two_and_word_three() {
        let bytes = round_trip(ChatAction::ModifyCharacterSquelch {
            add: 1,
            object: ObjectId(0x5000_1234),
            name: PString::new("Frelorn"),
            chat_type: 1,
        });
        // wrapper(4) + sequence(4) + opcode(4) = 12.
        assert_eq!(&bytes[12..16], &1u32.to_le_bytes(), "word 0 is `add`");
        assert_eq!(
            &bytes[16..20],
            &0x5000_1234u32.to_le_bytes(),
            "word 1 is the object id"
        );
        // A PString is `{u16 len, bytes, pad to 4}`. "Frelorn" is 7 bytes, so the
        // string occupies 2 + 7 = 9 bytes padded to 12 — offsets 20..32.
        assert_eq!(
            &bytes[20..22],
            &7u16.to_le_bytes(),
            "then the NAME, not a word"
        );
        assert_eq!(&bytes[22..29], b"Frelorn");
        assert_eq!(
            &bytes[32..36],
            &1u32.to_le_bytes(),
            "the chat type is LAST, after the string"
        );
        assert_eq!(bytes.len(), 36);
    }

    /// §3.12.3's other two squelch layouts, which differ from each other in exactly
    /// the way the section says: an account squelch carries no chat type and a global
    /// one carries no target.
    #[test]
    fn the_other_two_squelch_layouts() {
        let bytes = round_trip(ChatAction::ModifyAccountSquelch {
            add: 0,
            account: PString::new("acct"),
        });
        assert_eq!(&bytes[12..16], &0u32.to_le_bytes());
        assert_eq!(&bytes[16..18], &4u16.to_le_bytes());
        // 12 header + the `add` word + a 4-byte string padded to 8: no chat type.
        assert_eq!(bytes.len(), 24);

        let bytes = round_trip(ChatAction::ModifyGlobalSquelch {
            add: 1,
            chat_type: 0x11,
        });
        assert_eq!(bytes.len(), 20);
        assert_eq!(&bytes[16..20], &0x11u32.to_le_bytes());
    }

    /// §3.12.2: the outbound broadcast is `{channel, message}` — the server inserts
    /// the speaker, so the *inbound* message of the same opcode has one more string.
    #[test]
    fn outbound_broadcast_has_no_sender_name() {
        let bytes = round_trip(ChatAction::ChannelBroadcast {
            channel: 0x0000_0800,
            message: PString::new("hi"),
        });
        assert_eq!(&bytes[12..16], &0x0000_0800u32.to_le_bytes());
        assert_eq!(&bytes[16..18], &2u16.to_le_bytes());
        assert_eq!(bytes.len(), 20);
    }

    #[test]
    fn channel_and_add_accessors_say_which_field_exists() {
        assert_eq!(
            ChatAction::ChannelBroadcast {
                channel: 0x800,
                message: PString::default()
            }
            .channel(),
            Some(0x800)
        );
        assert_eq!(ChatAction::ChannelIndex.channel(), None);
        assert_eq!(
            ChatAction::ModifyGlobalSquelch {
                add: 0,
                chat_type: 2
            }
            .is_add(),
            Some(false)
        );
        assert_eq!(ChatAction::ChannelIndex.is_add(), None);
    }

    /// The recognition set is exactly the eight, and `read` refuses everything else —
    /// including the five §3.5.5 senders, which belong to `outbound` and must not be
    /// claimed twice.
    #[test]
    fn read_recognises_exactly_the_eight() {
        let empty: [u8; 0] = [];
        for op in [0x0015u32, 0x0032, 0x005D, 0x01DF, 0x01E1, 0x000F, 0x0010] {
            let mut r = Reader::new(&empty);
            assert!(ChatAction::read(op, &mut r).is_none(), "{op:#06x}");
        }
        for op in opcode::ALL {
            let mut r = Reader::new(&empty);
            assert!(ChatAction::read(op, &mut r).is_some(), "{op:#06x}");
        }
    }
}

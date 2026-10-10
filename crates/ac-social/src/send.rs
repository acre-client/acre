//! The fifteen `CM_Communication` senders, and the five local refusals around them —
//! `specs/net/messages-outbound.md` §3.12.
//!
//! [`ac_proto::chat`] and [`ac_proto::outbound`] own the *bytes*. What this module adds
//! is §3.12.4 and §3.12.7: the four-and-a-half rules that decide whether a message is
//! built at all, every one of them local and every one of them costing the server
//! nothing.
//!
//! 1. **An unknown channel name is refused locally.** `DoChannelOn` / `DoChannelOff`
//!    resolve the argument through `GetChannelID`; a zero result calls
//!    `HandleFailureEvent(1058)` and **returns without sending**. `0x0145` is never
//!    sent with `channel == 0`.
//! 2. **`@channel on` with no argument** prints *"Please specify the channel name."*
//!    and sends nothing.
//! 3. **An unrecognised `-<chat-type>` in `@squelch`** prints an error and sends
//!    nothing.
//! 4. **A redundant AFK toggle sends nothing.** Before sending, `DoAFK` reads
//!    **`PropertyBool 110`** off the player's own qualities — the *server-sent* AFK flag
//!    — and sends `0x000F 1` only if it is clear, `0x000F 0` only if it is set.
//! 5. **A `/tell` without a comma sends nothing.** `DoTell` splits at the **first**
//!    comma, name before and message after, both trimmed; a comma-less argument prints
//!    *"Use comma after the name for targeted chat."* and returns.
//!
//! And one normalisation, which is the difference between a parity client and one that
//! sends bytes retail never sent: **`@afk msg` trims, truncates to `0xC0` = 192
//! characters, and appends a newline if the text does not already contain one.**
//!
//! > **There is no send gate anywhere in this band** (§3.12.8) — no
//! > "awaiting-chat-answer" flag exists, several actions can be in flight at once, and
//! > chat interleaves freely with everything else on the shared sequence counter. This
//! > is unlike inventory (§3.8.10), combat (§3.9.7) and advancement (§3.11.7), and it is
//! > stated here because *not* building a gate is a decision, not an omission.
//!
//! Every builder returns an [`ActionPayload`]. Issuing the sequence number is the
//! session layer's job (§3.2's one process-global counter, shared across all action
//! types), so nothing here builds a whole [`ac_proto::outbound::GameAction`].

use ac_proto::chat::ChatAction;
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;
use ac_types::ObjectId;

use crate::vocab::{channel_id, chat_type_from_name};

/// Why a chat command produced no message. Each variant is one of §3.12.7's refusals,
/// carrying the sentence the retail client prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// `GetChannelID` returned 0. The client calls `HandleFailureEvent(1058)`.
    UnknownChannel,
    /// `@channel on` with no argument.
    NoChannelName,
    /// An unrecognised `-<chat-type>` in a `@squelch` argument.
    UnknownChatType,
    /// `/tell` with no comma in its argument.
    TellNeedsAComma,
    /// The AFK flag already has the value being asked for.
    AfkAlreadyInThatState,
}

impl Refused {
    /// What the retail client prints. `UnknownChannel` renders through
    /// `HandleFailureEvent(1058)` and its wording lives in the DAT string table
    /// (`M12`), so it is the one that answers `None` rather than a guessed sentence.
    pub fn message(self) -> Option<&'static str> {
        match self {
            Refused::UnknownChannel => None,
            Refused::NoChannelName => Some("Please specify the channel name."),
            Refused::UnknownChatType => Some("Unrecognized chat type."),
            Refused::TellNeedsAComma => Some("Use comma after the name for targeted chat."),
            Refused::AfkAlreadyInThatState => None,
        }
    }
}

/// `@afk msg`'s cap: **192 characters**, from `DoAFK`'s single `CMP EAX,0xC0`.
pub const AFK_MESSAGE_MAX: usize = 0xC0;

/// `PropertyBool 110` — the **server-sent** AFK flag `DoAFK` reads back before
/// deciding whether to send anything. Named here because the whole point of §3.12.4 is
/// that the client does not keep its own copy.
pub const AFK_PROPERTY_BOOL: u32 = 110;

// --- the five local-speech senders (§3.5.5) ------------------------------------------

/// `0x0015 Talk` — say something out loud.
pub fn talk(text: &str) -> ActionPayload {
    ActionPayload::Talk {
        text: PString::new(text),
    }
}

/// `0x01DF Emote`.
pub fn emote(text: &str) -> ActionPayload {
    ActionPayload::Emote {
        text: PString::new(text),
    }
}

/// `0x01E1 SoulEmote`.
pub fn soul_emote(text: &str) -> ActionPayload {
    ActionPayload::SoulEmote {
        text: PString::new(text),
    }
}

/// `0x0032 TalkDirect` — a tell **by object id**, which is what `/reply` uses (the
/// symmetric `GetLastTellerName` path).
pub fn tell_by_id(target: ObjectId, message: &str) -> ActionPayload {
    ActionPayload::TalkDirect {
        message: PString::new(message),
        target,
    }
}

/// `0x005D TalkDirectByName` — a tell **by name**, which is what `/tell` and `/retell`
/// use. The message string comes **first** on the wire.
pub fn tell_by_name(target: &str, message: &str) -> ActionPayload {
    ActionPayload::TalkDirectByName {
        message: PString::new(message),
        target: PString::new(target),
    }
}

/// `/tell <name>, <message>` — the whole command, comma rule included.
///
/// Splits at the **first** comma and trims both halves. A comma-less argument is
/// [`Refused::TellNeedsAComma`] and **sends nothing**. On success the accepted name is
/// the caller's to record (`SetLastTelleeName`, which `/retell` re-uses) — see
/// [`crate::chat::ChatModel`], which does the recording.
///
/// `DoTell` prints **nothing** locally on success: the *"You tell X, …"* line comes
/// back from the server as a `0xF7E0` at chat type 4 (`messages-inbound.md` §3.13.3).
pub fn do_tell(argument: &str) -> Result<(String, ActionPayload), Refused> {
    let (name, message) = argument.split_once(',').ok_or(Refused::TellNeedsAComma)?;
    let name = name.trim().to_string();
    let message = message.trim();
    let payload = tell_by_name(&name, message);
    Ok((name, payload))
}

// --- AFK (§3.12.4) --------------------------------------------------------------------

/// `@afk` / `@afk on` / `@afk off` — **the client will not send a redundant mode
/// change.**
///
/// `currently_afk` is `PropertyBool 110` off the player's own qualities, which is where
/// `DoAFK` reads it: the server's flag, not a local one. Asking for the state you are
/// already in sends nothing at all.
pub fn set_afk_mode(want_afk: bool, currently_afk: bool) -> Result<ActionPayload, Refused> {
    if want_afk == currently_afk {
        return Err(Refused::AfkAlreadyInThatState);
    }
    Ok(ActionPayload::SetAfkMode {
        afk: u32::from(want_afk),
    })
}

/// `@afk msg <text>` — **the only way to reach `0x0010`**, and the client normalises
/// the text before sending it.
///
/// Trim leading and trailing spaces, truncate to [`AFK_MESSAGE_MAX`] characters, and
/// append a newline **if the text does not already contain one**. A parity client that
/// sends an un-truncated or newline-free AFK message is sending bytes retail never sent.
///
/// The truncation is by **character**, which is what the client's `0xC0` compare counts;
/// on Windows-ANSI text that is also the byte count, and the newline is appended after
/// the cut, so a truncated message still ends in one.
pub fn set_afk_message(text: &str) -> ActionPayload {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(AFK_MESSAGE_MAX).collect();
    if !out.contains('\n') {
        out.push('\n');
    }
    ActionPayload::SetAfkMessage {
        text: PString::new(&out),
    }
}

// --- the channel actions (§3.12.2 / §3.12.7) -----------------------------------------

/// `@channel on <name>` — resolve the alias, refuse locally if it does not resolve.
pub fn channel_on(name: &str) -> Result<ActionPayload, Refused> {
    let channel = resolve(name)?;
    Ok(ActionPayload::Chat(ChatAction::AddToChannel { channel }))
}

/// `@channel off <name>`, with the same refusal.
pub fn channel_off(name: &str) -> Result<ActionPayload, Refused> {
    let channel = resolve(name)?;
    Ok(ActionPayload::Chat(ChatAction::RemoveFromChannel {
        channel,
    }))
}

/// `@<channel> <message>` — the seven broadcast commands, all one opcode.
///
/// **Nothing else is gated**: a broadcast is sent for any channel id the client could
/// name, including ones the player is not on. The server decides whether it is
/// permitted and refuses through `0x028A`.
pub fn broadcast(name: &str, message: &str) -> Result<ActionPayload, Refused> {
    let channel = resolve(name)?;
    Ok(ActionPayload::Chat(ChatAction::ChannelBroadcast {
        channel,
        message: PString::new(message),
    }))
}

/// The same, for a caller that already holds a channel **bit** (the fellowship and
/// allegiance panels do). Still refuses zero, which is the one value `DoChannelOn`'s
/// check exists to stop.
pub fn broadcast_on_bit(channel: u32, message: &str) -> Result<ActionPayload, Refused> {
    if channel == 0 {
        return Err(Refused::UnknownChannel);
    }
    Ok(ActionPayload::Chat(ChatAction::ChannelBroadcast {
        channel,
        message: PString::new(message),
    }))
}

/// `0x0148` — **who is listening** on this channel? (Not "which channels exist".)
pub fn channel_list(name: &str) -> Result<ActionPayload, Refused> {
    let channel = resolve(name)?;
    Ok(ActionPayload::Chat(ChatAction::ChannelList { channel }))
}

/// `0x0149` — **which channels exist** for me? Takes nothing and is the only
/// payload-less sender in the band.
pub fn channel_index() -> ActionPayload {
    ActionPayload::Chat(ChatAction::ChannelIndex)
}

fn resolve(name: &str) -> Result<u32, Refused> {
    if name.trim().is_empty() {
        return Err(Refused::NoChannelName);
    }
    match channel_id(name.trim()) {
        0 => Err(Refused::UnknownChannel),
        c => Ok(c),
    }
}

// --- the squelch actions (§3.12.3) ---------------------------------------------------

/// `0x0058` — squelch or unsquelch one character for one chat type.
///
/// The target is named **twice**, by object id *and* by character name, and the server
/// needs both: a squelch survives the target logging out, so the id goes stale and the
/// name does not.
pub fn modify_character_squelch(
    add: bool,
    object: ObjectId,
    name: &str,
    chat_type: u32,
) -> ActionPayload {
    ActionPayload::Chat(ChatAction::ModifyCharacterSquelch {
        add: u32::from(add),
        object,
        name: PString::new(name),
        chat_type,
    })
}

/// `0x0059` — squelch or unsquelch a whole **account**. All-or-nothing: no chat type.
pub fn modify_account_squelch(add: bool, account: &str) -> ActionPayload {
    ActionPayload::Chat(ChatAction::ModifyAccountSquelch {
        add: u32::from(add),
        account: PString::new(account),
    })
}

/// `0x005B` — squelch or unsquelch a whole **chat type**, globally, for you.
pub fn modify_global_squelch(add: bool, chat_type: u32) -> ActionPayload {
    ActionPayload::Chat(ChatAction::ModifyGlobalSquelch {
        add: u32::from(add),
        chat_type,
    })
}

/// `ProcessSquelchArgs`' `-<chat-type-name>` argument. An unrecognised name **prints an
/// error and sends nothing**, which is why this is fallible rather than defaulting.
///
/// The wildcard `1 All` is a legal argument here — "squelch this player entirely" — even
/// though `IsLegalChannel` refuses it, because §3.12.6 handles it separately. Both of the
/// corpus's `0x0058` chat types are it.
pub fn squelch_chat_type(argument: &str) -> Result<u32, Refused> {
    chat_type_from_name(argument.trim_start_matches('-')).ok_or(Refused::UnknownChatType)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.12.7's first refusal, as the gate it is: `0x0145` is never built with
    /// `channel == 0`.
    #[test]
    fn an_unknown_channel_is_refused_before_anything_is_built() {
        assert_eq!(channel_on("nonsense"), Err(Refused::UnknownChannel));
        assert_eq!(channel_on(""), Err(Refused::NoChannelName));
        assert_eq!(channel_on("   "), Err(Refused::NoChannelName));
        assert_eq!(broadcast("general", "hi"), Err(Refused::UnknownChannel));
        assert_eq!(broadcast_on_bit(0, "hi"), Err(Refused::UnknownChannel));
        assert_eq!(
            channel_on("f"),
            Ok(ActionPayload::Chat(ChatAction::AddToChannel {
                channel: 0x0000_0800
            }))
        );
    }

    /// §3.12.2's footgun, pinned: the two list senders are not what their names suggest,
    /// and only one of them takes an argument.
    #[test]
    fn list_asks_who_and_index_asks_which() {
        assert_eq!(
            channel_list("f"),
            Ok(ActionPayload::Chat(ChatAction::ChannelList {
                channel: 0x0000_0800
            }))
        );
        assert_eq!(
            channel_index(),
            ActionPayload::Chat(ChatAction::ChannelIndex)
        );
    }

    /// §3.12.7's fifth refusal and its split rule: **first** comma, both halves trimmed.
    #[test]
    fn the_tell_splits_at_the_first_comma_and_trims() {
        assert_eq!(do_tell("no comma here"), Err(Refused::TellNeedsAComma));
        let (name, payload) = do_tell("  Frelorn , hello, friend  ").expect("split");
        assert_eq!(name, "Frelorn");
        assert_eq!(
            payload,
            ActionPayload::TalkDirectByName {
                message: PString::new("hello, friend"),
                target: PString::new("Frelorn"),
            },
            "the message keeps its own commas"
        );
    }

    /// §3.12.4's redundancy rule: the flag the client reads is the **server's**.
    #[test]
    fn a_redundant_afk_toggle_sends_nothing() {
        assert_eq!(
            set_afk_mode(true, false),
            Ok(ActionPayload::SetAfkMode { afk: 1 })
        );
        assert_eq!(
            set_afk_mode(false, true),
            Ok(ActionPayload::SetAfkMode { afk: 0 })
        );
        assert_eq!(
            set_afk_mode(true, true),
            Err(Refused::AfkAlreadyInThatState)
        );
        assert_eq!(
            set_afk_mode(false, false),
            Err(Refused::AfkAlreadyInThatState)
        );
        assert_eq!(AFK_PROPERTY_BOOL, 110);
    }

    /// §3.12.4's normalisation. All three parts, including the one that is easy to skip:
    /// a message that already contains a newline does **not** get a second one.
    #[test]
    fn the_afk_message_is_trimmed_truncated_and_newline_terminated() {
        let ActionPayload::SetAfkMessage { text } = set_afk_message("  back soon  ") else {
            panic!("wrong variant")
        };
        assert_eq!(text.text(), "back soon\n");

        let ActionPayload::SetAfkMessage { text } = set_afk_message("a\nb") else {
            panic!("wrong variant")
        };
        assert_eq!(text.text(), "a\nb", "already has one");

        let long = "x".repeat(300);
        let ActionPayload::SetAfkMessage { text } = set_afk_message(&long) else {
            panic!("wrong variant")
        };
        let s = text.text();
        assert_eq!(s.len(), AFK_MESSAGE_MAX + 1, "192 chars plus the newline");
        assert!(s.ends_with('\n'));
    }

    /// §3.12.3: `add` is one word carrying both directions — there is no remove opcode.
    #[test]
    fn one_word_carries_both_squelch_directions() {
        let on = modify_global_squelch(true, 0x11);
        let off = modify_global_squelch(false, 0x11);
        assert_ne!(on, off);
        let ActionPayload::Chat(a) = &on else {
            panic!()
        };
        assert_eq!(a.is_add(), Some(true));
        let ActionPayload::Chat(a) = &off else {
            panic!()
        };
        assert_eq!(a.is_add(), Some(false));
    }

    /// §3.12.3's `-<chat-type>` argument, and the wildcard that `IsLegalChannel`
    /// refuses but `@squelch` accepts.
    #[test]
    fn the_squelch_chat_type_argument_is_the_name_table() {
        assert_eq!(squelch_chat_type("-tell"), Ok(0x03));
        assert_eq!(squelch_chat_type("Spellcasting"), Ok(0x11));
        assert_eq!(
            squelch_chat_type("-all"),
            Ok(0x01),
            "the wildcard is legal here"
        );
        assert_eq!(squelch_chat_type("-salvaging"), Ok(0x19), "not in the enum");
        assert_eq!(squelch_chat_type("-nope"), Err(Refused::UnknownChatType));
    }

    #[test]
    fn a_character_squelch_names_the_target_twice() {
        let p = modify_character_squelch(true, ObjectId(0x5000_0002), "Pest", 1);
        let ActionPayload::Chat(ChatAction::ModifyCharacterSquelch {
            add,
            object,
            name,
            chat_type,
        }) = p
        else {
            panic!("wrong variant")
        };
        assert_eq!(add, 1);
        assert_eq!(object, ObjectId(0x5000_0002));
        assert_eq!(name.text(), "Pest");
        assert_eq!(chat_type, 1);
    }
}

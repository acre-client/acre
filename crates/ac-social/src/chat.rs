//! The chat model — routing what arrives, rendering it, and answering a tell.
//!
//! `specs/net/messages-inbound.md` §3.13 says what each of the fifteen dispatchers
//! carries; [`ac_proto::chatevents`] turns that into bytes. What is left, and what this
//! module is, is **what the client does with a line once it has one** — `ui/chat.md`
//! §3's inbound path, per message, in execution order:
//!
//! - run it past [`crate::squelch::CanHear`] / `IsSquelched` where §3 says so (§3.11);
//! - render it — the exact text and chat type each handler hands
//!   `ClientSystem::AddTextToScroll` (§3.1), the [`Scroll`] on every [`ChatLine`];
//! - keep the names the tell / reply commands need (the last teller, the last monarch
//!   and patron speakers), and
//! - **answer a tell**: receive `0x02BD`, compose a reply, send it back on `0x005D`.
//!
//! The funnel itself (censor, timestamp, log file, the fan-out to windows) is the
//! client's `AddTextToScroll` (`acre::chatscroll`); this crate stops at the text
//! and the type, which is where every handler in §3 stops.
//!
//! ## The routing facts worth stating out loud
//!
//! 1. **`0x01E2 HearSoulEmote` is not a separate render path.** Its handler drops the
//!    message outright when `sender_id` is the local player, and otherwise prefixes the
//!    speaker's name with the literal `"^"` and calls the `HearEmote` handler (§3.4).
//! 2. **An empty `sender_name` on `0x0147` is your own echo** — *"You say to your
//!    <channel>, …"* rather than *"<name> says to your <channel>, …"* (§3.6).
//! 3. **Your own outgoing tell does not come back as `0x02BD`.** It comes back as
//!    `0xF7E0 TextboxString` at chat type **`4 Speech_Direct_Send`** (§3.13.3).
//! 4. **`0x0147`'s channel may be one the client cannot name**, in which case retail
//!    prints the literal `<unknown>` in the channel's place (§3.13.4).
//! 5. **The tell (§3.5) has no squelch step** — §3.11 names ranged speech, `TextboxString`
//!    and the broadcasts as `IsSquelched`'s callers and `HearSpeech` / the emotes as
//!    `CanHear`'s; `HearDirectSpeech` calls neither.
//!
//! ## What this model deliberately does not hold
//!
//! No squelch list of its own (the server owns it — [`crate::squelch`] holds the
//! server's copy and nothing else), no AFK flag (that is `PropertyBool 110` on the
//! player's own qualities, read through the object store), and no channel membership:
//! the client is never told which channels it is on. Each of those would be a second
//! source of truth, and each would drift the first time the server disagreed.

use ac_proto::chatevents::{ChatEvent, ChatRoomTracker, SquelchDb, SquelchInfo};
use ac_proto::magicevents::MagicEvent;
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;

use crate::send;
use crate::squelch::{Audible, CanHear, Hearing};
use crate::vocab::{channel_name, UNKNOWN_CHANNEL};

/// Where a rendered line belongs. The destination is a function of the *message* and
/// its `chat_type`, not of the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// Ambient speech heard nearby — `0x02BB`, and `0x02BC` with its range.
    Local { chat_type: u32 },
    /// `0x01E0` / `0x01E2`. A soul emote arrives here too, with `soul` set.
    Emote { soul: bool },
    /// A tell **to you** (`0x02BD`), or one you told yourself.
    Tell,
    /// A tell **from you**, echoed back by the server as `0xF7E0` at chat type 4.
    OwnTell,
    /// An AC1 channel broadcast (`0x0147`). `echo` is the empty-sender-name case.
    Channel { channel: u32, echo: bool },
    /// A modal notice (`0x0004`) — a dialog, never the log (§3.10).
    PopUp,
    /// Any other `0xF7E0` line — the general chat scroll, routed by its chat type — and
    /// a `0x02EB TransientString` at `0x1A`.
    Scroll { chat_type: u32 },
    /// `HandleFailureEvent`'s one literal for a `0x028A` / `0x028B` code (§3.8).
    Failure { code: u32 },
    /// One of the two list answers, which print a sentence above their entries.
    List(ListKind),
    /// A Turbine-chat room line (`0xF7DE` EVENT 1/1, §3.9) — the room id as it arrived.
    TurbineRoom { room: u32 },
}

/// Which list answer arrived. The two are the **same wire shape** and differ only in
/// the sentence above them, so keeping them apart is the whole job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// `0x0148` — *"The following characters are currently listening on the channel:"*
    ListeningCharacters,
    /// `0x0149` — *"The following channels are available to you:"*
    AvailableChannels,
}

impl ListKind {
    /// The sentence the client prints above the entries. Both indent each entry by
    /// three spaces and append a newline.
    pub fn heading(self) -> &'static str {
        match self {
            ListKind::ListeningCharacters => {
                "The following characters are currently listening on the channel:"
            }
            ListKind::AvailableChannels => "The following channels are available to you:",
        }
    }
    /// The indent each entry gets.
    pub const INDENT: &'static str = "   ";
}

/// What a renderer hands `ClientSystem::AddTextToScroll(text, type, popup, window)`
/// (§3.1): the text **as the handler built it** — the sentence, the `<Tell:IIDString:…>`
/// tag where §3 puts one, the handler's own trailing `\n` where it appends one — and
/// the chat type it renders at. `window` is 0 for every server message (= "by the
/// windows' filters", §3) and the source window id for a command's own reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scroll {
    pub text: String,
    pub chat_type: u32,
    pub window: u32,
}

impl Scroll {
    pub(crate) fn server(text: String, chat_type: u32) -> Scroll {
        Scroll {
            text,
            chat_type,
            window: 0,
        }
    }
}

/// One line the client would render, after routing and filtering.
///
/// `PartialEq` and no `Eq`: `range` is `0x02BC`'s `f32`, carried verbatim.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatLine {
    pub to: Destination,
    /// The speaker's name **as it arrived** — the `^` / `&` decorations live inside it
    /// on the wire (§3.13.2) and are kept here; [`Scroll::text`] carries the name the
    /// renderer shows, after §3.2 step 4 strips them.
    pub speaker: PString,
    pub speaker_id: u32,
    pub text: PString,
    /// `0x02BC`'s audible range, the one field only that message carries.
    pub range: Option<f32>,
    /// The entries of a list answer.
    pub entries: Vec<PString>,
    /// The text and type the handler hands the funnel. `None` only for a line that
    /// never reaches the log: `0x0004 PopUpString` is a dialog (§3.10).
    pub scroll: Option<Scroll>,
    /// The case's further `AddTextToScroll` calls, in order, after [`ChatLine::scroll`] —
    /// `HandleFailureEvent`'s `0x53B` prints three lines (§3.8.1, item FE4).
    pub also: Vec<Scroll>,
}

impl ChatLine {
    /// A client-side line with no message behind it (the Turbine RESPONSE's failure
    /// print, §3.9): routed as a plain scroll line at its own type.
    pub fn from_scroll(scroll: Scroll) -> ChatLine {
        let mut l = ChatLine::new(Destination::Scroll {
            chat_type: scroll.chat_type,
        });
        l.text = PString::new(&scroll.text);
        l.scroll = Some(scroll);
        l
    }

    fn new(to: Destination) -> ChatLine {
        ChatLine {
            to,
            speaker: PString::default(),
            speaker_id: 0,
            text: PString::default(),
            range: None,
            entries: Vec::new(),
            scroll: None,
            also: Vec::new(),
        }
    }
    fn scrolled(mut self, text: String, chat_type: u32) -> Received {
        self.scroll = Some(Scroll::server(text, chat_type));
        Received::Line(Box::new(self))
    }
}

/// What `receive` did with a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Received {
    /// Render this.
    Line(Box<ChatLine>),
    /// The squelch database was installed. Nothing renders.
    SquelchInstalled,
    /// The Turbine room ids arrived. Nothing renders.
    RoomsUpdated(ChatRoomTracker),
    /// Filtered out: `CanHear` said no, a soul emote named the local player, …
    Dropped(DropReason),
    /// Handled, and retail prints nothing: `HandleFailureEvent`'s silent exit for a code
    /// its table does not match, and `0x4B8`–`0x4BA`, which only notify (§3.8.1 / §3.8.2 —
    /// `0x028A 0x51D` at every login). Not a drop: retail logs nothing either.
    Silent { code: u32 },
}

/// Why nothing rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    /// The `SquelchDb` matched.
    Squelched,
    /// Beyond `GetRadarRadius()` — or, for `0x02BC`, beyond the message's own range.
    OutOfRange,
    /// `0x01E2` whose `sender_id` is the local player — the handler's own first branch.
    OwnSoulEmote,
    /// §3.2 / §3.3 / §3.5 step 1: no player yet, or a speaker id of 0.
    NoSpeaker,
    /// A Turbine line whose text carries `<tell:` — `IsMessageSafe` (§3.9 step 1).
    Unsafe,
    /// A Turbine room id matching no tracker field — `m_doDisplayText = 0` (§3.9 step 3).
    UnknownRoom,
}

/// `0x0C Emote` — the chat type the emote handler passes to `CanHear`, and renders at.
pub const EMOTE_CHAT_TYPE: u32 = 0x0C;
/// `4 Speech_Direct_Send` — the chat type on which your **own** tell comes back.
pub const SPEECH_DIRECT_SEND: u32 = 0x04;
/// `0x1A` — the client's error channel (§4): bright red, no timestamp, never logged,
/// and hidden by every seed filter. `TransientString` and every plain
/// `HandleFailureEvent` literal render at it.
pub const ERROR_CHAT_TYPE: u32 = 0x1A;

/// `messages-inbound.md` §3.8.6: the seven `0x00A0 ServerSaveFailed` reasons the
/// case body never hands to `HandleFailureEvent` — `0x1E`, `0x2B`, `0x3EF`, `0x43E`,
/// `0x46A`, `0x4CE`, `0x4CF`.
pub const SAVE_FAILED_SUPPRESSED: [u32; 7] = [0x1E, 0x2B, 0x3EF, 0x43E, 0x46A, 0x4CE, 0x4CF];

/// §3.2 step 5's player-id band: an id inside it gets the clickable
/// `<Tell:IIDString:id:name>` tag, any other (an NPC) the bare name.
pub const PLAYER_ID_MIN: u32 = 0x5000_0001;
pub const PLAYER_ID_MAX: u32 = 0x6FFF_FFFF;

pub fn is_player_id(id: u32) -> bool {
    (PLAYER_ID_MIN..=PLAYER_ID_MAX).contains(&id)
}

/// The log widget's clickable-tag markup (§4): the name once inside the tag and once
/// as the visible text.
pub fn tell_tag(id: u32, name: &str) -> String {
    format!("<Tell:IIDString:{id}:{name}>{name}<\\Tell>")
}

/// What §3.2.1 reads off the LOCAL player's `PlayerDesc` — the hearer, never the
/// speaker — plus the line's `Random::RollDice(1, 10)`, rolled by the caller before it
/// routes a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Listener {
    /// `CPlayerSystem::IsOlthoi()`: `PropertyInt 0xBC` (HeritageGroup) is 12 or 13.
    pub olthoi: bool,
    /// `PropertyBool 0x81` (129) present and true: the translation is off for
    /// everything this character hears.
    pub translation_off: bool,
    /// `RollDice(1, 10)` for this line, `1..=10`.
    pub roll: u32,
}

/// `GetRandomHumanText` (§3.2.1): a human speaker heard by an Olthoi, by roll 1–10.
pub const HUMAN_TEXT: [&str; 10] = [
    "cowers in fear.",
    "calls out for help and prepares to fight you.",
    "seems startled to see Olthoi.",
    "cries out to warn others that Olthoi are present.",
    "surveys the area with weapons at the ready.",
    "regards you warily.",
    "lets out a battle cry as a challenge.",
    "goes into a defensive posture at the sight of you.",
    "seems to be looking for an escape route.",
    "gestures a challenge to you.",
];

/// `GetRandomOlthoiText` (§3.2.1): an Olthoi speaker heard by a human, by roll 1–10.
pub const OLTHOI_TEXT: [&str; 10] = [
    "glares menacingly.",
    "clicks its pincers together in anticipation of destruction.",
    "screeches in a horrible fashion.",
    "lets out a maddening series of clicks and hisses.",
    "surveys the area as acid drips from its mandibles.",
    "hisses some kind of threat.",
    "calls out searching for other Olthoi.",
    "cries out to indicate to its kin that prey is near.",
    "casts about looking for victims.",
    "prepares to hunt enemies of the queen.",
];

/// §3.2.1 items 2–3: `translate := (speakerIsOlthoi ≠ listenerIsOlthoi) ∧ ¬'^'`,
/// `gibberish := translate ∧ ¬(0x81 present ∧ true)`; when it holds, the whole line is
/// replaced by one sentence of the SPEAKER's species' list at the listener's roll.
/// `None` = the words stand.
pub fn gibberish(dec: Decoration, listener: Listener) -> Option<&'static str> {
    let translate = dec.olthoi != listener.olthoi && !dec.no_translation;
    if !translate || listener.translation_off {
        return None;
    }
    let list = if dec.olthoi {
        &OLTHOI_TEXT
    } else {
        &HUMAN_TEXT
    };
    list.get(listener.roll.clamp(1, 10) as usize - 1).copied()
}

/// A speaker's name for a sentence: the tag for a player id, the bare name for an
/// NPC (§3.2 step 5, §3.3, §3.5 step 3).
fn speaker_text(id: u32, name: &str) -> String {
    if is_player_id(id) {
        tell_tag(id, name)
    } else {
        name.to_string()
    }
}

/// §3.2 step 4's name decorations, as the wire carries them **inside the name**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Decoration {
    /// A `^` was in the name: the line is *no translation*.
    pub no_translation: bool,
    /// Failing that, an `&` was: the speaker is *Olthoi*.
    pub olthoi: bool,
}

/// Strip §3.2 step 4's decorations: a `^` anywhere in the name is stripped and marks
/// the line *no translation*; failing that an `&` is stripped and marks the speaker
/// *Olthoi*. What the step does next with them is [`gibberish`] (§3.2.1).
pub fn decorate(name: &str) -> (String, Decoration) {
    if name.contains('^') {
        return (
            name.replace('^', ""),
            Decoration {
                no_translation: true,
                olthoi: false,
            },
        );
    }
    if name.contains('&') {
        return (
            name.replace('&', ""),
            Decoration {
                no_translation: false,
                olthoi: true,
            },
        );
    }
    (name.to_string(), Decoration::default())
}

/// `HandleFailureEvent(code, string)` — `ui/chat.md` §3.8.1's CLOSED table (A·R245, item FE4),
/// generated row for row from the spec's own table: every matched code's lines (a case may
/// print several — `0x53B` — or, for `0x4BF` / `0x4C0`, test the string's length) at the type
/// it pushes, `0x1A` (red), `0` (green) or `7` (light blue); `<S>` is the message's string
/// (every `%s` takes it; `0x04F` / `0x4F4` keep retail's `$s` typo). `0x4B8`–`0x4BA` print
/// NOTHING (they only notify the abuse-report UI), and so does every code the table does not
/// match — retail's shared exit prints and logs nothing (§3.8.1; `0x51D` at every login,
/// §3.8.2). A literal's trailing `\n` is its own (§3.1 step 2 trims it).
// The arms are the spec table's rows verbatim (one row, one arm, its codes as listed).
#[allow(clippy::manual_range_patterns)]
pub fn failure_text(code: u32, string: &str) -> Vec<(String, u32)> {
    const ERR: u32 = ERROR_CHAT_TYPE;
    const MAGIC: u32 = 7;
    let lit = |s: &str, t: u32| (s.to_string(), t);
    let sub = |s: &str, t: u32| (s.replace("<S>", string), t);
    match code {
        0x017 | 0x3F1 => vec![lit("You failed to go to non-combat mode.", ERR)],
        0x01D => vec![lit("You're too busy!", ERR)],
        0x01E | 0x4CE => vec![sub("<S> is too busy to accept gifts right now.\n", 0)],
        0x020 => vec![lit("You must control both objects!", ERR)],
        0x023 | 0x037 | 0x038 | 0x039 => vec![lit("Unable to move to object!", ERR)],
        0x024 => vec![lit("You can't jump while in the air", ERR)],
        0x026 => vec![lit("That is not a valid command.", ERR)],
        0x028 => vec![lit("The item is under someone else's control!", ERR)],
        0x029 => vec![lit("You cannot pick that up!", ERR)],
        0x02A => vec![lit("You are too encumbered to carry that!", ERR)],
        0x02B => vec![sub("<S> cannot carry anymore.\n", 0)],
        0x036 => vec![lit("Action cancelled!", ERR)],
        0x03A => vec![lit("You can't do that... you're dead!", ERR)],
        0x03D => vec![lit("You charged too far!", ERR)],
        0x03E => vec![lit("You are too tired to do that!", ERR)],
        0x048 => vec![lit("You can't jump from this position", ERR)],
        0x049 => vec![lit("You're too loaded down to jump", ERR)],
        0x04A => vec![lit("Ack! You killed yourself!\n", 0)],
        0x04D => vec![lit("Invalid PK status!", ERR)],
        0x04E => vec![sub("You fail to affect <S> because you cannot affect anyone!\n", MAGIC)],
        0x04F => vec![sub("You fail to affect <S> because $s cannot be harmed!\n", MAGIC)],
        0x050 => vec![sub("You fail to affect <S> because beneficial spells do not affect <S>!\n", MAGIC)],
        0x051 => vec![sub("You fail to affect <S> because you are not a player killer!\n", MAGIC)],
        0x052 => vec![sub("You fail to affect <S> because <S> is not a player killer!\n", MAGIC)],
        0x053 => vec![sub("You fail to affect <S> because you are not the same sort of player killer as <S>!\n", MAGIC)],
        0x054 => vec![sub("You fail to affect <S> because you are acting across a house boundary!\n", MAGIC)],
        0x3EE => vec![lit("The container is closed!", ERR)],
        0x3EF => vec![sub("<S> is not accepting gifts right now.\n", 0)],
        0x3F7 => vec![lit("You are too fatigued to attack!", ERR)],
        0x3F8 => vec![lit("You are out of ammunition!", ERR)],
        0x3F9 => vec![lit("Your missile attack misfired!", ERR)],
        0x3FA => vec![lit("You've attempted an impossible spell path!", ERR)],
        0x3FE => vec![lit("You don't know that spell!", ERR)],
        0x3FF => vec![lit("Incorrect target type", ERR)],
        0x400 => vec![lit("You don't have all the components for this spell.", ERR)],
        0x401 => vec![lit("You don't have enough Mana to cast this spell.", ERR)],
        0x402 => vec![lit("Your spell fizzled.\n", MAGIC)],
        0x403 => vec![lit("Your spell's target is missing!", ERR)],
        0x404 => vec![lit("Your projectile spell mislaunched!", ERR)],
        0x407 => vec![lit("Your spell cannot be cast outside", ERR)],
        0x408 => vec![lit("Your spell cannot be cast inside", ERR)],
        0x40A => vec![lit("You are unprepared to cast a spell", ERR)],
        0x40B => vec![lit("You've already sworn your Allegiance", ERR)],
        0x40C => vec![lit("You don't have enough experience available to swear Allegiance", ERR)],
        0x413 => vec![sub("<S> is already one of your followers", ERR)],
        0x414 => vec![lit("You are not in an allegiance!", ERR)],
        0x416 => vec![sub("<S> cannot have any more Vassals", ERR)],
        0x41D => vec![lit("You must be the leader of a Fellowship", ERR)],
        0x41E => vec![lit("Your Fellowship is full", ERR)],
        0x41F => vec![lit("That Fellowship name is not permitted", ERR)],
        0x422 => vec![lit("That channel doesn't exist.", ERR)],
        0x423 => vec![lit("You can't use that channel.", ERR)],
        0x424 => vec![lit("You're already on that channel.", ERR)],
        0x425 => vec![lit("You're not currently on that channel.", ERR)],
        0x427 => vec![lit("You cannot merge different stacks!", ERR)],
        0x428 => vec![lit("You cannot merge enchanted items!", ERR)],
        0x429 => vec![lit("You must control at least one stack!", ERR)],
        0x432 | 0x433 | 0x435 => vec![lit("Your craft attempt fails.", ERR)],
        0x434 => vec![lit("Given that number of items, you cannot craft anything.", ERR)],
        0x437 => vec![lit("Either you or one of the items involved does not pass the requirements for this craft interaction.", ERR)],
        0x438 => vec![lit("You do not have all the neccessary items.", ERR)],
        0x439 => vec![lit("Not all the items are avaliable.", ERR)],
        0x43A => vec![lit("You must be at rest in peace mode to do trade skills.", ERR)],
        0x43B => vec![lit("You are not trained in that trade skill.", ERR)],
        0x43C => vec![lit("Your hands must be free.", ERR)],
        0x43D => vec![lit("You cannot link to that portal!\n", MAGIC)],
        0x43E => vec![lit("You have solved this quest too recently!\n", 0)],
        0x43F => vec![lit("You have solved this quest too many times!\n", 0)],
        0x445 => vec![lit("This item requires you to complete a specific quest before you can pick it up!\n", 0)],
        0x45C => vec![lit("Player killers may not interact with that portal!\n", MAGIC)],
        0x45D => vec![lit("Non-player killers may not interact with that portal!\n", MAGIC)],
        0x45E | 0x45F => vec![lit("You do not own a house!", ERR)],
        0x466 => vec![lit("You must purchase Asheron's Call: Dark Majesty to interact with that portal.\n", MAGIC)],
        0x469 => vec![lit("You have used all the hooks you are allowed to use for this house.\n", 0)],
        0x46A => vec![sub("<S> doesn't know what to do with that.\n", 0)],
        0x474 => vec![lit("You must complete a quest to interact with that portal.\n", MAGIC)],
        0x47F => vec![lit("You must own a house to use this command.", ERR)],
        0x480 | 0x481 => vec![lit("Your monarch does not own a mansion or a villa!", ERR)],
        0x482 => vec![lit("Your monarch has closed the mansion to the Allegiance.", ERR)],
        0x488 => vec![sub("You must be above level <S> to purchase this dwelling.\n", 0)],
        0x489 => vec![sub("You must be at or below level <S> to purchase this dwelling.\n", 0)],
        0x48A => vec![lit("You must be a monarch to purchase this dwelling.\n", 0)],
        0x48B => vec![sub("You must be above allegiance rank <S> to purchase this dwelling.\n", 0)],
        0x48C => vec![sub("You must be at or below allegiance rank <S> to purchase this dwelling.\n", 0)],
        0x48E => vec![lit("Your offer of Allegiance has been ignored.", ERR)],
        0x48F => vec![lit("You are already involved in something!", ERR)],
        0x490 => vec![lit("You must be a monarch to use this command.", ERR)],
        0x491 => vec![lit("You must specify a character to boot.", ERR)],
        0x492 => vec![lit("You can't boot yourself!", ERR)],
        0x493 => vec![lit("That character does not exist.", ERR)],
        0x494 => vec![lit("That person is not a member of your Allegiance!", ERR)],
        0x495 => vec![lit("No patron from which to break!", ERR)],
        0x496 => vec![lit("Your Allegiance has been dissolved!\n", 0)],
        0x497 => vec![lit("Your patron's Allegiance to you has been broken!\n", 0)],
        0x498 => vec![lit("You have moved too far!", ERR)],
        0x499 => vec![lit("That is not a valid destination!", ERR)],
        0x49A => vec![lit("You must purchase Asheron's Call -- Dark Majesty to use this function.", ERR)],
        0x49B => vec![lit("You fail to link with the lifestone!\n", MAGIC)],
        0x49C => vec![lit("You wandered too far to link with the lifestone!\n", MAGIC)],
        0x49D => vec![lit("You successfully link with the lifestone!\n", MAGIC)],
        0x49E => vec![lit("You must have linked with a lifestone in order to recall to it!\n", MAGIC)],
        0x49F => vec![lit("You fail to recall to the lifestone!\n", MAGIC)],
        0x4A0 => vec![lit("You fail to link with the portal!\n", MAGIC)],
        0x4A1 => vec![lit("You successfully link with the portal!\n", MAGIC)],
        0x4A2 => vec![lit("You fail to recall to the portal!\n", MAGIC)],
        0x4A3 => vec![lit("You must have linked with a portal in order to recall to it!\n", MAGIC)],
        0x4A4 => vec![lit("You fail to summon the portal!\n", MAGIC)],
        0x4A5 => vec![lit("You must have linked with a portal in order to summon it!\n", MAGIC)],
        0x4A6 => vec![lit("You fail to teleport!\n", MAGIC)],
        0x4A7 => vec![lit("You have been teleported too recently!\n", MAGIC)],
        0x4A8 => vec![lit("You must be an Advocate to interact with that portal.\n", MAGIC)],
        0x4AA => vec![lit("Players may not interact with that portal.\n", MAGIC)],
        0x4AB => vec![lit("You are not powerful enough to interact with that portal!\n", MAGIC)],
        0x4AC => vec![lit("You are too powerful to interact with that portal!\n", MAGIC)],
        0x4AD => vec![lit("You cannot recall to that portal!\n", MAGIC)],
        0x4AE => vec![lit("You cannot summon that portal!\n", MAGIC)],
        0x4AF => vec![lit("The lock is already unlocked.", ERR)],
        0x4B0 => vec![lit("You can't lock or unlock that!", ERR)],
        0x4B1 => vec![lit("You can't lock or unlock what is open!", ERR)],
        0x4B2 => vec![lit("The key doesn't fit this lock.\n", 0)],
        0x4B3 => vec![lit("The lock has been used too recently.", ERR)],
        0x4B4 => vec![lit("You aren't trained in lockpicking!", ERR)],
        0x4B5 => vec![lit("You must specify a character to query.", ERR)],
        0x4B6 => vec![lit("Please use the allegiance panel to view your own information.", ERR)],
        0x4B7 => vec![lit("You have used that command too recently.", ERR)],
        0x4B8 | 0x4B9 | 0x4BA => Vec::new(),
        0x4BD => vec![lit("You do not own that salvage tool!\n", 0)],
        0x4BE => vec![lit("You do not own that item!\n", 0)],
        0x4BF => if string.is_empty() { vec![lit("The item was not suitable for salvaging.", ERR)] } else { vec![sub("The <S> was not suitable for salvaging.", ERR)] },
        0x4C0 => if string.is_empty() { vec![lit("The item contains the wrong material.", ERR)] } else { vec![sub("The <S> contains the wrong material.", ERR)] },
        0x4C1 => vec![lit("The material cannot be created.\n", 0)],
        0x4C2 => vec![lit("The list of items you are attempting to salvage is invalid.\n", 0)],
        0x4C3 => vec![lit("You cannot salvage items that you are trading!\n", 0)],
        0x4C4 => vec![lit("You must be a guest in this house to interact with that portal.\n", MAGIC)],
        0x4C5 => vec![lit("Your Allegiance Rank is too low to use that item's magic.", ERR)],
        0x4C6 => vec![sub("You must be <S> to use that item's magic.", ERR)],
        0x4C7 => vec![lit("Your Arcane Lore skill is too low to use that item's magic.", ERR)],
        0x4C8 => vec![lit("That item doesn't have enough Mana.", ERR)],
        0x4C9 => vec![sub("Your <S> is too low to use that item's magic.", ERR)],
        0x4CA => vec![sub("Only <S> may use that item's magic.", ERR)],
        0x4CB => vec![sub("You must have <S> specialized to use that item's magic.", ERR)],
        0x4CC => vec![lit("You have been involved in a player killer battle too recently to do that!\n", MAGIC)],
        0x4CF => vec![sub("<S> cannot accept stacked objects. Try giving one at a time.\n", 0)],
        0x4D0 => vec![lit("You have failed to alter your skill.\n", 0)],
        0x4D1 => vec![sub("Your <S> skill must be trained, not untrained or specialized, in order to be altered in this way!\n", 0)],
        0x4D2 => vec![sub("You do not have enough skill credits to specialize your <S> skill.\n", 0)],
        0x4D3 => vec![sub("You have too many available experience points to be able to absorb the experience points from your <S> skill. Please spend some of your experience points and try again.\n", 0)],
        0x4D4 => vec![sub("Your <S> skill is already untrained!\n", 0)],
        0x4D5 => vec![sub("You are currently wielding items which require a certain level of <S>.  Your <S> skill cannot be lowered while you are wielding these items.  Please remove these items and try again.\n", 0)],
        0x4D6 => vec![sub("You have succeeded in specializing your <S> skill!\n", 0)],
        0x4D7 => vec![sub("You have succeeded in lowering your <S> skill from specialized to trained!\n", 0)],
        0x4D8 => vec![sub("You have succeeded in untraining your <S> skill!\n", 0)],
        0x4D9 => vec![sub("Although you cannot untrain your <S> skill, you have succeeded in recovering all the experience you had invested in it.\n", 0)],
        0x4DA => vec![sub("You have too many credits invested in specialized skills already! Before you can specialize your <S> skill, you will need to unspecialize some other skill.\n", 0)],
        0x4DD => vec![lit("You have failed to alter your attributes.\n", 0)],
        0x4DE | 0x4DF | 0x55A => vec![sub("<S>\n", 0)],
        0x4E0 => vec![lit("You are currently wielding items which require a certain level of skill. Your attributes cannot be transferred while you are wielding these items. Please remove these items and try again.\n", 0)],
        0x4E1 => vec![lit("You have succeeded in transferring your attributes!\n", 0)],
        0x4E2 => vec![lit("This hook is a duplicated housing object. You may not add items to a duplicated housing object. Please empty the hook and allow it to reset.\n", 0)],
        0x4E3 => vec![lit("That item is of the wrong type to be placed on this hook.\n", 0)],
        0x4E4 => vec![lit("This chest is a duplicated housing object. You may not add items to a duplicated housing object. Please empty everything -- including backpacks -- out of the chest and allow the chest to reset.\n", 0)],
        0x4E5 => vec![lit("This hook was a duplicated housing object. Since it is now empty, it will be deleted momentarily. Once it is gone, it is safe to use the other, non-duplicated hook that is here.\n", 0)],
        0x4E6 => vec![lit("This chest was a duplicated housing object. Since it is now empty, it will be deleted momentarily. Once it is gone, it is safe to use the other, non-duplicated chest that is here.\n", 0)],
        0x4E7 => vec![lit("You cannot swear allegiance to anyone because you own a monarch-only house. Please abandon your house and try again.\n", 0)],
        0x4E8 => vec![sub("The <S> cannot be used while on a hook and only the owner may open the hook.\n", 0)],
        0x4E9 => vec![sub("The <S> cannot be used while on a hook, use the '@house hooks on' command to make the hook openable.\n", 0)],
        0x4EA => vec![sub("The <S> can only be used while on a hook.\n", 0)],
        0x4EB => vec![lit("You can't do that while in the air!", ERR)],
        0x4EC => vec![lit("You cannot modify your player killer status while you are recovering from a PK death.\n", 0)],
        0x4ED => vec![lit("Advocates may not change their player killer status!\n", 0)],
        0x4EE => vec![lit("Your level is too low to change your player killer status with this object.\n", 0)],
        0x4EF => vec![lit("Your level is too high to change your player killer status with this object.\n", 0)],
        0x4F0 => vec![lit("You feel a harsh dissonance, and you sense that an act of killing you have committed recently is interfering with the conversion.\n", 0)],
        0x4F1 => vec![lit("Bael'Zharon's power flows through you again. You are once more a player killer.\n", 0)],
        0x4F2 => vec![lit("Bael'Zharon has granted you respite after your moment of weakness. You are temporarily no longer a player killer.\n", 0)],
        0x4F3 => vec![lit("Lite Player Killers may not interact with that portal!\n", MAGIC)],
        0x4F4 => vec![sub("<S> fails to affect you because $s cannot affect anyone!\n", MAGIC)],
        0x4F5 => vec![sub("<S> fails to affect you because you cannot be harmed!\n", MAGIC)],
        0x4F6 => vec![sub("<S> fails to affect you because <S> is not a player killer!\n", MAGIC)],
        0x4F7 => vec![sub("<S> fails to affect you because you are not a player killer!\n", MAGIC)],
        0x4F8 => vec![sub("<S> fails to affect you because you are not the same sort of player killer as <S>!\n", MAGIC)],
        0x4F9 => vec![sub("<S> fails to affect you across a house boundary!\n", MAGIC)],
        0x4FA => vec![sub("<S> is an invalid target.\n", MAGIC)],
        0x4FB => vec![sub("You are an invalid target for the spell of <S>.\n", MAGIC)],
        0x4FC => vec![lit("You aren't trained in healing!", ERR)],
        0x4FD => vec![lit("You don't own that healing kit!", ERR)],
        0x4FE => vec![lit("You can't heal that!", ERR)],
        0x4FF => vec![sub("<S> is already at full health!", ERR)],
        0x500 => vec![lit("You aren't ready to heal!", ERR)],
        0x501 => vec![lit("You can only use Healing Kits on player characters.", ERR)],
        0x502 => vec![lit("The Lifestone's magic protects you from the attack!\n", MAGIC)],
        0x503 => vec![lit("The portal's residual energy protects you from the attack!\n", MAGIC)],
        0x504 => vec![lit("You are enveloped in a feeling of warmth as you are brought back into the protection of the Light. You are once again a Non-Player Killer.\n", 0)],
        0x505 => vec![lit("You're too close to your sanctuary!", ERR)],
        0x506 => vec![lit("You can't do that -- you're trading!", ERR)],
        0x507 => vec![lit("Only Non-Player Killers may enter PK Lite. Please see @help pklite for more details about this command.\n", 0)],
        0x508 => vec![lit("A cold wind touches your heart. You are now a Player Killer Lite.\n", 0)],
        0x509 => vec![sub("<S> has no appropriate targets equipped for this spell.\n", MAGIC)],
        0x50A => vec![sub("You have no appropriate targets equipped for <S>'s spell.\n", MAGIC)],
        0x50B => vec![sub("<S> is now an open fellowship; anyone may recruit new members.\n", 0)],
        0x50C => vec![sub("<S> is now a closed fellowship.\n", 0)],
        0x50D => vec![sub("<S> is now the leader of this fellowship.\n", 0)],
        0x50E => vec![sub("You have passed leadership of the fellowship to <S>\n", 0)],
        0x50F => vec![lit("You do not belong to a Fellowship.", ERR)],
        0x510 => vec![sub("You may not hook any more <S> on your house.  You already have the maximum number of <S> hooked or you are not permitted to hook any on your type of house.\n", 0)],
        0x512 => vec![lit("You are now using the maximum number of hooks.  You cannot use another hook until you take an item off one of your hooks.\n", 0)],
        0x513 => vec![lit("You are no longer using the maximum number of hooks.  You may again add items to your hooks.\n", 0)],
        0x514 => vec![sub("You now have the maximum number of <S> hooked.  You cannot hook any additional <S> until you remove one or more from your house.\n", 0)],
        0x515 => vec![sub("You no longer have the maximum number of <S> hooked.  You may hook additional <S>.\n", 0)],
        0x516 => vec![lit("You are not permitted to use that hook.\n", 0)],
        0x517 => vec![sub("<S> is not close enough to your level.\n", 0)],
        0x518 => vec![sub("This fellowship is locked; <S> cannot be recruited into the fellowship.\n", 0)],
        0x519 => vec![lit("The fellowship is locked, you were not added to the fellowship.\n", 0)],
        0x51A => vec![lit("Only the original owner may use that item's magic.", ERR)],
        0x51B => vec![sub("You have entered the <S> channel.\n", 0)],
        0x51C => vec![sub("You have left the <S> channel.\n", 0)],
        0x51E => vec![sub("<S> will not receive your message, please use urgent assistance to speak with an in-game representative\n", 0)],
        0x51F => vec![sub("Message Blocked: <S>", ERR)],
        0x520 => vec![lit("You cannot add anymore people to the list of players that you can hear.\n", 0)],
        0x521 => vec![sub("<S> has been added to the list of people you can hear.\n", 0)],
        0x522 => vec![sub("<S> has been removed from the list of people you can hear.\n", 0)],
        0x523 => vec![lit("You are now deaf to player's screams.\n", 0)],
        0x524 => vec![lit("You can hear all players once again.\n", 0)],
        0x525 => vec![sub("You fail to remove <S> from your loud list.\n", 0)],
        0x526 => vec![lit("You chicken out.", ERR)],
        0x527 => vec![lit("You cannot posssibly succeed.", ERR)],
        0x528 => vec![lit("The fellowship is locked; you cannot open locked fellowships.\n", 0)],
        0x529 => vec![lit("Trade Complete!", ERR)],
        0x52A => vec![lit("That is not a salvaging tool.", ERR)],
        0x52B => vec![lit("That person is not available now.", ERR)],
        0x52C => vec![sub("You are now snooping on <S>.\n", 0)],
        0x52D => vec![sub("You are no longer snooping on <S>.\n", 0)],
        0x52E => vec![sub("You fail to snoop on <S>.\n", 0)],
        0x52F => vec![sub("<S> attempted to snoop on you.\n", 0)],
        0x530 => vec![sub("<S> is already being snooped on, only one person may snoop on another at a time.\n", 0)],
        0x531 => vec![sub("<S> is in limbo and cannot receive your message.\n", 0)],
        0x532 => vec![lit("You must wait 30 days after purchasing a house before you may purchase another with any character on the same account. This applies to all housing except apartments.\n", 0)],
        0x533 => vec![sub("You have been booted from your allegiance chat room. Use \"@allegiance chat on\" to rejoin. (<S>).\n", 0)],
        0x534 => vec![sub("<S> has been booted from the allegiance chat room.\n", 0)],
        0x535 => vec![lit("You do not have the authority within your allegiance to do that.\n", 0)],
        0x536 => vec![sub("The account of <S> is already banned from the allegiance.\n", 0)],
        0x537 => vec![sub("The account of <S> is not banned from the allegiance.\n", 0)],
        0x538 => vec![sub("The account of <S> was not unbanned from the allegiance.\n", 0)],
        0x539 => vec![sub("The account of <S> has been banned from the allegiance.\n", 0)],
        0x53A => vec![sub("The account of <S> is no longer banned from the allegiance.\n", 0)],
        0x53B => vec![lit("Banned Characters: ", 0), sub("<S>", 0), lit("\n", 0)],
        0x53E => vec![sub("<S> is banned from the allegiance!\n", 0)],
        0x53F => vec![sub("You are banned from <S>'s allegiance!\n", 0)],
        0x540 => vec![lit("You have the maximum number of accounts banned.!\n", 0)],
        0x541 => vec![sub("<S> is now an allegiance officer.\n", 0)],
        0x542 => vec![sub("An unspecified error occurred while attempting to set <S> as an allegiance officer.\n", 0)],
        0x543 => vec![sub("<S> is no longer an allegiance officer.\n", 0)],
        0x544 => vec![sub("An unspecified error occurred while attempting to remove <S> as an allegiance officer.\n", 0)],
        0x545 => vec![lit("You already have the maximum number of allegiance officers. You must remove some before you add any more.\n", 0)],
        0x546 => vec![lit("Your allegiance officers have been cleared.\n", 0)],
        0x547 => vec![sub("You must wait <S> before communicating again!\n", 0)],
        0x548 => vec![lit("You cannot join any chat channels while gagged.\n", 0)],
        0x549 => vec![sub("Your allegiance officer status has been modified. You now hold the position of: <S>.\n", 0)],
        0x54A => vec![lit("You are no longer an allegiance officer.\n", 0)],
        0x54B => vec![sub("<S> is already an allegiance officer of that level.\n", 0)],
        0x54C => vec![lit("Your allegiance does not have a hometown.\n", 0)],
        0x54D => vec![sub("The <S> is currently in use.\n", ERR)],
        0x54E => vec![lit("The hook does not contain a usable item. You cannot open the hook because you do not own the house to which it belongs.\n", 0)],
        0x54F => vec![lit("The hook does not contain a usable item. Use the '@house hooks on'command to make the hook openable.\n", 0)],
        0x550 => vec![lit("Out of Range!", ERR)],
        0x551 => vec![sub("You are not listening to the <S> channel!\n", 0)],
        0x552 => vec![lit("You must purchase Asheron's Call -- Throne of Destiny to use this function.", ERR)],
        0x553 => vec![lit("You must purchase Asheron's Call -- Throne of Destiny to use this item.", ERR)],
        0x554 => vec![lit("You must purchase Asheron's Call -- Throne of Destiny to use this portal.", ERR)],
        0x555 => vec![lit("You must purchase Asheron's Call -- Throne of Destiny to access this quest.", ERR)],
        0x556 => vec![lit("You have failed to complete the augmentation.\n", 0)],
        0x557 => vec![lit("You have used this augmentation too many times already.\n", 0)],
        0x558 => vec![lit("You have used augmentations of this type too many times already.\n", 0)],
        0x559 => vec![lit("You do not have enough unspent experience available to purchase this augmentation.\n", 0)],
        0x55B => vec![sub("Congratulations! You have succeeded in acquiring the <S> augmentation.\n", 0)],
        0x55C => vec![sub("Although your augmentation will not allow you to untrain your <S> skill, you have succeeded in recovering all the experience you had invested in it.\n", 0)],
        0x55D => vec![lit("You must exit the Training Academy before that command will be available to you.\n", 0)],
        0x55E => vec![sub("<S>", 0)],
        0x55F => vec![lit("Only Player Killer characters may use this command!\n", 0)],
        0x560 => vec![lit("Only Player Killer Lite characters may use this command!\n", 0)],
        0x561 => vec![lit("You may only have a maximum of 50 friends at once. If you wish to add more friends, you must first remove some.", ERR)],
        0x562 => vec![sub("<S> is already on your friends list!\n", 0)],
        0x563 => vec![lit("That character is not on your friends list!\n", 0)],
        0x564 => vec![lit("Only the character who owns the house may use this command.", 0)],
        0x565 => vec![lit("That allegiance name is invalid because it is empty. Please use the @allegiance name clear command to clear your allegiance name.\n", 0)],
        0x566 | 0x571 => vec![lit("That allegiance name is too long. Please choose another name.\n", 0)],
        0x567 => vec![lit("That allegiance name contains illegal characters. Please choose another name using only letters, spaces, - and '.\n", 0)],
        0x568 => vec![lit("That allegiance name is not appropriate. Please choose another name.\n", 0)],
        0x569 => vec![lit("That allegiance name is already in use. Please choose another name.\n", 0)],
        0x56A => vec![sub("You may only change your allegiance name once every 24 hours. You may change your allegiance name again in <S>.\n", 0)],
        0x56B => vec![lit("Your allegiance name has been cleared.\n", 0)],
        0x56C => vec![lit("That is already the name of your allegiance!\n", 0)],
        0x56D => vec![sub("<S> is the monarch and cannot be promoted or demoted.\n", 0)],
        0x56E => vec![sub("That level of allegiance officer is now known as: <S>.\n", 0)],
        0x56F => vec![lit("That is an invalid officer level.\n", 0)],
        0x570 => vec![lit("That allegiance officer title is not appropriate.\n", 0)],
        0x572 => vec![lit("All of your allegiance officer titles have been cleared.\n", 0)],
        0x573 => vec![lit("That allegiance title contains illegal characters. Please choose another name using only letters, spaces, - and '.\n", 0)],
        0x574 => vec![sub("Your allegiance is currently: <S>.\n", 0)],
        0x575 => vec![sub("Your allegiance is now: <S>.\n", 0)],
        0x576 => vec![sub("You may not accept the offer of allegiance from <S> because your allegiance is locked.\n", 0)],
        0x577 => vec![sub("You may not swear allegiance at this time because the allegiance of <S> is locked.\n", 0)],
        0x578 => vec![sub("You have pre-approved <S> to join your allegiance.\n", 0)],
        0x579 => vec![lit("You have not pre-approved any vassals to join your allegiance.\n", 0)],
        0x57A => vec![sub("<S> is already a member of your allegiance!\n", 0)],
        0x57B => vec![sub("<S> has been pre-approved to join your allegiance.\n", 0)],
        0x57C => vec![lit("You have cleared the pre-approved vassal for your allegiance.\n", 0)],
        0x57D => vec![lit("That character is already gagged!\n", 0)],
        0x57E => vec![lit("That character is not currently gagged!\n", 0)],
        0x57F => vec![sub("Your allegiance chat privileges have been temporarily removed by <S>. Until they are restored, you may not view or speak in the allegiance chat channel.", 0)],
        0x580 => vec![sub("<S> is now temporarily unable to view or speak in allegiance chat. The gag will run out in 5 minutes, or <S> may be explicitly ungagged before then.", 0)],
        0x581 => vec![lit("Your allegiance chat privileges have been restored.\n", 0)],
        0x582 => vec![sub("Your allegiance chat privileges have been restored by <S>.", 0)],
        0x583 => vec![sub("You have restored allegiance chat privileges to <S>.", 0)],
        0x584 => vec![lit("You cannot pick up more of that item!", ERR)],
        0x585 => vec![lit("You are restricted to clothes and armor created for your race.", ERR)],
        0x586 => vec![lit("That item was specifically created for another race.", ERR)],
        0x587 => vec![lit("Olthoi cannot interact with that!\n", MAGIC)],
        0x588 => vec![lit("Olthoi cannot use regular lifestones! Asheron would not allow it!\n", MAGIC)],
        0x589 => vec![lit("The vendor looks at you in horror!\n", MAGIC)],
        0x58A => vec![sub("<S> cowers from you!\n", 0)],
        0x58B => vec![lit("As a mindless engine of destruction an Olthoi cannot join a fellowship!\n", MAGIC)],
        0x58C => vec![lit("The Olthoi only have an allegiance to the Olthoi Queen!\n", MAGIC)],
        0x58D => vec![lit("You cannot use that item!\n", MAGIC)],
        0x58E => vec![lit("This person will not interact with you!\n", MAGIC)],
        0x58F => vec![lit("Only Olthoi may pass through this portal!\n", MAGIC)],
        0x590 => vec![lit("Olthoi may not pass through this portal!\n", MAGIC)],
        0x591 => vec![lit("You may not pass through this portal while Vitae weakens you!\n", MAGIC)],
        0x592 => vec![lit("This character must be two weeks old or have been created on an account at least two weeks old to use this portal!\n", MAGIC)],
        0x593 => vec![lit("Olthoi characters can only use Lifestone and PK Arena recalls!\n", MAGIC)],
        _ => Vec::new(),
    }
}

/// §3.6's sentence and chat type for one channel, with the sender's tag / the
/// display name substituted.
struct ChannelSentence {
    text: String,
    chat_type: u32,
}

fn channel_sentence(channel: u32, sender: &str, msg: &str) -> ChannelSentence {
    // The tags carry id **0** — a name click on a broadcast line starts a tell by name.
    let tag = tell_tag(0, sender);
    let echo = sender.is_empty();
    let (text, chat_type) = match channel {
        0x800 => {
            if echo {
                (format!("[Fellowship] You say, \"{msg}\"\n"), 0x13)
            } else {
                (format!("[Fellowship] {tag} says, \"{msg}\"\n"), 0x13)
            }
        }
        0x1000 => {
            if echo {
                (format!("You say to your Vassals, \"{msg}\"\n"), 0xB)
            } else {
                (format!("Your patron {tag} says to you, \"{msg}\"\n"), 0xA)
            }
        }
        0x2000 => {
            if echo {
                (format!("You say to your Patron, \"{msg}\"\n"), 0xB)
            } else {
                (format!("Your vassal {tag} says to you, \"{msg}\"\n"), 0xA)
            }
        }
        0x4000 => {
            if echo {
                (format!("You say to your Monarch, \"{msg}\"\n"), 0xB)
            } else {
                (format!("Your follower {tag} says to you, \"{msg}\"\n"), 0xA)
            }
        }
        0x100_0000 => {
            if echo {
                (format!("[Co-Vassals] You say, \"{msg}\"\n"), 0xA)
            } else {
                (format!("[Co-Vassals] {tag} says, \"{msg}\"\n"), 0xA)
            }
        }
        0x200_0000 => {
            if echo {
                (format!("[Allegiance Broadcast] You say, \"{msg}\"\n"), 0xA)
            } else {
                (
                    format!("[Allegiance Broadcast] {tag} says, \"{msg}\"\n"),
                    0xA,
                )
            }
        }
        // FellowBroadcast: the echo is the message alone; the received line has NO
        // closing quote — a retail quirk to reproduce, not fix.
        0x400_0000 => {
            if echo {
                (format!("{msg}\n"), 0x13)
            } else {
                (
                    format!("{tag} says on the FellowBroadcast channel, \"{msg}\n"),
                    8,
                )
            }
        }
        _ => {
            let name = channel_name(channel).unwrap_or(UNKNOWN_CHANNEL);
            let (echo_type, recv_type) = match channel {
                0x400 => (0xF, 0xF),
                0x1 => (0xE, 0xE),
                _ => (9, 8),
            };
            if echo {
                (
                    format!("You say on the {name} channel, \"{msg}\"\n"),
                    echo_type,
                )
            } else {
                (
                    format!("{tag} says on the {name} channel, \"{msg}\"\n"),
                    recv_type,
                )
            }
        }
    };
    ChannelSentence { text, chat_type }
}

/// The client's live chat state.
///
/// Holds the server's squelch database, the server's Turbine room ids, and the names
/// `gmCCommunicationSystem` keeps for the reply commands: `lastTeller` /
/// `lastTellerName` (`@reply`, the `Reply` key, `/r `), `lastTelleeName` (`@retell`),
/// `lastAtMonarchUserName` (`@mr`) and `lastAtPatronUserName` (`@pr`). All are lost at
/// logout (§5.7).
#[derive(Debug, Clone, Default)]
pub struct ChatModel {
    /// The local player's object id. Zero means "not yet known" — §3.2 / §3.3 / §3.5's
    /// *"no player yet → dropped"*.
    pub player_id: u32,
    squelch: CanHear,
    rooms: Option<ChatRoomTracker>,
    last_teller: Option<(PString, u32)>,
    last_tellee: Option<PString>,
    last_monarch_speaker: Option<PString>,
    last_patron_speaker: Option<PString>,
    /// §3.2.1's hearer state for the message being routed.
    pub listener: Listener,
}

impl ChatModel {
    pub fn new(player_id: u32) -> ChatModel {
        ChatModel {
            player_id,
            ..ChatModel::default()
        }
    }

    pub fn squelch(&self) -> &CanHear {
        &self.squelch
    }

    /// The Turbine room ids, once `0x0295` has delivered them. `None` before that — and
    /// **a zero id inside them means "no such room for you"**, which is not the same as
    /// not having been told.
    pub fn rooms(&self) -> Option<&ChatRoomTracker> {
        self.rooms.as_ref()
    }

    /// The last character to tell you, and their object id — `GetLastTellerName`.
    pub fn last_teller(&self) -> Option<&(PString, u32)> {
        self.last_teller.as_ref()
    }

    /// The last character you told — `SetLastTelleeName`, which `/retell` re-uses.
    pub fn last_tellee(&self) -> Option<&PString> {
        self.last_tellee.as_ref()
    }

    /// `GetLastAtMonarchUserName` — the follower whose Monarch-channel line arrived
    /// last (§3.6), the `@mr` / `MonarchReply` target.
    pub fn last_monarch_speaker(&self) -> Option<&PString> {
        self.last_monarch_speaker.as_ref()
    }

    /// `GetLastAtPatronUserName` — the vassal whose Patron-channel line arrived last
    /// (§3.6), the `@pr` / `PatronReply` target.
    pub fn last_patron_speaker(&self) -> Option<&PString> {
        self.last_patron_speaker.as_ref()
    }

    /// `IsSquelched(0, "", type)` — the **global** squelch of a chat type
    /// (`@filter -allegiance` and the like), which the broadcasts and `TextboxString`
    /// test with no speaker (§3.6, §3.7, §3.11).
    pub fn type_is_squelched(&self, chat_type: u32) -> bool {
        self.squelch.database().is_squelched(0, chat_type, None)
    }

    /// `uiChatInterfaceProvider::OnSendToRoom(room, sender, text, BLOB)` (§3.9) for one
    /// `0xF7DE` EVENT 1/1: (1) `IsMessageSafe(text)` — a `<tell:` anywhere drops it;
    /// (2) `SquelchDB::IsSquelched(sender id, "", 1 All)` with the sender id = the
    /// blob's first dword; (3) `GetChatFormat` over the CURRENT tracker — an id matching
    /// no field shows nothing; (4) the line for `AddTextToScroll(text, type, true, 0)`.
    /// There is no `Hear*` test: the server decides who receives (§3.12 step 3).
    pub fn receive_turbine(&mut self, event: &ac_proto::turbinechat::SendToRoom) -> Received {
        let text = String::from_utf16_lossy(&event.text);
        let sender = String::from_utf16_lossy(&event.sender);
        if !is_message_safe(&text) {
            return Received::Dropped(DropReason::Unsafe);
        }
        let sender_id = event.sender_id().unwrap_or(0);
        if self.squelch.database().is_squelched(sender_id, 1, None) {
            return Received::Dropped(DropReason::Squelched);
        }
        let Some(scroll) = self
            .rooms
            .as_ref()
            .and_then(|t| turbine_room_line(t, event.room, &sender, &text))
        else {
            return Received::Dropped(DropReason::UnknownRoom);
        };
        let mut l = ChatLine::new(Destination::TurbineRoom { room: event.room });
        l.speaker = PString::new(&sender);
        l.speaker_id = sender_id;
        l.text = PString::new(&text);
        l.scroll = Some(scroll);
        Received::Line(Box::new(l))
    }

    /// Route one of the ten §3.13 messages, rendering it as `ui/chat.md` §3 states.
    ///
    /// `range` is the caller's distance verdict for the ambient messages — the radar
    /// cut for the emotes, `ObjectsInRange(player, speaker, range)` for `0x02BC` — and
    /// is ignored for everything that has no speaker in the world.
    pub fn receive(&mut self, event: &ChatEvent, range: Audible) -> Received {
        match event {
            ChatEvent::SetSquelchDb(db) => {
                self.squelch.install(SquelchDb::clone(db));
                Received::SquelchInstalled
            }
            ChatEvent::RecvChatRoomTracker(t) => {
                self.rooms = Some(*t);
                Received::RoomsUpdated(*t)
            }
            ChatEvent::PopUpString { text } => {
                let mut l = ChatLine::new(Destination::PopUp);
                l.text = text.clone();
                Received::Line(Box::new(l))
            }
            ChatEvent::ChannelList(v) => self.list_line(ListKind::ListeningCharacters, v),
            ChatEvent::ChannelIndex(v) => self.list_line(ListKind::AvailableChannels, v),
            ChatEvent::ChannelBroadcast {
                channel,
                sender_name,
                message,
            } => {
                let sender = sender_name.text();
                let msg = message.text();
                let s = channel_sentence(*channel, &sender, &msg);
                if !sender.is_empty() {
                    match *channel {
                        0x2000 => self.last_patron_speaker = Some(sender_name.clone()),
                        0x4000 => self.last_monarch_speaker = Some(sender_name.clone()),
                        _ => {}
                    }
                }
                if self.type_is_squelched(s.chat_type) {
                    return Received::Dropped(DropReason::Squelched);
                }
                let mut l = ChatLine::new(Destination::Channel {
                    channel: *channel,
                    echo: sender.is_empty(),
                });
                l.speaker = sender_name.clone();
                l.text = message.clone();
                l.scrolled(s.text, s.chat_type)
            }
            ChatEvent::HearEmote {
                sender_id,
                sender_name,
                text,
            } => self.emote_line(*sender_id, sender_name, text, false, range),
            ChatEvent::HearSoulEmote {
                sender_id,
                sender_name,
                text,
            } => {
                // The handler's own first branch: your own soul emote is dropped
                // outright, before anything else is decided (it was rendered locally
                // by `Pose`, §1.10).
                if self.player_id != 0 && *sender_id == self.player_id {
                    return Received::Dropped(DropReason::OwnSoulEmote);
                }
                self.emote_line(*sender_id, sender_name, text, true, range)
            }
            ChatEvent::HearRangedSpeech {
                message,
                speaker_name,
                speaker_id,
                range: r,
                chat_type,
            } => {
                // §3.3: no player or `id == 0` → dropped; `IsSquelched(id, "", type)`
                // → dropped; `!ObjectsInRange(player, id, range)` → dropped.
                if self.player_id == 0 || *speaker_id == 0 {
                    return Received::Dropped(DropReason::NoSpeaker);
                }
                if self
                    .squelch
                    .database()
                    .is_squelched(*speaker_id, *chat_type, None)
                {
                    return Received::Dropped(DropReason::Squelched);
                }
                if range == Audible::OutOfRange {
                    return Received::Dropped(DropReason::OutOfRange);
                }
                let name = speaker_name.text();
                let words = message.text();
                let mut l = ChatLine::new(Destination::Local {
                    chat_type: *chat_type,
                });
                l.speaker = speaker_name.clone();
                l.speaker_id = *speaker_id;
                l.text = message.clone();
                l.range = Some(*r);
                l.scrolled(
                    format!("{} says, \"{words}\"\n", speaker_text(*speaker_id, &name)),
                    *chat_type,
                )
            }
            ChatEvent::HearDirectSpeech {
                message,
                speaker_name,
                speaker_id,
                target_id,
                chat_type,
                ..
            } => {
                // §3.5 step 1: no player → dropped; `id == target` → *You think*.
                if self.player_id == 0 {
                    return Received::Dropped(DropReason::NoSpeaker);
                }
                let msg = message.text();
                if speaker_id == target_id {
                    // [DERIVED — the type: §3.5 step 1 reads it from word 5 or word 6
                    // and cannot say which (`[UNKNOWN which]`); word 5 is `chat_type`,
                    // the field the ordinary branch renders at, and `3 Tell` in all 95
                    // captured self-tells where word 6 is 0. Wrong → a self-tell is
                    // green (type 0) where this shows it yellow.]
                    let mut l = ChatLine::new(Destination::Tell);
                    l.speaker = speaker_name.clone();
                    l.speaker_id = *speaker_id;
                    l.text = message.clone();
                    return l.scrolled(format!("You think, \"{msg}\"\n"), *chat_type);
                }
                // Step 2: the decoration on the name (the translation is not built —
                // see `decorate`).
                let (name, _) = decorate(&speaker_name.text());
                let text = if *target_id == self.player_id {
                    // Step 3: the reply target is recorded for a PLAYER id only.
                    if is_player_id(*speaker_id) {
                        self.last_teller = Some((speaker_name.clone(), *speaker_id));
                    }
                    format!(
                        "{} tells you, \"{msg}\"\n",
                        speaker_text(*speaker_id, &name)
                    )
                } else {
                    format!("{name} {msg}\n")
                };
                let mut l = ChatLine::new(Destination::Tell);
                l.speaker = speaker_name.clone();
                l.speaker_id = *speaker_id;
                l.text = message.clone();
                l.scrolled(text, *chat_type)
            }
        }
    }

    /// §3.10: the two list answers — the sentence + `   ` + each name + `\n`, type 0.
    fn list_line(&self, kind: ListKind, entries: &[PString]) -> Received {
        let mut text = kind.heading().to_string();
        for e in entries {
            text.push_str(ListKind::INDENT);
            text.push_str(&e.text());
            text.push('\n');
        }
        let mut l = ChatLine::new(Destination::List(kind));
        l.entries = entries.to_vec();
        l.scrolled(text, 0)
    }

    /// Route `0x02BB HearSpeech`, `0xF7E0 TextboxString` and the two `WeenieError`s,
    /// which are `8.3`'s messages and arrive as [`MagicEvent`]s.
    ///
    /// They are part of the chat band all the same — §3.13.1 lists the first two, and
    /// §3.8 is the refusal's renderer — and a client that routed only [`ChatEvent`]s
    /// would silently show neither ambient speech nor **its own outgoing tells**, which
    /// arrive here at chat type 4.
    ///
    /// Returns `None` for a `MagicEvent` that is none of the four.
    pub fn receive_magic(&mut self, event: &MagicEvent, range: Audible) -> Option<Received> {
        match event {
            MagicEvent::HearSpeech {
                words,
                speaker,
                speaker_id,
                chat_type,
            } => Some(self.hear_speech(words, speaker, *speaker_id, *chat_type, range)),
            MagicEvent::TextboxString { text, chat_type } => {
                // §3.7: `IsSquelched(0, "", type)` → dropped; else `text + "\n"` at type.
                if self.type_is_squelched(*chat_type) {
                    return Some(Received::Dropped(DropReason::Squelched));
                }
                let to = if *chat_type == SPEECH_DIRECT_SEND {
                    Destination::OwnTell
                } else {
                    Destination::Scroll {
                        chat_type: *chat_type,
                    }
                };
                let mut l = ChatLine::new(to);
                l.text = text.clone();
                let body = format!("{}\n", text.text());
                Some(l.scrolled(body, *chat_type))
            }
            MagicEvent::WeenieError { error } => Some(self.failure_event(*error, "")),
            MagicEvent::WeenieErrorWithString { error, text } => {
                Some(self.failure_event(*error, &text.text()))
            }
            _ => None,
        }
    }

    /// `0x02EB TransientString` (§3.7): the text at `0x1A`, window 0 — red, no
    /// timestamp, never logged. The handler appends no `\n`.
    pub fn receive_transient(&mut self, text: &PString) -> Received {
        let mut l = ChatLine::new(Destination::Scroll {
            chat_type: ERROR_CHAT_TYPE,
        });
        l.text = text.clone();
        let body = text.text().to_string();
        l.scrolled(body, ERROR_CHAT_TYPE)
    }

    /// `ClientUISystem::Handle_Item__UseDone`'s second half (`messages-inbound.md` §3.8.7,
    /// §3.10.2): a NON-ZERO `result` goes to the same `HandleFailureEvent` renderer as
    /// `0x028A`, with no string. `None` for `result == 0`, which prints nothing.
    pub fn receive_use_done(&self, result: u32) -> Option<Received> {
        (result != 0).then(|| self.failure_event(result, ""))
    }

    /// `0x00A0 ServerSaveFailed`'s second half (`messages-inbound.md` §3.8.6, item
    /// CT2): the case body hands `reason` to `HandleFailureEvent` with no string —
    /// **except** for the seven reasons it suppresses entirely
    /// ([`SAVE_FAILED_SUPPRESSED`]), whose text the server is expected to have sent
    /// itself (typically a `0x02EB TransientString`). `None` for those.
    pub fn receive_save_failed(&self, reason: u32) -> Option<Received> {
        (!SAVE_FAILED_SUPPRESSED.contains(&reason)).then(|| self.failure_event(reason, ""))
    }

    /// `HandleFailureEvent(code, string)` (§3.8) for `0x028A` / `0x028B`.
    fn failure_event(&self, code: u32, string: &str) -> Received {
        let mut lines = failure_text(code, string).into_iter();
        let Some((text, chat_type)) = lines.next() else {
            return Received::Silent { code };
        };
        let mut l = ChatLine::new(Destination::Failure { code });
        l.text = PString::new(string);
        l.also = lines.map(|(t, ty)| Scroll::server(t, ty)).collect();
        l.scrolled(text, chat_type)
    }

    /// §3.2, in the handler's order.
    fn hear_speech(
        &mut self,
        words: &PString,
        speaker: &PString,
        speaker_id: u32,
        chat_type: u32,
        range: Audible,
    ) -> Received {
        // 1. No player yet, or `id == 0` → dropped.
        if self.player_id == 0 || speaker_id == 0 {
            return Received::Dropped(DropReason::NoSpeaker);
        }
        let text = words.text();
        let mut l = ChatLine::new(Destination::Local { chat_type });
        l.speaker = speaker.clone();
        l.speaker_id = speaker_id;
        l.text = words.clone();
        // 2. The local player → the echo path, before `CanHear`.
        if speaker_id == self.player_id {
            return l.scrolled(format!("You say, \"{text}\"\n"), chat_type);
        }
        // 3. `CanHear(id, type)` (§3.11) false → dropped.
        match self.squelch.decide(speaker_id, chat_type, None, range) {
            Hearing::Heard => {}
            h => return Received::Dropped(drop_reason(h)),
        }
        // 4. The name decorations, then §3.2.1's species gibberish: the whole line
        // replaced, rendered `%s %s\n` (name, sentence) — emote-shaped, no tag.
        let (name, dec) = decorate(&speaker.text());
        if let Some(sentence) = gibberish(dec, self.listener) {
            return l.scrolled(format!("{name} {sentence}\n"), chat_type);
        }
        // 5. The tag for a player id, the bare name for an NPC.
        l.scrolled(
            format!("{} says, \"{text}\"\n", speaker_text(speaker_id, &name)),
            chat_type,
        )
    }

    /// §3.4: `HearEmote`, with `HearSoulEmote`'s `^` prefix already applied by the
    /// caller when `soul`.
    fn emote_line(
        &mut self,
        sender_id: u32,
        sender_name: &PString,
        text: &PString,
        soul: bool,
        range: Audible,
    ) -> Received {
        // `CanHear(id, 0xC)` — the chat type is the message's, not a field of it.
        match self.squelch.decide(sender_id, EMOTE_CHAT_TYPE, None, range) {
            Hearing::Heard => {}
            h => return Received::Dropped(drop_reason(h)),
        }
        let raw = sender_name.text();
        let decorated = if soul {
            format!("^{raw}")
        } else {
            raw.to_string()
        };
        let (name, dec) = decorate(&decorated);
        // §3.2.1: `HearEmote` applies the same predicate and lists to its text.
        let said = text.text();
        let body = gibberish(dec, self.listener).unwrap_or(&said);
        // `NAME` + `" "` + `TEXT` + `"\n"` — the space is omitted when the text starts
        // with `'` (so `*'s hat*`-style possessives read `Name's hat`). No tag.
        let space = if body.starts_with('\'') { "" } else { " " };
        let mut l = ChatLine::new(Destination::Emote { soul });
        l.speaker = sender_name.clone();
        l.speaker_id = sender_id;
        l.text = text.clone();
        l.scrolled(format!("{name}{space}{body}\n"), EMOTE_CHAT_TYPE)
    }

    /// **Answer a tell.** The whole first-light callback in one call: the `0x02BD` you
    /// just received, and the text to send back.
    ///
    /// Goes out as `0x005D TalkDirectByName` — by *name*, because that is what the
    /// recipient's own client will resolve, and because `/reply`'s by-id `0x0032` needs
    /// an object id that goes stale the moment they log out. The name is recorded as
    /// the last tellee, so a follow-up `/retell` re-uses it.
    ///
    /// Returns `None` for anything that is not a tell.
    pub fn answer_tell(&mut self, event: &ChatEvent, reply: &str) -> Option<ActionPayload> {
        let ChatEvent::HearDirectSpeech { speaker_name, .. } = event else {
            return None;
        };
        let name = speaker_name.text().into_owned();
        self.last_tellee = Some(PString::new(&name));
        Some(send::tell_by_name(&name, reply))
    }

    /// `/reply` — answer whoever last told you, **by object id** on `0x0032`, which is
    /// the path the retail client's `/reply` takes.
    pub fn reply(&mut self, message: &str) -> Option<ActionPayload> {
        let (name, id) = self.last_teller.clone()?;
        self.last_tellee = Some(name);
        Some(send::tell_by_id(ac_types::ObjectId(id), message))
    }

    /// `/tell <name>, <message>`, recording the name for `/retell`.
    pub fn tell(&mut self, argument: &str) -> Result<ActionPayload, send::Refused> {
        let (name, payload) = send::do_tell(argument)?;
        self.last_tellee = Some(PString::new(&name));
        Ok(payload)
    }

    /// `/retell` — the same message to the last name you told.
    pub fn retell(&self, message: &str) -> Option<ActionPayload> {
        let name = self.last_tellee.as_ref()?.text();
        Some(send::tell_by_name(&name, message))
    }
}

/// `RemoveTextBetween(iter, open, close)` (§1.9), looped over the whole text: from the
/// current position find `open`, step past it, find `close`; the substring between is
/// offered to `pose`; **only if it returns true** is the bracketed text (brackets
/// included) deleted and the walk stepped back one. Returns the text after every
/// removal and the phrases `pose` accepted, in order.
pub fn remove_text_between(
    text: &str,
    open: char,
    close: char,
    mut pose: impl FnMut(&str) -> bool,
) -> (String, Vec<String>) {
    let mut chars: Vec<char> = text.chars().collect();
    let mut accepted = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let Some(o) = chars[i..].iter().position(|&c| c == open) else {
            break;
        };
        let start = i + o;
        let Some(c) = chars[start + 1..].iter().position(|&c| c == close) else {
            break;
        };
        let end = start + 1 + c;
        let phrase: String = chars[start + 1..end].iter().collect();
        if pose(&phrase) {
            accepted.push(phrase);
            chars.drain(start..=end);
            i = start.saturating_sub(1);
        } else {
            i = end + 1;
        }
    }
    (chars.into_iter().collect(), accepted)
}

/// `IsMessageSafe(text)` (§1.11 step 3, §3.9 step 1): false if the lower-cased text
/// contains `<tell:` — a spoofed name tag.
pub fn is_message_safe(text: &str) -> bool {
    !text.to_ascii_lowercase().contains("<tell:")
}

/// `ChatRoomTracker::GetChatFormat(roomId, sender, text)` → the display text and its
/// log type (§3.9 step 3): `[%ws] <Tell:IIDString:0:%ws>%ws<\Tell> says, "%ws"` at the
/// room's type — Allegiance `0x12`, General `0x1B`, Trade `0x1C`, LFG `0x1D`, Roleplay
/// `0x1E`, Olthoi `0x12`, the four Society rooms `0x20`; an id matching no field →
/// `None` (nothing shown). The room display names are §1.11's ten literals.
pub fn turbine_room_line(
    tracker: &ChatRoomTracker,
    room_id: u32,
    sender: &str,
    text: &str,
) -> Option<Scroll> {
    if room_id == 0 {
        return None;
    }
    let rooms: [(&str, u32, u32); 10] = [
        ("Allegiance", tracker.allegiance(), 0x12),
        ("General", tracker.slot("general").unwrap_or(0), 0x1B),
        ("Trade", tracker.slot("trade").unwrap_or(0), 0x1C),
        ("LFG", tracker.slot("lfg").unwrap_or(0), 0x1D),
        ("Roleplay", tracker.slot("roleplay").unwrap_or(0), 0x1E),
        ("Olthoi", tracker.olthoi(), 0x12),
        ("Society", tracker.society(), 0x20),
        (
            "Celestial Hand",
            tracker.slot("society_celhan").unwrap_or(0),
            0x20,
        ),
        (
            "Eldrytch Web",
            tracker.slot("society_eldweb").unwrap_or(0),
            0x20,
        ),
        (
            "Radiant Blood",
            tracker.slot("society_radblo").unwrap_or(0),
            0x20,
        ),
    ];
    let (name, _, chat_type) = rooms.iter().find(|(_, id, _)| *id == room_id)?;
    Some(Scroll::server(
        format!("[{name}] {} says, \"{text}\"", tell_tag(0, sender)),
        *chat_type,
    ))
}

/// `ConvertSQToPString(info)` (§2.5): `Name: <name>` + `All message types` when every
/// one of the 128 bits is set, else the comma-joined `LogTextTypeToString` names of the
/// set LEGAL bits (the 14 of `messages-outbound.md` §3.12.6). The ` (account) ` suffix
/// marks a character whose account is also squelched — its source is the account
/// table, keyed by account name, which a character entry does not carry; it is
/// printed when the account table is non-empty and holds the character's name.
pub fn squelch_info_text(db: &SquelchDb, info: &SquelchInfo) -> String {
    let name = info.name.text();
    let account = db.has_account(name.as_bytes());
    let types = if info.squelch_msgs.bit_count() >= 128 {
        "All message types".to_string()
    } else {
        crate::vocab::SQUELCHABLE
            .iter()
            .filter(|t| info.squelch_msgs.bit(**t))
            .filter_map(|t| crate::vocab::chat_type_name(*t))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "Name: {name}{}{types}",
        if account { " (account) " } else { "" }
    )
}

/// `gmCCommunicationSystem::DoSquelchQuery` — `@squelch` with no argument (§2.5).
pub fn squelch_query_text(db: &SquelchDb) -> String {
    let mut out = String::from(
        "(account) denotes a character whose account has also been squelched.\nFormat: Name : List of squelched message types.\n--------\n",
    );
    if db.characters.is_empty() {
        out.push_str("none\n");
    } else {
        for (_, info) in &db.characters {
            out.push_str("  ");
            out.push_str(&squelch_info_text(db, info));
            out.push('\n');
        }
    }
    out
}

/// `DoGlobalSquelchQuery` — `@filter` with no argument (§2.5): the global `SquelchInfo`
/// rendered the same way, or `none`.
pub fn global_squelch_query_text(db: &SquelchDb) -> String {
    let body = if db.global.squelch_msgs.bit_count() == 0 {
        "none".to_string()
    } else {
        squelch_info_text(db, &db.global)
    };
    format!(
        "The following types of messages are currently being filtered globally:\n{body}\n(For a list of filter options, type @help filter)\n"
    )
}

fn drop_reason(h: Hearing) -> DropReason {
    match h {
        Hearing::Squelched => DropReason::Squelched,
        Hearing::OutOfRange => DropReason::OutOfRange,
        Hearing::Heard => unreachable!("only called on a non-Heard verdict"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::chatevents::{SquelchInfo, VLong};

    const ME: u32 = 0x5000_0001;
    const THEM: u32 = 0x5000_0002;

    fn tell_from(name: &str, text: &str) -> ChatEvent {
        ChatEvent::HearDirectSpeech {
            message: PString::new(text),
            speaker_name: PString::new(name),
            speaker_id: THEM,
            target_id: ME,
            chat_type: 3,
            unknown: 0,
        }
    }
    fn line(r: Received) -> ChatLine {
        match r {
            Received::Line(l) => *l,
            other => panic!("expected a line, got {other:?}"),
        }
    }
    fn scroll(l: &ChatLine) -> (&str, u32) {
        let s = l.scroll.as_ref().expect("a scrolled line");
        (s.text.as_str(), s.chat_type)
    }

    /// **The first-light callback**, end to end: a tell arrives, the model routes it,
    /// and the answer goes back out as `0x005D` naming the speaker.
    #[test]
    fn a_tell_is_received_and_answered() {
        let mut m = ChatModel::new(ME);
        let event = tell_from("Frelorn", "hello?");
        let l = line(m.receive(&event, Audible::InRange));
        assert_eq!(l.to, Destination::Tell);
        assert_eq!(l.speaker.text(), "Frelorn");
        assert_eq!(l.text.text(), "hello?");
        // §3.5 step 3's sentence, the player id tagged, at the wire's type.
        assert_eq!(
            scroll(&l),
            (
                "<Tell:IIDString:1342177282:Frelorn>Frelorn<\\Tell> tells you, \"hello?\"\n",
                3
            )
        );
        assert_eq!(
            m.last_teller().map(|(n, i)| (n.text().into_owned(), *i)),
            Some(("Frelorn".to_string(), THEM))
        );

        let out = m.answer_tell(&event, "hi there").expect("an answer");
        assert_eq!(
            out,
            ActionPayload::TalkDirectByName {
                message: PString::new("hi there"),
                target: PString::new("Frelorn"),
            }
        );
        assert_eq!(
            m.last_tellee().map(|n| n.text().into_owned()).as_deref(),
            Some("Frelorn")
        );
        // And `/retell` now goes to the same name.
        assert_eq!(
            m.retell("again"),
            Some(send::tell_by_name("Frelorn", "again"))
        );
    }

    /// §3.13.3's finding: **your own tell comes back as `0xF7E0` at chat type 4**, not
    /// as `0x02BD`. A client that routes only `ChatEvent`s shows it nowhere.
    #[test]
    fn your_own_tell_comes_back_on_the_textbox_line() {
        let mut m = ChatModel::new(ME);
        let own = MagicEvent::TextboxString {
            text: PString::new("You tell Frelorn, \"hi there\""),
            chat_type: SPEECH_DIRECT_SEND,
        };
        let l = line(m.receive_magic(&own, Audible::InRange).expect("routed"));
        assert_eq!(l.to, Destination::OwnTell);
        assert_eq!(scroll(&l), ("You tell Frelorn, \"hi there\"\n", 4));

        let other = MagicEvent::TextboxString {
            text: PString::new("You are now level 12"),
            chat_type: 0x0D,
        };
        let l = line(m.receive_magic(&other, Audible::InRange).expect("routed"));
        assert_eq!(l.to, Destination::Scroll { chat_type: 0x0D });

        // A refusal is `HandleFailureEvent`'s: code 29 is its own case (§3.8, A·R229);
        // 1026 is the fizzle, its case pushing type 7 (§3.8, A·R233).
        let l = line(
            m.receive_magic(&MagicEvent::WeenieError { error: 29 }, Audible::InRange)
                .expect("routed"),
        );
        assert_eq!(scroll(&l), ("You're too busy!", ERROR_CHAT_TYPE));
        let l = line(
            m.receive_magic(&MagicEvent::WeenieError { error: 1026 }, Audible::InRange)
                .expect("routed"),
        );
        assert_eq!(scroll(&l), ("Your spell fizzled.\n", 7));
    }

    /// `/reply` goes out **by object id** on `0x0032`, not by name.
    #[test]
    fn reply_uses_the_by_id_sender() {
        let mut m = ChatModel::new(ME);
        assert!(m.reply("nobody has told me anything").is_none());
        m.receive(&tell_from("Frelorn", "hi"), Audible::InRange);
        assert_eq!(
            m.reply("hello"),
            Some(send::tell_by_id(ac_types::ObjectId(THEM), "hello"))
        );
    }

    /// §3.13.2: a soul emote naming you is dropped **before** anything else, and one
    /// naming someone else routes to the emote destination with its marker.
    #[test]
    fn your_own_soul_emote_is_dropped() {
        let mut m = ChatModel::new(ME);
        let mine = ChatEvent::HearSoulEmote {
            sender_id: ME,
            sender_name: PString::new("Me"),
            text: PString::new("nods"),
        };
        assert_eq!(
            m.receive(&mine, Audible::InRange),
            Received::Dropped(DropReason::OwnSoulEmote)
        );
        let theirs = ChatEvent::HearSoulEmote {
            sender_id: THEM,
            sender_name: PString::new("^Frelorn"),
            text: PString::new("nods"),
        };
        let l = line(m.receive(&theirs, Audible::InRange));
        assert_eq!(l.to, Destination::Emote { soul: true });
        assert_eq!(
            l.speaker.text(),
            "^Frelorn",
            "the decoration is on the wire and is kept on the routed line"
        );
        // §3.4: `"^"` + name, then the decoration is stripped for the sentence.
        assert_eq!(scroll(&l), ("Frelorn nods\n", EMOTE_CHAT_TYPE));
    }

    /// The emote handler's filter is `CanHear(sender_id, 0x0C)` — the chat type belongs
    /// to the *message*, and `0x01E0` carries none.
    #[test]
    fn an_emote_is_filtered_at_chat_type_twelve() {
        let mut m = ChatModel::new(ME);
        let mut db = SquelchDb::default();
        db.characters.push((
            THEM,
            SquelchInfo {
                squelch_msgs: VLong {
                    words: vec![1 << EMOTE_CHAT_TYPE],
                },
                name: PString::new("Pest"),
                is_zone: 0,
            },
        ));
        m.receive(&ChatEvent::SetSquelchDb(Box::new(db)), Audible::InRange);
        let e = ChatEvent::HearEmote {
            sender_id: THEM,
            sender_name: PString::new("Pest"),
            text: PString::new("waves"),
        };
        assert_eq!(
            m.receive(&e, Audible::InRange),
            Received::Dropped(DropReason::Squelched)
        );
    }

    /// §3.13.5's third gate, and the reason it is separate: a message the server sent
    /// and the client did not render is not the same as one that was muted.
    #[test]
    fn the_radar_cut_drops_ambient_speech() {
        let mut m = ChatModel::new(ME);
        let speech = MagicEvent::HearSpeech {
            words: PString::new("far away"),
            speaker: PString::new("Someone"),
            speaker_id: THEM,
            chat_type: 0x02,
        };
        assert_eq!(
            m.receive_magic(&speech, Audible::OutOfRange),
            Some(Received::Dropped(DropReason::OutOfRange))
        );
        let l = line(m.receive_magic(&speech, Audible::InRange).expect("routed"));
        assert_eq!(
            scroll(&l),
            (
                "<Tell:IIDString:1342177282:Someone>Someone<\\Tell> says, \"far away\"\n",
                2
            )
        );
        // An NPC id gets the bare name; the local player the echo, before `CanHear`.
        let npc = MagicEvent::HearSpeech {
            words: PString::new("Welcome"),
            speaker: PString::new("Town Crier"),
            speaker_id: 0x8000_0001,
            chat_type: 0x02,
        };
        let l = line(m.receive_magic(&npc, Audible::InRange).expect("routed"));
        assert_eq!(scroll(&l), ("Town Crier says, \"Welcome\"\n", 2));
        let mine = MagicEvent::HearSpeech {
            words: PString::new("hi"),
            speaker: PString::new("Me"),
            speaker_id: ME,
            chat_type: 0x02,
        };
        let l = line(m.receive_magic(&mine, Audible::OutOfRange).expect("routed"));
        assert_eq!(scroll(&l), ("You say, \"hi\"\n", 2));
    }

    /// §3.13.4: an empty sender name is your own echo, and the channel id rides along
    /// so a renderer can resolve — or fail to resolve — its name.
    #[test]
    fn an_empty_sender_name_is_your_own_broadcast() {
        let mut m = ChatModel::new(ME);
        let echo = ChatEvent::ChannelBroadcast {
            channel: 0x0000_0800,
            sender_name: PString::default(),
            message: PString::new("on my way"),
        };
        let l = line(m.receive(&echo, Audible::InRange));
        assert_eq!(
            l.to,
            Destination::Channel {
                channel: 0x0000_0800,
                echo: true
            }
        );
        assert_eq!(scroll(&l), ("[Fellowship] You say, \"on my way\"\n", 0x13));
        let theirs = ChatEvent::ChannelBroadcast {
            channel: 0x0000_0800,
            sender_name: PString::new("Frelorn"),
            message: PString::new("ok"),
        };
        let l = line(m.receive(&theirs, Audible::InRange));
        assert_eq!(
            l.to,
            Destination::Channel {
                channel: 0x0000_0800,
                echo: false
            }
        );
        assert_eq!(
            scroll(&l),
            (
                "[Fellowship] <Tell:IIDString:0:Frelorn>Frelorn<\\Tell> says, \"ok\"\n",
                0x13
            )
        );
    }

    /// The two list answers are the same wire shape and must not become the same line.
    #[test]
    fn the_two_list_answers_route_to_different_headings() {
        let mut m = ChatModel::new(ME);
        let entries = vec![PString::new("Frelorn")];
        let a = line(m.receive(&ChatEvent::ChannelList(entries.clone()), Audible::InRange));
        let b = line(m.receive(&ChatEvent::ChannelIndex(entries), Audible::InRange));
        assert_eq!(
            a.to,
            Destination::List(ListKind::ListeningCharacters),
            "0x0148 lists who is listening"
        );
        assert_eq!(
            b.to,
            Destination::List(ListKind::AvailableChannels),
            "0x0149 lists which channels exist"
        );
        assert_ne!(
            ListKind::ListeningCharacters.heading(),
            ListKind::AvailableChannels.heading()
        );
    }

    /// The rooms land whole and replace; a zero slot is "no such room for you", not
    /// "not told yet".
    #[test]
    fn the_room_tracker_replaces_and_zero_means_no_room() {
        let mut m = ChatModel::new(ME);
        assert!(m.rooms().is_none());
        let t = ChatRoomTracker {
            rooms: [0, 0x0F65, 0x0F66, 0x0F67, 0x0F68, 0, 0, 0, 0, 0],
        };
        m.receive(&ChatEvent::RecvChatRoomTracker(t), Audible::InRange);
        assert_eq!(m.rooms().map(|r| r.allegiance()), Some(0));
        assert_eq!(m.rooms().map(|r| r.slot("general")), Some(Some(0x0F65)));
    }

    #[test]
    fn a_pop_up_is_its_own_destination() {
        let mut m = ChatModel::new(ME);
        let l = line(m.receive(
            &ChatEvent::PopUpString {
                text: PString::new("Welcome!\n"),
            },
            Audible::InRange,
        ));
        assert_eq!(l.to, Destination::PopUp);
    }

    #[test]
    fn answer_tell_refuses_anything_that_is_not_a_tell() {
        let mut m = ChatModel::new(ME);
        assert!(m
            .answer_tell(
                &ChatEvent::PopUpString {
                    text: PString::default()
                },
                "hi"
            )
            .is_none());
    }
}

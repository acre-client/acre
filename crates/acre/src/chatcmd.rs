//! The chat command layer's data — `ui/chat.md` §1.2–§1.5, §1.7 and §2: the entry's
//! history, the space-key replacement, `OnChatCommand`'s prefix switch, `DoCommand`'s word
//! split and the closed command table (116 rows + the 15 Turbine rows).
//!
//! Device-free and session-free: what a command DOES is `play::chat`'s (`impl App`), keyed
//! by [`Handler`]; what a row IS — its name, its handler, its help — is here, read row for
//! row out of §2.1 / §2.2. The help texts are [`crate::chathelp`]'s.

use crate::chathelp::HelpKind;

/// The entry's `max_chars` (§1.1).
pub const ENTRY_MAX_CHARS: usize = 255;
/// The history is 100 deep (§1.2).
pub const HISTORY_DEPTH: usize = 100;

/// `ChatInterface::m_InputHistory` + `m_LastInputHistoryPos` (§1.2): `pos == None` is
/// retail's `-1`, "not browsing".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputHistory {
    pub entries: Vec<String>,
    pub pos: Option<usize>,
}

/// What a history step does to the entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryEdit {
    /// Nothing changes.
    Keep,
    /// The entry is set to this text, cursor at its end.
    Set(String),
    /// The entry is cleared.
    Clear,
}

impl InputHistory {
    /// `CursorPreviousLine` (up): browsing and at 0 → nothing; browsing → `pos − 1`; not
    /// browsing → the last entry (nothing when empty).
    pub fn up(&mut self) -> HistoryEdit {
        let count = self.entries.len();
        match self.pos {
            Some(p) if p < count => {
                if p == 0 {
                    return HistoryEdit::Keep;
                }
                self.pos = Some(p - 1);
            }
            _ => {
                if count == 0 {
                    return HistoryEdit::Keep;
                }
                self.pos = Some(count - 1);
            }
        }
        HistoryEdit::Set(self.entries[self.pos.expect("set above")].clone())
    }

    /// `CursorNextLine` (down): not browsing → a non-empty entry is cleared (the draft
    /// discarded), nothing else; else `pos + 1`, past the end → cleared and `pos = -1`.
    pub fn down(&mut self, entry_non_empty: bool) -> HistoryEdit {
        match self.pos {
            None => {
                if entry_non_empty {
                    HistoryEdit::Clear
                } else {
                    HistoryEdit::Keep
                }
            }
            Some(p) => {
                let next = p + 1;
                if next >= self.entries.len() {
                    self.pos = None;
                    HistoryEdit::Clear
                } else {
                    self.pos = Some(next);
                    HistoryEdit::Set(self.entries[next].clone())
                }
            }
        }
    }

    /// A submit (§1.4): append the text, drop index 0 while `count > 100`, `pos = -1`. An
    /// empty submit is not appended (the caller never gets here with one).
    pub fn push(&mut self, text: &str) {
        self.entries.push(text.to_string());
        while self.entries.len() > HISTORY_DEPTH {
            self.entries.remove(0);
        }
        self.pos = None;
    }
}

/// §1.3 `HandleTextReplacements`, on a SPACE typed into the entry: the entry text with
/// leading whitespace trimmed must start with `/` or `@`, and the rest is compared
/// case-insensitively against `r ` / `rp ` / `reply ` (the last teller), `mr ` (the last
/// monarch speaker) or `pr ` (the last patron speaker) — each only when that name is
/// non-empty. A match replaces the whole entry with `@tell <name>,` (no trailing space).
pub fn text_replacement(
    entry: &str,
    teller: Option<&str>,
    monarch: Option<&str>,
    patron: Option<&str>,
) -> Option<String> {
    let t = entry.trim_start();
    let rest = t.strip_prefix('/').or_else(|| t.strip_prefix('@'))?;
    let lower = rest.to_ascii_lowercase();
    let hit = |names: &[&str], who: Option<&str>| -> Option<String> {
        let who = who.filter(|n| !n.is_empty())?;
        names
            .iter()
            .any(|n| lower == *n)
            .then(|| format!("@tell {who},"))
    };
    hit(&["r ", "rp ", "reply "], teller)
        .or_else(|| hit(&["mr "], monarch))
        .or_else(|| hit(&["pr "], patron))
}

/// §1.5 step 3: what the first character makes of the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// `/…` (the `/` overwritten with `@`), `@…`, or `;`/`:` → `@emote <rest>`: goes to
    /// `DoCommand` with this exact text as `m_strLastCommandLine`.
    Command(String),
    /// Anything else: plain text, by window and talk focus (step 4).
    Plain(String),
}

/// §1.5 steps 2–3 over the trimmed text.
pub fn prefix_switch(text: &str) -> Line {
    let t = text.trim();
    let mut chars = t.chars();
    match chars.next() {
        Some('/') => Line::Command(format!("@{}", chars.as_str())),
        Some('@') => Line::Command(t.to_string()),
        // `;waves` becomes `@emote  waves`: the prefix character is overwritten with a
        // space and the literal `@emote` is prepended.
        Some(':') | Some(';') => Line::Command(format!("@emote {}", chars.as_str())),
        _ => Line::Plain(t.to_string()),
    }
}

/// `PSUtils::FindAllWords(line, " \t")` (§1.7 step 1).
pub fn find_all_words(line: &str) -> Vec<String> {
    line.split([' ', '\t'])
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// `JoinArgs(argv)`: the words re-joined with single spaces (§1.7 step 4).
pub fn join_args(argv: &[String]) -> String {
    argv.join(" ")
}

/// `JoinArgsAsName` (`ui/chat.md` §2.10): `JoinArgs`, trimmed of whitespace at both ends,
/// then every LEADING `+` dropped; no quoting (a `"` is an ordinary character).
pub fn join_args_as_name(argv: &[String]) -> String {
    join_args(argv).trim().trim_start_matches('+').to_string()
}

/// C `strtol(text, nullptr, 0)` (`ui/chat.md` §2.11's officer level, A·R379): leading white
/// space, an optional sign, then base 0 — `0x` / `0X` hex, a leading `0` octal, else decimal —
/// read up to the first character that is not a digit of the base; no digits at all = 0. The
/// value saturates at the 32-bit `long`'s bounds, as the CRT's does.
pub fn strtol_base0(text: &str) -> i32 {
    let s = text.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let b = s.as_bytes();
    let (radix, digits) = if b.len() >= 2
        && b[0] == b'0'
        && (b[1] | 0x20) == b'x'
        && b.get(2).is_some_and(|c| c.is_ascii_hexdigit())
    {
        (16, &s[2..])
    } else if b.first() == Some(&b'0') {
        (8, s)
    } else {
        (10, s)
    };
    let mut v: i64 = 0;
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else { break };
        v = (v * i64::from(radix) + i64::from(d)).min(i64::from(i32::MAX) + 1);
    }
    let v = if neg { -v } else { v };
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// C `atoi(text)` (`ui/chat.md` §2.11's `@render` value, A·R480): MSVCR70's `atoi` is one
/// jump into its `atol` — leading white space (the C space class), one optional `-` / `+`,
/// decimal digits up to the first non-digit; no digits = 0; the sum **wraps modulo 2^32**
/// (no overflow test — unlike [`strtol_base0`], which saturates), so `4294967301` reads 5.
pub fn atoi(text: &str) -> i32 {
    let s = text.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    // §2.11 (A·R480, item UIRES1): MSVCR70's `atol` — `n = n·10 + d` in 32 bits with NO
    // overflow test (the sum wraps modulo 2^32), then `neg` on `-`; no `0x` / octal prefix.
    let mut v: u32 = 0;
    for c in s.chars() {
        let Some(d) = c.to_digit(10) else { break };
        v = v.wrapping_mul(10).wrapping_add(d);
    }
    (if neg { v.wrapping_neg() } else { v }) as i32
}

/// §1.7 step 1's split of `m_strLastCommandLine`: the command word from index 1 (the `@`
/// dropped) with one trailing `,` trimmed, and `argv`. `None` for an empty line.
pub fn split_command(line: &str) -> Option<(String, Vec<String>)> {
    let mut words = find_all_words(line);
    if words.is_empty() {
        return None;
    }
    let first = words.remove(0);
    let word: String = first.chars().skip(1).collect();
    let word = word.strip_suffix(',').map_or(word.clone(), str::to_string);
    Some((word, words))
}

/// The handler a row carries (`Do*`), by what it does — the bodies are `play::chat`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handler {
    Help,
    Allegiance,
    AllegianceBroadcast,
    AllegianceHometown,
    Motd,
    Speaker,
    StupidChannelHack,
    JoinChat,
    LeaveChat,
    ChatToggle,
    NoTell,
    Reply,
    ReTell,
    Say,
    Tell,
    Afk,
    Consent,
    Corpse,
    Die,
    Lifestone,
    Marketplace,
    Permit,
    PkArena,
    PklArena,
    Emote,
    EmoteList,
    FillComponents,
    LoadFile,
    Friends,
    FriendsAdd,
    FriendsRemove,
    House,
    HouseAvailableList,
    HouseRecall,
    MansionRecall,
    Squelch,
    UnSquelch,
    MessageTypes,
    Age,
    Birth,
    Day,
    Endurance,
    FrameRate,
    Loc,
    PkLite,
    RenderOption,
    Version,
    SaveUi,
    LoadUi,
    SaveAutoUi,
    LoadAutoUi,
    LockUi,
    Clear,
    Filter,
    UnFilter,
    SetOutput,
    Title,
    ChannelIndex,
    ChannelList,
    ChannelOn,
    ChannelOff,
    /// §2.2's seven, by `ChatTypeEnum` room (1 Allegiance … 10 Olthoi).
    TurbineChat(u32),
}

/// One `CmdHashData` (§2): `name`, `func` (`None` = the help-only rows, which fall
/// through `DoCommand`'s unknown-command path), `help` (`None` = `@help name` says
/// `Unknown command`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub name: &'static str,
    pub func: Option<Handler>,
    pub help: Option<HelpKind>,
}

const fn row(name: &'static str, func: Option<Handler>, help: Option<HelpKind>) -> Row {
    Row { name, func, help }
}

/// §2.1 `InitializeCommands` — 116 rows, in order.
pub const INITIALIZE_COMMANDS: [Row; 116] = {
    use Handler as H;
    use HelpKind as K;
    [
        row("?", Some(H::Help), None),
        row("help", Some(H::Help), None),
        row("commands", None, Some(K::AllGroup)),
        row("allegiances", None, Some(K::AllegiancesGroup)),
        row("allegiance", Some(H::Allegiance), Some(K::Allegiance)),
        row("all", Some(H::Allegiance), Some(K::Allegiance)),
        row("ab", Some(H::AllegianceBroadcast), Some(K::Allegiance)),
        row("alh", Some(H::AllegianceHometown), Some(K::Allegiance)),
        row("ah", Some(H::AllegianceHometown), Some(K::Allegiance)),
        row("motd", Some(H::Motd), Some(K::Motd)),
        row("speaker", Some(H::Speaker), Some(K::Speaker)),
        row("channels", None, Some(K::ChannelsGroup)),
        row("a", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row(
            "co-vassals",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row(
            "covassals",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row(
            "covassal",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row("c", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row(
            "fellowship",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row(
            "fellows",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row(
            "fellow",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row("f", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row(
            "group",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row("g", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row(
            "party",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row(
            "monarch",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row("m", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row(
            "patron",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row("p", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row(
            "vassals",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row(
            "vassal",
            Some(H::StupidChannelHack),
            Some(K::StupidChannelHack),
        ),
        row("v", Some(H::StupidChannelHack), Some(K::StupidChannelHack)),
        row("join", Some(H::JoinChat), Some(K::JoinChat)),
        row("leave", Some(H::LeaveChat), Some(K::LeaveChat)),
        row("chatting", None, Some(K::ChattingGroup)),
        row("chat", Some(H::ChatToggle), Some(K::ChatToggle)),
        row("notell", Some(H::NoTell), Some(K::NoTell)),
        row("reply", Some(H::Reply), Some(K::Reply)),
        row("r", Some(H::Reply), Some(K::Reply)),
        row("rp", Some(H::Reply), Some(K::Reply)),
        row("mr", None, Some(K::Reply)),
        row("pr", None, Some(K::Reply)),
        row("retell", Some(H::ReTell), Some(K::ReTell)),
        row("rt", Some(H::ReTell), Some(K::ReTell)),
        row("say", Some(H::Say), Some(K::Say)),
        row("s", Some(H::Say), Some(K::Say)),
        row("tell", Some(H::Tell), Some(K::Tell)),
        row("t", Some(H::Tell), Some(K::Tell)),
        row("send", Some(H::Tell), Some(K::Tell)),
        row("whisper", Some(H::Tell), Some(K::Tell)),
        row("w", Some(H::Tell), Some(K::Tell)),
        row("afk", Some(H::Afk), Some(K::Afk)),
        row("death", None, Some(K::DeathGroup)),
        row("consent", Some(H::Consent), Some(K::Consent)),
        row("corpse", Some(H::Corpse), Some(K::Corpse)),
        row("cor", Some(H::Corpse), Some(K::Corpse)),
        row("die", Some(H::Die), Some(K::Die)),
        row("lifestone", Some(H::Lifestone), Some(K::Lifestone)),
        row("lif", Some(H::Lifestone), Some(K::Lifestone)),
        row("ls", Some(H::Lifestone), Some(K::Lifestone)),
        row("marketplace", Some(H::Marketplace), Some(K::Marketplace)),
        row("mar", Some(H::Marketplace), Some(K::Marketplace)),
        row("mp", Some(H::Marketplace), Some(K::Marketplace)),
        row("permit", Some(H::Permit), Some(K::Permit)),
        row("pkarena", Some(H::PkArena), Some(K::PkArena)),
        row("pka", Some(H::PkArena), Some(K::PkArena)),
        row("pklarena", Some(H::PklArena), Some(K::PklArena)),
        row("pla", Some(H::PklArena), Some(K::PklArena)),
        row("e", Some(H::Emote), Some(K::Emote)),
        row("em", Some(H::Emote), Some(K::Emote)),
        row("emote", Some(H::Emote), Some(K::Emote)),
        row("me", Some(H::Emote), Some(K::Emote)),
        row("emotes", Some(H::EmoteList), Some(K::EmoteList)),
        row(
            "fillcomps",
            Some(H::FillComponents),
            Some(K::FillComponents),
        ),
        row("loadfile", Some(H::LoadFile), Some(K::LoadFile)),
        row("friends", Some(H::Friends), Some(K::Friends)),
        row("friends_add", Some(H::FriendsAdd), Some(K::Friends)),
        row("friends_remove", Some(H::FriendsRemove), Some(K::Friends)),
        row("house", Some(H::House), Some(K::House)),
        row("hou", Some(H::House), Some(K::House)),
        row(
            "hslist",
            Some(H::HouseAvailableList),
            Some(K::HouseAvailableList),
        ),
        row("hor", Some(H::HouseRecall), Some(K::House)),
        row("hr", Some(H::HouseRecall), Some(K::House)),
        row("hom", Some(H::MansionRecall), Some(K::House)),
        row("hoa", Some(H::MansionRecall), Some(K::House)),
        row("squelch", Some(H::Squelch), Some(K::Squelch)),
        row("unsquelch", Some(H::UnSquelch), Some(K::Squelch)),
        row("messagetypes", Some(H::MessageTypes), Some(K::MessageTypes)),
        row(
            "message_types",
            Some(H::MessageTypes),
            Some(K::MessageTypes),
        ),
        row("msgtypes", Some(H::MessageTypes), Some(K::MessageTypes)),
        row("msg_types", Some(H::MessageTypes), Some(K::MessageTypes)),
        row("status", None, Some(K::StatusGroup)),
        row("age", Some(H::Age), Some(K::Age)),
        row("birth", Some(H::Birth), Some(K::Birth)),
        row("day", Some(H::Day), Some(K::Day)),
        row("endurance", Some(H::Endurance), Some(K::Endurance)),
        row("framerate", Some(H::FrameRate), Some(K::FrameRate)),
        row("loc", Some(H::Loc), Some(K::Loc)),
        row("pklite", Some(H::PkLite), Some(K::PkLite)),
        row("pkl", Some(H::PkLite), Some(K::PkLite)),
        row("render", Some(H::RenderOption), None),
        row("version", Some(H::Version), Some(K::Version)),
        row("saveui", Some(H::SaveUi), Some(K::SaveUi)),
        row("loadui", Some(H::LoadUi), Some(K::LoadUi)),
        row("saveautoui", Some(H::SaveAutoUi), Some(K::SaveAutoUi)),
        row("loadautoui", Some(H::LoadAutoUi), Some(K::LoadAutoUi)),
        row("lockui", Some(H::LockUi), Some(K::LockUi)),
        row("text", None, Some(K::TextGroup)),
        row("clear", Some(H::Clear), Some(K::Clear)),
        row("filter", Some(H::Filter), Some(K::Filter)),
        row("unfilter", Some(H::UnFilter), Some(K::UnFilter)),
        row("log", Some(H::SetOutput), Some(K::SetOutput)),
        row("title", Some(H::Title), Some(K::Title)),
        row("index", Some(H::ChannelIndex), None),
        row("clist", Some(H::ChannelList), None),
        row("on", Some(H::ChannelOn), None),
        row("off", Some(H::ChannelOff), None),
    ]
};

/// §2.2 `StartupTurbineChatSystem` — after `remove("a")`, these 15 in order.
pub const TURBINE_ROWS: [Row; 15] = {
    use Handler as H;
    use HelpKind as K;
    [
        row("a", Some(H::TurbineChat(1)), Some(K::TurbineAllegiance)),
        row("guild", Some(H::TurbineChat(1)), Some(K::TurbineAllegiance)),
        row("gu", Some(H::TurbineChat(1)), Some(K::TurbineAllegiance)),
        row("general", Some(H::TurbineChat(2)), Some(K::TurbineGeneral)),
        row("cg", Some(H::TurbineChat(2)), Some(K::TurbineGeneral)),
        row("trade", Some(H::TurbineChat(3)), Some(K::TurbineTrade)),
        row("ct", Some(H::TurbineChat(3)), Some(K::TurbineTrade)),
        row("lfg", Some(H::TurbineChat(4)), Some(K::TurbineLfg)),
        row("clfg", Some(H::TurbineChat(4)), Some(K::TurbineLfg)),
        row(
            "roleplay",
            Some(H::TurbineChat(5)),
            Some(K::TurbineRoleplay),
        ),
        row("crp", Some(H::TurbineChat(5)), Some(K::TurbineRoleplay)),
        row("society", Some(H::TurbineChat(6)), Some(K::TurbineSociety)),
        row("soc", Some(H::TurbineChat(6)), Some(K::TurbineSociety)),
        row("olthoi", Some(H::TurbineChat(10)), Some(K::TurbineOlthoi)),
        row("o", Some(H::TurbineChat(10)), Some(K::TurbineOlthoi)),
    ]
};

/// `ClientCommunicationSystem::m_hashCommands`: the rows as `InitializeCommands` adds them
/// and, when the account uses Turbine chat (`CharacterSet.useTurbineChat`,
/// `messages-inbound.md` §3.5.1), as `StartupTurbineChatSystem` edits them at login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandTable {
    rows: Vec<Row>,
    pub turbine_chat: bool,
}

impl CommandTable {
    pub fn new(use_turbine_chat: bool) -> CommandTable {
        let mut rows: Vec<Row> = INITIALIZE_COMMANDS.to_vec();
        if use_turbine_chat {
            rows.retain(|r| r.name != "a");
            rows.extend(TURBINE_ROWS);
        }
        CommandTable {
            rows,
            turbine_chat: use_turbine_chat,
        }
    }

    /// The case-insensitive lookup (`CaseInsensitiveStringBase`): `@TELL` = `@tell`.
    pub fn lookup(&self, name: &str) -> Option<&Row> {
        self.rows.iter().find(|r| r.name.eq_ignore_ascii_case(name))
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }
}

/// `HelpType`: Summary (0) for the `@help` overview and the group listings, Detailed (2)
/// for `@help <name>` (§2.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpType {
    Summary,
    Detailed,
}

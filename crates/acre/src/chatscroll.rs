//! The chat scroll — `ui/chat.md` §3.1's funnel, §4's routing map and §5.1's pane.
//!
//! Every text a server message or a command produces goes through ONE body,
//! `ClientSystem::AddTextToScroll(text, type, popup, window)` ([`Funnel::add_text_to_scroll`]):
//! the language filter, the timestamp prefix, the `@log` file write, then the fan-out
//! `SendNotice_DisplayFinalStringInfo(type, text, prefix, window)` to every chat window.
//! Each window's `ChatInterface::RecvNotice_DisplayFinalStringInfo` ([`ChatPane::recv`])
//! decides by its own filter word and appends to its log element in §6.8.2's order.
//!
//! The renderers that build the text and pick the type are `ac_social::chat`'s (§3.2–§3.8);
//! the tree side of the pane — the scroll-lock latch over the log element's scroll
//! position, the new-text indicator's state — is the HUD's (`play::hud`), because it
//! reads and writes `ac-ui`'s tree. What is here is the text machine, device-free.

use std::io::Write;

/// `strftime("%#H:%M:%S ")` of the local wall clock (§3.1 step 4): the Windows `#` flag
/// drops the hour's leading zero; the minute and second keep theirs; a trailing space.
pub fn timestamp_prefix(unix: i64) -> String {
    let (_, _, _, h, mi, s) = crate::panels::launched::local_time(unix);
    format!("{h}:{mi:02}:{s:02} ")
}

/// The type the prefix is appended with — `0xC` (grey) whatever the line's type (§4).
pub const PREFIX_CHAT_TYPE: u32 = 0x0C;
/// `0x1A`: no timestamp, never logged (§3.1 step 4), hidden by every seed filter (§4).
pub const ERROR_CHAT_TYPE: u32 = ac_social::chat::ERROR_CHAT_TYPE;
/// The censor's replacement for a flagged word (§3.1 step 3).
pub const CENSORED: &str = "****";
/// §3.1 step 4: a log write longer than this many characters keeps the text OFF the
/// screen, which gets [`LONG_STRING_NOTICE`] instead.
pub const LOG_ONLY_OVER: usize = 0x800;
/// The screen's line when the log took a long string, `%d` = the characters written.
pub fn long_string_notice(written: usize) -> String {
    format!("Wrote long string ({written} characters) to log file instead of to the screen.\n")
}
pub const LONG_STRING_NOTICE: &str =
    "Wrote long string (%d characters) to log file instead of to the screen.\n";

/// The two PlayerOptions the funnel reads (§3.1 steps 3 and 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollOptions {
    /// `PlayerModule::FilterLanguage()` — PlayerOption `0x2C`.
    pub filter_language: bool,
    /// `PlayerModule::DisplayTimeStamps()` — PlayerOption `0x21`.
    pub display_time_stamps: bool,
}

/// What the funnel hands every window: `SendNotice_DisplayFinalStringInfo`'s four
/// arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalString {
    pub chat_type: u32,
    /// The text after the language filter, exactly as the renderer built it.
    pub text: String,
    /// The timestamp prefix, or empty (`StringInfo` invalid) when none applies.
    pub prefix: String,
    /// 0 = by the windows' filters; else the one window whose id this is.
    pub window: u32,
}

/// `ClientSystem::AddTextToScroll`'s state: the `@log` file (§6), open or not, and the
/// taboo table `TabooTableAdaptor::CheckCensorsW` reads (§3.1.1).
#[derive(Default)]
pub struct Funnel {
    /// `ClientSystem::s_pLogFile` — `@log`'s `fopen(name, "a+")`, opened and closed by
    /// `DoSetOutput` (§6; a later part). While `None`, step 4 writes nothing.
    pub log_file: Option<std::fs::File>,
    /// `DBObj::GetByEnum(0x11, 2, 0x14)` — `TABOO_TABLE` `0x0E00001E`, read once at the
    /// HUD's open. `None` = no table loaded, and `CheckCensorsW` then answers 2 for
    /// every word (§3.1.1).
    pub taboo: Option<ac_dat::taboo::TabooTable>,
}

impl Funnel {
    /// §3.1, steps 2–5. Returns the final string every window is handed — or, when
    /// the log write ran past [`LOG_ONLY_OVER`], the notice that replaces it on the
    /// screen (same type, window 0).
    pub fn add_text_to_scroll(
        &mut self,
        text: &str,
        chat_type: u32,
        window: u32,
        opts: ScrollOptions,
        now_unix: i64,
    ) -> FinalString {
        // Step 1 (a Decal / API plugin is offered the text) — no plugin system exists
        // in this client, so the walk is never ended there.
        // Step 2: `PStringBase::trim(text, true, true, L"\n")` — every leading and every
        // trailing `\n` dropped (the renderers' own closing `\n` never reaches the log or
        // the log FILE); an interior `\n` survives.
        let text = text.trim_matches('\n');
        // Step 3: the language filter — split on spaces, every flagged word → `****`.
        let text = if opts.filter_language {
            censor_words(text, self.taboo.as_ref())
        } else {
            text.to_string()
        };
        // Step 4: unless `0x1A` — the prefix, then the log file.
        let mut prefix = String::new();
        if chat_type != ERROR_CHAT_TYPE {
            if opts.display_time_stamps {
                prefix = timestamp_prefix(now_unix);
            }
            if let Some(f) = self.log_file.as_mut() {
                // `fprintf(log, "%ls%ls\n", prefix, text)` — its return is the count
                // written.
                let line = format!("{prefix}{text}\n");
                let written = line.chars().count();
                let _ = f.write_all(line.as_bytes());
                if written > LOG_ONLY_OVER {
                    return FinalString {
                        chat_type,
                        text: long_string_notice(written),
                        prefix: String::new(),
                        window: 0,
                    };
                }
            }
        }
        // Step 5: `SendNotice_DisplayFinalStringInfo(type, text, prefix, window)`.
        FinalString {
            chat_type,
            text,
            prefix,
            window,
        }
    }
}

/// §3.1 step 3 / §3.1.1 "the funnel's use": the line split on `' '` alone; each token
/// checked with audience 1, mode 1; for every token whose result is non-zero (3 — or 2
/// with no table), `PStringBase::replace(line, token, "****")` — every occurrence of that
/// token's text in the whole line, whatever its length, the token's own case.
///
/// [DERIVED — an empty token (two spaces in a row) replaces nothing: §3.1.1 answers 2
/// for an empty check string, and what `PStringBase::replace` does with an empty search
/// string is not stated (`client/BACKLOG.md`).]
pub fn censor_words(text: &str, taboo: Option<&ac_dat::taboo::TabooTable>) -> String {
    let mut line = text.to_string();
    for token in text.split(' ') {
        if token.is_empty() {
            continue;
        }
        let result = match taboo {
            Some(t) => t.check_censors(token, TABOO_AUDIENCE, TABOO_MODE).0,
            None => ac_dat::taboo::CENSOR_NO_CHECK,
        };
        if result != 0 {
            line = line.replace(token, CENSORED);
        }
    }
    line
}

/// The audience and the mode the funnel passes `CheckCensorsW` (§3.1.1).
pub const TABOO_AUDIENCE: u32 = 1;
pub const TABOO_MODE: u32 = 1;

/// §4's seed filter per window id — what a character with no saved `Option_TextType`
/// gets. Id 8 is the main chat (the floaty; `panels.md` §5.3.1, A·R480: window id 1 is
/// never instanced — `classic_chat` is never base-referenced or created, so no seed for
/// it); 2–5 the four floaty windows; any other id keeps whatever it had (the
/// constructor's value — `None`).
pub fn seed_filter(window_id: u32) -> Option<u64> {
    Some(match window_id {
        8 => 0x0000_0000_FBFF_FFFF,
        2 => 0x101C,
        3 => 0x40C00,
        4 => 0x80000,
        5 => 0x7800_0000,
        _ => return None,
    })
}

/// `TypeIsActive(type)` = `(1 << type) & m_llTextTypeFilter` — a 64-bit test (§4). A
/// type of 64 or more has no bit and never passes.
pub fn type_is_active(chat_type: u32, filter: u64) -> bool {
    chat_type < 64 && filter & (1u64 << chat_type) != 0
}

/// `ChatInterface::BuildChatColorLookupTable`'s 34 entries (§4), packed as
/// `RGBAColor::GetColor32` packs a colour — `trunc(ch × 255)` per channel,
/// `A << 24 | R << 16 | G << 8 | B` (`widgets.md` §4.5) — indexed by chat type, for the
/// log element's `UICore_Text_font_colors`.
pub const FONT_COLORS: [u32; 34] = [
    GREEN,         // 0 Default
    GREEN,         // 1 All
    WHITE,         // 2 Speech
    YELLOW,        // 3 Tell
    TAN,           // 4 Speech_Direct_Send
    BRIGHT_PURPLE, // 5 System
    DARK_RED,      // 6 Combat
    LIGHT_BLUE,    // 7 Magic
    PINK,          // 8 Channel
    PINK,          // 9 Channel_Send
    YELLOW,        // 10 Social
    TAN,           // 11 Social_Send
    GREY,          // 12 Emote
    CYAN,          // 13 Advancement
    BLUE_GREY,     // 14 Abuse
    DARK_RED,      // 15 Help
    GREEN,         // 16 Appraisal
    LIGHT_BLUE,    // 17 Spellcasting
    ORANGE,        // 18 Allegiance
    YELLOW,        // 19 Fellowship
    GREEN,         // 20 World_Broadcast
    DARK_RED,      // 21 Combat_Enemy
    LIGHT_RED,     // 22 Combat_Self
    GREEN,         // 23 Recall
    GREEN,         // 24 Craft
    GREEN,         // 25 Salvaging
    BRIGHT_RED,    // 0x1A the error type
    BLUE_GREY,     // 0x1B Turbine General
    BLUE_GREY,     // 0x1C Turbine Trade
    BLUE_GREY,     // 0x1D Turbine LFG
    BLUE_GREY,     // 0x1E Turbine Roleplay
    YELLOW,        // 0x1F Admin_Tell
    BLUE_GREY,     // 0x20 Turbine Society
    ORANGE,        // 0x21 (no producer found)
];

/// The 14 static `Color` constants (§4's RGB, 0–1), packed by [`pack`].
pub const GREEN: u32 = pack(0.50, 1.00, 0.50);
pub const WHITE: u32 = pack(1.0, 1.0, 1.0);
pub const YELLOW: u32 = pack(1.0, 1.0, 0.247);
pub const TAN: u32 = pack(0.824, 0.824, 0.392);
pub const BRIGHT_PURPLE: u32 = pack(1.0, 0.498, 1.0);
pub const DARK_RED: u32 = pack(1.0, 0.247, 0.247);
pub const LIGHT_BLUE: u32 = pack(0.247, 0.749, 1.0);
pub const PINK: u32 = pack(1.0, 0.588, 0.588);
pub const GREY: u32 = pack(0.824, 0.824, 0.784);
pub const CYAN: u32 = pack(0.247, 0.863, 0.863);
pub const BLUE_GREY: u32 = pack(0.706, 0.863, 0.941);
pub const ORANGE: u32 = pack(0.933, 0.573, 0.118);
pub const LIGHT_RED: u32 = pack(0.961, 0.459, 0.447);
pub const BRIGHT_RED: u32 = pack(1.0, 0.0, 0.0);

/// `RGBAColor::GetColor32`: `trunc(ch × 255.0)`, alpha 1.0, `A R G B` packed.
pub const fn pack(r: f32, g: f32, b: f32) -> u32 {
    0xFF00_0000 | (channel(r) << 16) | (channel(g) << 8) | channel(b)
}
const fn channel(v: f32) -> u32 {
    (v * 255.0) as u32
}

/// §5.1's scrollback: over [`SCROLLBACK_CUT_OVER`] glyphs the log is cut to
/// [`SCROLLBACK_KEEP`].
pub const SCROLLBACK_CUT_OVER: usize = 10_000;
pub const SCROLLBACK_KEEP: usize = 7_500;

/// One chat window's log: `ChatInterface`'s filter word and the runs its log element
/// holds, each with the type it was appended at (`AppendTextWithFont(text, font 0,
/// type)` colours a run by `font_colors[type]`, §4).
#[derive(Debug, Clone, PartialEq)]
pub struct ChatPane {
    /// `m_eWindowID`.
    pub window_id: u32,
    /// `m_llTextTypeFilter`: the seed, then the PlayerModule's saved `Option_TextType`
    /// for this window when one exists (§4).
    pub filter: u64,
    /// The log element's text as appended runs `(text, type)`.
    pub runs: Vec<(String, u32)>,
    /// **Item UP1** — bumped by each of the three writers of `runs` (`append`, `clear`,
    /// `behead`): the log's `ResizeScrollableArea` re-measures its paper when this moved.
    pub rev: u64,
    /// `m_glyphCount` — the characters the log holds.
    pub glyphs: usize,
    /// The `<Tell:Format:data>` tags in the text (§5.1.2), by glyph range of the visible
    /// name, for the click (§1.1). Parsed out of the runs; the markup itself is not
    /// shown.
    pub tags: Vec<TellTag>,
    /// The log element's `UICore_Text_tag_font_colors` (`0x1D`) as its chain resolves
    /// it (§5.1.1: `0x2100003F` / `0x10000372` author `[0xFF00B200]`), read at PostInit.
    pub tag_font_colors: Vec<u32>,
    /// The element's tag colour member (`+0x6B8`): the ctor's `RGBAColor_White`; PostInit's
    /// `DoFontReset` writes `tag_font_colors[0]`; `SetFontColorHelper` rewrites it on an
    /// append whose colour index (= the chat type) is below the array's count (§5.1.1).
    pub tag_color: u32,
    /// The log element's caret and band (`widgets.md` §4.5.4 items 9–16): the ONE edit
    /// body the entry uses, on a Text whose bits are SELECTABLE alone (the log authors
    /// `selectable` 1 and no `editable`).
    pub edit: ac_ui::edit::EditState,
}

/// One clickable name in the log (§1.1's sixth way in): the glyph range it occupies,
/// what the tag carried, and the colour its glyphs took when they were made (§5.1.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TellTag {
    pub start: usize,
    pub end: usize,
    pub format: TagFormat,
    /// `m_IID` / `m_DID` — never drawn, never looked up (§5.1.2).
    pub id: u32,
    /// `IIDString`'s `m_string`; empty for the other three formats.
    pub name: String,
    pub ink: u32,
}

/// The tag's `Format` (mapper `0x22000031`, `chat.md` §5.1.2): the class `MakeTag` builds.
/// Only `IidString`'s click has a receiver; the other three fire notices nobody answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagFormat {
    Did,
    Iid,
    IidEnum,
    IidString,
}

/// `RGBAColor_White` packed — the Text ctor's tag colour (§5.1.1).
pub const TAG_COLOR_INITIAL: u32 = 0xFFFF_FFFF;

/// What [`ChatPane::recv`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appended {
    /// Not this window's line (another window's id, or the type is not active here).
    Skipped,
    /// Appended; the caller decides §6.8.2 steps 3 and 6 (the scroll-lock latch and
    /// the indicator) against the tree, and step 5 was applied here when it fired:
    /// `beheaded` glyphs went off the top (0 = no cut), whose `DeleteSection(0, n)` caret
    /// half ([`ac_ui::edit::EditState::section_deleted`]) is the caller's — it reads the
    /// Shift key and the clock.
    Appended { beheaded: usize },
}

impl ChatPane {
    /// A window at its seed filter (§4). An id no seed names starts at 0 — nothing
    /// shows until a saved `Option_TextType` arrives.
    pub fn new(window_id: u32) -> ChatPane {
        ChatPane {
            window_id,
            filter: seed_filter(window_id).unwrap_or(0),
            runs: Vec::new(),
            rev: 0,
            glyphs: 0,
            tags: Vec::new(),
            tag_font_colors: Vec::new(),
            tag_color: TAG_COLOR_INITIAL,
            edit: ac_ui::edit::EditState::new(false, false, true, 0xFFFF),
        }
    }

    /// `RecvNotice_DisplayFinalStringInfo(type, text, prefix, window)` (§4, §5.1,
    /// `panels.md` §6.8.2): take the notice iff `window == m_eWindowID`, or `window ==
    /// 0` and `TypeIsActive(type)`; then a newline **with the incoming line's type**
    /// when the log already holds glyphs, the prefix at `0xC`, the body at its type;
    /// over 10,000 glyphs, `TruncateChatLog(7500)`.
    pub fn recv(&mut self, s: &FinalString) -> Appended {
        if !self.takes(s) {
            return Appended::Skipped;
        }
        self.recv_separator(s);
        self.recv_body(s);
        Appended::Appended {
            beheaded: self.recv_truncate(),
        }
    }

    /// Step 1 of `RecvNotice_DisplayFinalStringInfo` (`ui/chat.md` §5.1 "Scroll lock, as
    /// retail runs it"): does this window take the notice?
    pub fn takes(&self, s: &FinalString) -> bool {
        s.window == self.window_id || (s.window == 0 && type_is_active(s.chat_type, self.filter))
    }

    /// §5.1 step 1: when the log holds glyphs, the separator `\n` (font 0, the notice's
    /// type) — appended BEFORE the latch, so the latch sees it.
    pub fn recv_separator(&mut self, s: &FinalString) {
        if self.glyphs > 0 {
            self.append("\n", s.chat_type);
        }
    }

    /// §5.1 step 3: the prefix (type `0xC`) when valid, then the body.
    pub fn recv_body(&mut self, s: &FinalString) {
        if !s.prefix.is_empty() {
            self.append(&s.prefix, PREFIX_CHAT_TYPE);
        }
        self.append_tagged(&s.text, s.chat_type);
    }

    /// §5.1 step 4: over [`SCROLLBACK_CUT_OVER`] glyphs, `TruncateChatLog(7500)`. Answers
    /// the glyphs beheaded (0 when nothing was cut).
    pub fn recv_truncate(&mut self) -> usize {
        if self.glyphs > SCROLLBACK_CUT_OVER {
            self.truncate_chat_log(SCROLLBACK_KEEP)
        } else {
            0
        }
    }

    /// `UIElement_Text::DoFontReset` (§5.1.1), the `OnSetAttribute` arm `PostInit`'s
    /// `SetProperty(0x1B)` (`BuildChatColorLookupTable`, §4) runs: the tag colour :=
    /// `tag_font_colors[0]` (`SetFontColorHelper`'s gate: index 0 below the count), then
    /// the text re-set so every glyph re-parses with it — a tagged name is `0xFF00B200`
    /// from the pane's first line.
    pub fn do_font_reset(&mut self, tag_font_colors: Vec<u32>) {
        self.tag_font_colors = tag_font_colors;
        self.set_font_colors(0);
        let color = self.tag_color;
        for t in &mut self.tags {
            t.ink = color;
        }
    }

    /// `AppendStringInfoWithFont(si, font 0, type)`'s colour half (§5.1.1): the tag
    /// colour from `tag_font_colors[type]`, written only when the index is below the
    /// array's count.
    fn set_font_colors(&mut self, chat_type: u32) {
        if let Some(&c) = self.tag_font_colors.get(chat_type as usize) {
            self.tag_color = c;
        }
    }

    /// `AppendTextWithFont(text, font 0, type)`.
    fn append(&mut self, text: &str, chat_type: u32) {
        self.set_font_colors(chat_type);
        if text.is_empty() {
            return;
        }
        self.glyphs += text.chars().count();
        self.rev += 1;
        match self.runs.last_mut() {
            Some((t, ty)) if *ty == chat_type => t.push_str(text),
            _ => self.runs.push((text.to_string(), chat_type)),
        }
    }

    /// The body with its `<Tell:Format:data>…<\Tell>` markup taken out and the
    /// visible names recorded by glyph range.
    /// The colours are set before the glyphs are made, so a tag's glyphs take the tag
    /// colour this very append wrote (§5.1.1).
    fn append_tagged(&mut self, text: &str, chat_type: u32) {
        self.set_font_colors(chat_type);
        let (shown, tags) = strip_tell_tags(text);
        let base = self.glyphs;
        for t in tags {
            self.tags.push(TellTag {
                start: base + t.start,
                end: base + t.end,
                format: t.format,
                id: t.id,
                name: t.name,
                ink: self.tag_color,
            });
        }
        self.append(&shown, chat_type);
    }

    /// `GlyphList::InqGlyph(pos)`'s tag (§5.1.1): the tag the glyph at `pos` carries.
    pub fn tag_at(&self, pos: usize) -> Option<&TellTag> {
        self.tags.iter().find(|t| t.start <= pos && pos < t.end)
    }

    /// The log's runs as spans `(text, type, ink)`, each run split where a tag's
    /// glyphs begin and end; a tag's glyphs carry the colour they were made with.
    pub fn spans(&self) -> Vec<(String, u32, Option<u32>)> {
        let mut out = Vec::new();
        let mut at = 0usize;
        for (text, ty) in &self.runs {
            let chars: Vec<char> = text.chars().collect();
            let end = at + chars.len();
            let mut i = at;
            while i < end {
                let tag = self.tag_at(i);
                let stop = match tag {
                    Some(t) => t.end.min(end),
                    None => self
                        .tags
                        .iter()
                        .filter(|t| t.start > i)
                        .map(|t| t.start)
                        .min()
                        .unwrap_or(end)
                        .min(end),
                };
                let piece: String = chars[i - at..stop - at].iter().collect();
                out.push((piece, *ty, tag.map(|t| t.ink)));
                i = stop;
            }
            at = end;
        }
        out
    }

    /// `@clear` → `RecvNotice_ClearChatBuffer` (§5.1) → `ClearAllText`: the band, the
    /// drag bit and the caret go with the text (`widgets.md` §4.5.4 item 13).
    pub fn clear(&mut self) {
        self.runs.clear();
        self.rev += 1;
        self.glyphs = 0;
        self.tags.clear();
        self.edit.clear_all_text();
    }

    /// The whole text, for a reader that wants lines rather than runs.
    pub fn text(&self) -> String {
        self.runs.iter().map(|(t, _)| t.as_str()).collect()
    }

    /// `TruncateChatLog(keep)` (§5.1): find the first `\n` at or after `total − keep`,
    /// searching forward, then backward, accepting it if it lies within `total / 10`
    /// of the target, and behead the text just after it; or at the exact glyph if no
    /// newline is near. A line is never split when one is within reach. Answers the
    /// glyphs beheaded.
    pub fn truncate_chat_log(&mut self, keep: usize) -> usize {
        let total = self.glyphs;
        if total <= keep {
            return 0;
        }
        let target = total - keep;
        let slack = total / 10;
        let chars: Vec<char> = self.text().chars().collect();
        let forward = chars[target..]
            .iter()
            .position(|&c| c == '\n')
            .map(|i| target + i)
            .filter(|&i| i - target <= slack);
        let backward = chars[..target]
            .iter()
            .rposition(|&c| c == '\n')
            .filter(|&i| target - i <= slack);
        let cut = match forward.or(backward) {
            Some(nl) => nl + 1,
            None => target,
        };
        self.behead(cut);
        cut
    }

    /// `BeheadText(n)`: drop the first `n` glyphs, run by run.
    fn behead(&mut self, mut n: usize) {
        let mut runs = std::mem::take(&mut self.runs);
        let mut dropped = 0;
        let mut kept = Vec::new();
        for (t, ty) in runs.drain(..) {
            let len = t.chars().count();
            if n >= len {
                n -= len;
                dropped += len;
                continue;
            }
            if n > 0 {
                let rest: String = t.chars().skip(n).collect();
                dropped += n;
                n = 0;
                kept.push((rest, ty));
            } else {
                kept.push((t, ty));
            }
        }
        self.runs = kept;
        self.rev += 1;
        self.glyphs = self.glyphs.saturating_sub(dropped);
        self.tags.retain_mut(|t| {
            if t.end <= dropped {
                return false;
            }
            t.start = t.start.saturating_sub(dropped);
            t.end -= dropped;
            true
        });
    }
}

/// The log widget's tag markup (`chat.md` §5.1.1, §5.1.2): `<Type:Format:data>TEXT<\Type>`.
/// `Type` is mapper `0x18`'s one name, `Tell`; `Format` is `DID` / `IID` / `IIDEnum` /
/// `IIDString`; every name compares case-insensitively (§5.1.2). Returns the text with each
/// parsed tag's markup removed and the tag's glyph range in that text. Markup that does
/// not parse, or a start tag with no `<\Tell>` after it, is shown as it stands.
pub fn strip_tell_tags(text: &str) -> (String, Vec<TellTag>) {
    let mut out = String::new();
    let mut tags = Vec::new();
    let mut rest = text;
    let mut glyphs = 0usize;
    while let Some(at) = rest.find('<') {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        glyphs += before.chars().count();
        let parsed = (|| {
            let gt = tail.find('>')?;
            let (format, id, name) = make_tag(&tail[1..gt])?;
            let body = &tail[gt + 1..];
            let close = find_end_tag(body)?;
            let after = &body[close + END_TAG.len()..];
            Some((format, id, name, &body[..close], after))
        })();
        match parsed {
            Some((format, id, name, shown, after)) => {
                let start = glyphs;
                glyphs += shown.chars().count();
                out.push_str(shown);
                tags.push(TellTag {
                    start,
                    end: glyphs,
                    format,
                    id,
                    name,
                    ink: TAG_COLOR_INITIAL,
                });
                rest = after;
            }
            None => {
                out.push('<');
                glyphs += 1;
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    (out, tags)
}

/// The end tag of the one `TextTagType`, lower-cased for the case-insensitive compare.
const END_TAG: &str = "<\\tell>";

/// `TextTag::ParseEndTag`'s match (§5.1.1, §5.1.2): the byte offset of the first
/// `<\Tell>` in `body`, any case. ASCII lowering keeps every byte offset.
fn find_end_tag(body: &str) -> Option<usize> {
    body.to_ascii_lowercase().find(END_TAG)
}

/// `TextTagFactory::MakeTag` on a start tag's inside `Type:Format:data` (§5.1.1, §5.1.2):
/// the format, the id and the name it parses to, or `None` — no tag.
fn make_tag(inner: &str) -> Option<(TagFormat, u32, String)> {
    let (ty, rest) = inner.split_once(':')?;
    if !ty.eq_ignore_ascii_case("Tell") {
        return None;
    }
    let (format, data) = rest.split_once(':')?;
    let format = [
        ("DID", TagFormat::Did),
        ("IID", TagFormat::Iid),
        ("IIDEnum", TagFormat::IidEnum),
        ("IIDString", TagFormat::IidString),
    ]
    .into_iter()
    .find(|(n, _)| format.eq_ignore_ascii_case(n))?
    .1;
    match format {
        TagFormat::Did | TagFormat::Iid => Some((format, parse_uint32(data)?, String::new())),
        TagFormat::IidEnum => {
            let (id_s, e) = data.split_once(':')?;
            let id = parse_uint32(id_s)?;
            e.eq_ignore_ascii_case("Tell")
                .then(|| (format, id, String::new()))
        }
        TagFormat::IidString => {
            let (id_s, name) = data.split_once(':')?;
            Some((format, id_s.parse().ok()?, name.to_string()))
        }
    }
}

/// `PSUtils::is_uint32` then `wcstoul(data, 0, 0)` (§5.1.2): decimal, `0x…` hex or
/// leading-`0` octal, the whole string one unsigned 32-bit integer.
fn parse_uint32(s: &str) -> Option<u32> {
    let (digits, radix) = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => (h, 16),
        None if s.len() > 1 && s.starts_with('0') => (&s[1..], 8),
        None => (s, 10),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    u32::from_str_radix(digits, radix).ok()
}

/// `panels.md` §6.8.2: the state `RecvNotice_DisplayFinalStringInfo` puts the new-text
/// indicator in — its §3.5 program (six alternations at 0.5 s, then `State(0xD)`, whose
/// `hide` = 1) is the DAT's and runs in `ac_ui::media`.
pub const INDICATOR_SHOW_STATE: u32 = 1;

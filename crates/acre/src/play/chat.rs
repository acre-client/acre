//! The chat entry and the command layer — `ui/chat.md` §1 and §2, on the App: the
//! openers (§1.1), the EditControls intercepts and the history (§1.2), the space-key
//! replacement (§1.3), the submit (§1.4), `OnChatCommand` (§1.5), `DoCommand` and its two
//! fallbacks (§1.7), `DoHelp` (§1.8) and every `Do*` handler of §2's table.
//!
//! One rule: a command's own reply is `App::add_text_to_scroll(text, type, source window)`
//! — `m_idCurrentCommandSource` travels with the text — and nothing else writes a pane.
//! The rows whose sentence `specs/` does not state are table rows whose handler STOPs
//! (says so in a comment, prints nothing) — never a guess.

use std::collections::HashMap;

use ac_proto::allegiance::AllegianceAction;
use ac_proto::chatevents::ChatEvent;
use ac_proto::interact::InteractAction;
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;
use ac_social::chat::{
    failure_text, global_squelch_query_text, is_message_safe, remove_text_between,
    squelch_query_text, ERROR_CHAT_TYPE,
};
use ac_social::send;
use ac_social::squelch::Audible;
use ac_social::vocab::{channel_id, chat_type_from_name, chat_type_name, SQUELCHABLE};
use ac_social::Received;

use crate::chatcmd::{
    self, CommandTable, Handler, HelpType, HistoryEdit, InputHistory, Line, ENTRY_MAX_CHARS,
};
use crate::chathelp;
use crate::play::app::App;
use crate::play::hud::{CHAT_WINDOW_IDS, MAIN_CHAT_WINDOW_ID};
use crate::prefs::Value;

/// The `ChatCommands` map's actions (§1.1; `0x22000021`'s names).
pub mod chat_action {
    pub const ENTER_CHAT_MODE: u32 = 0x1000_0023;
    pub const TOGGLE_CHAT_ENTRY: u32 = 0x1000_0024;
    pub const START_COMMAND: u32 = 0x1000_0028;
    pub const REPLY: u32 = 0x1000_0022;
    pub const MONARCH_REPLY: u32 = 0x1000_0020;
    pub const PATRON_REPLY: u32 = 0x1000_0021;
    pub const TELL_SELECTED: u32 = 0x1000_0119;
}

/// The `CommandSetup` string table (enum 6, `0x2300000C`, §1.1).
pub const COMMAND_SETUP_TABLE: u32 = 0x2300_000C;

/// `PlayerOption 0x0B StayInChatMode` (§1.4).
const STAY_IN_CHAT_MODE: u32 = 0x0B;
/// `PlayerOption 0x05 PersistentAtDay` (§2 row 94).
const PERSISTENT_AT_DAY: u32 = 0x05;
/// `PlayerOption 0x10 AcceptLootPermits` (§2 row 53).
const ACCEPT_LOOT_PERMITS: u32 = 0x10;
/// `PlayerOption 0x1B HearAllegianceChat` (§1.5 focus 7–12; §2 row 32).
const HEAR_ALLEGIANCE_CHAT: u32 = 0x1B;
/// `PropertyBool 110` — the server-sent AFK flag `DoAFK` reads back.
const AFK_PROPERTY_BOOL: u32 = send::AFK_PROPERTY_BOOL;
/// `TextTagType` `Tell` — the one entry of mapper `0x22000020` (`ui/chat.md` §5.1.1).
const TEXT_TAG_TELL: u32 = 0x1000_0001;
/// `PropertyPosition 0x0E LastOutsideDeath` (§2 row 54).
const LAST_OUTSIDE_DEATH: u32 = 0x0E;
/// The main chat's Maximize button and its two authored states (`ui/chat.md` §5.3.1):
/// `0x10000047` the maximised look, `0x10000048` its default.
pub const MAXIMIZE_BUTTON: u32 = 0x1000_046F;
const MAXIMIZED_STATE: u32 = 0x1000_0047;
const RESTORED_STATE: u32 = 0x1000_0048;
/// The keymap's Shift metamode bit (`types/enums.md` §11.6: `0x80000000` = LShift).
const SHIFT_META: u32 = 0x8000_0000;

/// The chat side of [`App`]'s state, kept together.
#[derive(Debug)]
pub struct ChatState {
    /// `m_hashCommands` after `InitializeCommands` (+ `StartupTurbineChatSystem`).
    pub table: CommandTable,
    /// `ChatInterface::m_InputHistory` per window.
    pub history: HashMap<u32, InputHistory>,
    /// `gmCCommunicationSystem::talkFocus` — 1 (Chat to All) until the menu (CH3) sets it.
    pub talk_focus: u32,
    /// `m_iidLastSpeakableTarget` — the 1 Hz selection tracker's (CH3); 0 until then.
    pub last_speakable_target: u32,
    /// `m_idCurrentCommandSource` / `m_strLastCommandLine`.
    pub command_source: u32,
    pub last_command_line: String,
    /// The entry Text's edit members (`widgets.md` §4.5.2 / §4.5.4): the caret, the
    /// band, the blink — ONE state over the one draft, whichever window's entry holds it.
    /// The entry authors `editable` 1, `one_line` 1, `selectable` 1, `max_chars` 255.
    pub entry: ac_ui::edit::EditState,
    /// The blink period in seconds: `GetCaretBlinkTime()` ms × 0.001, read UNSIGNED
    /// (§4.5.2 item 6).
    pub caret_blink_period: f64,
    /// `gmMainChatUI::m_Maximized` / `m_OldY` / `m_OldHeight` (`ui/chat.md` §5.3.1): the
    /// ctor seeds false, 0, 0.
    pub maximized: bool,
    pub old_y: i32,
    pub old_height: i32,
    /// `@die`'s confirmation dialog context.
    pub die_confirm: Option<u32>,
    /// `@house abandon`'s two confirmation dialogs: the context and which of the two.
    pub abandon_confirm: Option<(u32, u8)>,
    /// `@title`'s texts, for the PlayerModule save (`Option_Placement_Title`).
    pub titles: HashMap<u32, String>,
    /// `--chat-line`'s feeder ([`App::run_chat_lines`]): the TOOL's own wall clock, started
    /// on the first frame the world is up (item PR1 — never the game clock).
    pub feed_started_at: Option<std::time::Instant>,
    pub feed_index: usize,
    pub feed_done: bool,
    /// `IsMessageSpam`'s leaky bucket (§1.11 step 4): `m_ChatMessageCount` and
    /// `m_LastSpamCheck`.
    pub spam_count: i32,
    pub last_spam_check: i32,
}

impl ChatState {
    pub fn new(use_turbine_chat: bool) -> ChatState {
        ChatState {
            table: CommandTable::new(use_turbine_chat),
            history: HashMap::new(),
            talk_focus: 1,
            last_speakable_target: 0,
            command_source: MAIN_CHAT_WINDOW_ID,
            last_command_line: String::new(),
            entry: ac_ui::edit::EditState::new(true, true, true, ENTRY_MAX_CHARS),
            caret_blink_period: f64::from(crate::play::win32::caret_blink_time_ms()) * 0.001,
            maximized: false,
            old_y: 0,
            old_height: 0,
            die_confirm: None,
            abandon_confirm: None,
            titles: HashMap::new(),
            feed_started_at: None,
            feed_index: 0,
            feed_done: false,
            spam_count: 0,
            last_spam_check: 0,
        }
    }
}

/// Where a held edit action's press went — and so where its repeats go
/// (`framework.md` §3.11.7 item 3: the PRESS's callback), item KR1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatTarget {
    /// A focused editable Text other than the chat entry (item ED1).
    Field(usize),
    /// The chat entry, through `ChatInterface::OnChildAction`.
    ChatEntry,
}

/// §3.11.7 item 4's two constants from this machine's keyboard settings.
pub fn system_repeat_timing() -> ac_ui::repeat::RepeatTiming {
    let (delay, speed) = crate::play::win32::keyboard_repeat_values();
    ac_ui::repeat::RepeatTiming::from_system_values(delay, speed)
}

impl App {
    // ---------------------------------------------------------------- the reply sink

    /// A command's own line: to the source window, whatever its filter (§1.4).
    pub(crate) fn chat_reply(&mut self, text: &str, chat_type: u32) {
        let w = self.chat.command_source;
        self.add_text_to_scroll(text, chat_type, w);
    }

    /// An error at `0x1A` (§2: "errors are printed at type `0x1A` (red) unless noted").
    fn chat_error(&mut self, text: &str) {
        self.chat_reply(text, ERROR_CHAT_TYPE);
    }

    /// `HandleFailureEvent(code)` for a command's own refusal (§1.7 step 3, §3.8).
    pub(crate) fn chat_failure(&mut self, code: u32, string: &str) {
        for (text, ty) in failure_text(code, string) {
            self.chat_reply(&text, ty);
        }
    }

    pub(crate) fn send_payload(&mut self, payload: &ActionPayload) {
        let step = self.session.send_action(payload);
        let _ = self.emit(&step);
    }

    fn send_interact(&mut self, action: InteractAction) {
        let step = self.session.send_interact_action(&action);
        let _ = self.emit(&step);
    }

    pub(crate) fn player_option(&self, ordinal: u32) -> bool {
        self.session
            .player_description()
            .and_then(|d| crate::panels::player_option_value(&d.module, ordinal))
            .unwrap_or(false)
    }

    // ---------------------------------------------------------------- §1.1 the openers

    /// The `ChatCommands` map's action (§1.1), from the key map.
    pub fn chat_action(&mut self, action: u32) {
        match action {
            chat_action::ENTER_CHAT_MODE => self.enter_chat_mode(),
            chat_action::TOGGLE_CHAT_ENTRY => self.toggle_chat_entry(),
            chat_action::START_COMMAND => self.handle_command_or_alias_key(),
            chat_action::REPLY => {
                let name = self.session.chat().last_teller().map(|(n, _)| n.clone());
                self.handle_reply_key(name.map(|n| n.text().into_owned()));
            }
            chat_action::MONARCH_REPLY => {
                let name = self.session.chat().last_monarch_speaker().cloned();
                self.handle_reply_key(name.map(|n| n.text().into_owned()));
            }
            chat_action::PATRON_REPLY => {
                let name = self.session.chat().last_patron_speaker().cloned();
                self.handle_reply_key(name.map(|n| n.text().into_owned()));
            }
            chat_action::TELL_SELECTED => self.tell_selected(),
            // The map's other actions have no handler in `OnAction`.
            _ => self.enter_chat_mode(),
        }
    }

    /// Open the main window's entry with `text`, deselected, the cursor at the end.
    fn open_entry_with(&mut self, text: String) {
        self.activate_chat_entry(MAIN_CHAT_WINDOW_ID);
        self.set_entry_text(text);
    }

    /// The entry's text replaced (`SetText`), deselected, then the caret to the end
    /// through the door (`SetCursorPosition(count, DontSelectText)`).
    fn set_entry_text(&mut self, text: String) {
        self.draft = text;
        self.chat_entry_write();
        let count = self.draft.chars().count();
        let now = self.now();
        let door = self.chat.entry.door;
        self.chat.entry.deselect();
        self.chat.entry.set_cursor_position(
            count,
            ac_ui::edit::CursorFlags::DontSelectText,
            false,
            count,
            now,
        );
        self.chat_entry_caret_moved(door);
    }

    /// `SetCursorPosition` step 4 on the entry (`widgets.md` §4.5.4 item 4, item CE2), run
    /// when the caret went through the door since `door`: the entry is editable, so a caret
    /// out of view (`IsPositionInView`, §4.5.5 item 2's one-line x test) →
    /// `ScrollToPosition(caret)` (item 3's one-line arm); then, while the drag bit is set,
    /// item 11's pointer re-read under the NEW scroll — the log's body
    /// ([`App::chat_log_caret_moved`]) on the entry.
    fn chat_entry_caret_moved(&mut self, door: u32) {
        if self.chat.entry.door == door {
            return;
        }
        let Some(entry) = self.chat_entry_of(self.chat_window) else {
            return;
        };
        let text = self.draft.clone();
        let caret = self.chat.entry.cursor;
        if self.ui.text_position_in_view(entry, &text, caret) {
            return;
        }
        // The re-read below runs whenever the drag bit is set, whether or not the scroll
        // moved (item DF1).
        self.ui.text_scroll_to_position(entry, &text, caret);
        if !self.chat.entry.dragging {
            return;
        }
        let (x, y) = self.mouse.cursor;
        let Some(pos) = self.ui.text_position_from_xy(entry, &text, x, y) else {
            return;
        };
        if self.ui.text_position_in_view(entry, &text, pos) {
            let count = text.chars().count();
            let shift = self.shift_key_down();
            let now = self.now();
            self.chat.entry.set_cursor_position(
                pos,
                ac_ui::edit::CursorFlags::Default,
                shift,
                count,
                now,
            );
        }
    }

    /// `CharacterHandler` step 5 on the entry (`widgets.md` §4.5.4 item 5, item CE2): after
    /// an insertion, the caret at the glyph count → `ScrollToPosition(count)` — typing at
    /// the end keeps the end in view.
    fn chat_entry_insertion_scroll(&mut self) {
        let count = self.draft.chars().count();
        if self.chat.entry.cursor != count {
            return;
        }
        let Some(entry) = self.chat_entry_of(self.chat_window) else {
            return;
        };
        let text = self.draft.clone();
        self.ui.text_scroll_to_position(entry, &text, count);
    }

    /// One character through the entry's `CharacterHandler` (§4.5.4 item 5): steps 2–4
    /// ([`ac_ui::edit::EditState::character_handler`]), then the door's step 4 and step 5's
    /// scroll when it reached `AddText_Internal` (item CE2). Answers whether it did.
    fn entry_insert_char(&mut self, c: char, now: f64) -> bool {
        let reaches = self.chat.entry.inserts(c).is_some();
        let door = self.chat.entry.door;
        let mut text = std::mem::take(&mut self.draft);
        self.chat.entry.character_handler(&mut text, c, now);
        self.draft = text;
        if reaches {
            self.chat_entry_caret_moved(door);
            self.chat_entry_insertion_scroll();
        }
        reaches
    }

    /// `EnterChatMode`'s `SelectAll` (`widgets.md` §4.5.2: refused unless SELECTABLE) and
    /// `Deselect` (focus loss, §4.5.4 item 1).
    pub fn set_entry_selected(&mut self, selected: bool) {
        if selected {
            self.chat.entry.select_all(self.draft.chars().count());
        } else {
            self.chat.entry.deselect();
        }
    }

    /// `ShiftKeyDown()` — `IsMetaKeyDown(0x2A)`: the held meta mask's Shift bit
    /// (`types/enums.md` §11.6, `widgets.md` §4.5.4 item 4 step 1).
    pub(crate) fn shift_key_down(&self) -> bool {
        self.meta_mode() & SHIFT_META != 0
    }

    /// The UI tick's half of the entry (`widgets.md` §4.5.2 item 6): `Global_Loop` on
    /// the focused entry, then the element's band and caret for `DrawSelf` — the band on
    /// the entry that holds the draft, the caret while it is focused and bit `0x200` is
    /// set. Every other window's entry draws neither.
    pub fn tick_chat_entry_caret(&mut self) {
        let now = self.now();
        let focused = self.typing;
        let period = self.chat.caret_blink_period;
        self.chat.entry.global_loop(now, period, focused);
        let count = self.draft.chars().count();
        let current = self.chat_entry_of(self.chat_window);
        let band = self.chat.entry.selection();
        let caret = self.chat.entry.caret_drawn(focused, count);
        for wid in std::iter::once(MAIN_CHAT_WINDOW_ID).chain(CHAT_WINDOW_IDS) {
            let Some(e) = self.chat_entry_of(wid) else {
                continue;
            };
            let (sel, car) = if Some(e) == current {
                (band, caret)
            } else {
                (None, None)
            };
            let el = &self.ui.gameplay.elements[e];
            if el.selection != sel || el.caret != car {
                self.ui.gameplay.set_text_look(e, sel, car);
            }
        }
    }

    /// `START_COMMAND` → `HandleCommandOrAliasKey`: the entry opened and set to
    /// `ID_CmdPrefix` (`CommandSetup`) = `/`.
    pub fn handle_command_or_alias_key(&mut self) {
        let prefix = self.command_setup_string("ID_CmdPrefix", &[]);
        self.open_entry_with(prefix.unwrap_or_else(|| "/".to_string()));
    }

    /// `Reply` / `MonarchReply` / `PatronReply` → `HandleReplyKey`: an empty name does
    /// nothing; else the entry is set to `ID_AssistedTell` = `%PREFIX%tell %TARGET%, `.
    pub fn handle_reply_key(&mut self, name: Option<String>) {
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            return;
        };
        let prefix = self
            .command_setup_string("ID_CmdPrefix", &[])
            .unwrap_or_else(|| "/".to_string());
        let text = self
            .command_setup_string("ID_AssistedTell", &[("PREFIX", &prefix), ("TARGET", &name)])
            .unwrap_or_else(|| format!("{prefix}tell {name}, "));
        self.open_entry_with(text);
    }

    /// `TellSelected`: a selected PLAYER → `StartTell(name)`: the entry set to `@tell %s, `.
    pub fn tell_selected(&mut self) {
        let Some((gid, _)) = self.selected.as_ref() else {
            return;
        };
        if !ac_social::chat::is_player_id(*gid) {
            return;
        }
        let name = self
            .session
            .objects()
            .find(|o| o.gid.0 == *gid)
            .map(|o| o.name.text().into_owned());
        if let Some(name) = name {
            self.start_tell(&name);
        }
    }

    /// The chat pane whose log is tree element `element`, by index into `chat_panes`.
    fn chat_log_pane_of(&self, element: usize) -> Option<usize> {
        self.chat_panes.iter().position(|p| {
            self.ui
                .chat_log_of(p.window_id)
                .is_some_and(|e| e.log == element)
        })
    }

    /// `UIElement_Text::MouseDown` on a chat log (`widgets.md` §4.5.4 item 9), for EVERY
    /// press the log took (`Notice::Down`, any action). Step 1: `hadFocus` is read, then
    /// the Scrollable's half — the gameplay root authors `activatable` 1, so
    /// `root->Activate()` (it is the active root already) and `TakeFocus`: the entry, if it
    /// held the focus, gets `0x2F/0` (its band drops) and the log `0x2F/1`. Step 2: only a
    /// LEFT press (button 7) goes on. Step 3: `select_all_on_gainfocus_mousedown` without
    /// focus → `SelectAll` and stop (the log authors none). Steps 4–8: the hit test, then
    /// [`ac_ui::edit::EditState::mouse_down`] — the anchor, the door with `DontSelectText`,
    /// the drag bit and the band (an EMPTY one on a plain press, the old anchor's with
    /// Shift). Step 7's `Activate` delegates to the root (`framework.md` §3.12.5.3).
    /// Step 2's move / resize latch bits are the window's, never the log's.
    pub fn chat_log_mouse_down(&mut self, element: usize, action: u32) {
        let Some(i) = self.chat_log_pane_of(element) else {
            return;
        };
        let had_focus = self.ui.gameplay.focus() == Some(element);
        if self.typing {
            self.deactivate_chat_entry();
        }
        self.keyboard_focus_to_ui(element);
        self.chat_log_focus_edge();
        if action != ac_ui::input::SELECT_LEFT {
            return;
        }
        let text = self.chat_panes[i].text();
        let count = self.chat_panes[i].glyphs;
        if !had_focus && self.text_select_all_on_gainfocus(element) {
            self.chat_panes[i].edit.select_all(count);
            return;
        }
        let (x, y) = self.mouse.cursor;
        let Some(pos) = self.ui.text_position_from_xy(element, &text, x, y) else {
            return;
        };
        let shift = self.shift_key_down();
        let now = self.now();
        if self.chat_panes[i].edit.mouse_down(pos, shift, count, now) {
            self.chat_log_caret_moved(i);
        }
    }

    /// `UIElement_Text::MouseMove` on the chat log holding the pointer capture
    /// (`widgets.md` §4.5.4 item 10; the manager delivers every move to the capture
    /// element, `framework.md` §3.12.2): with the drag bit the caret goes under the
    /// pointer through the door and the band's end follows; then item 11's scroll. The
    /// point may lie outside the box — the hit test clamps to the first / last line.
    pub fn chat_log_mouse_move(&mut self, element: usize) {
        let Some(i) = self.chat_log_pane_of(element) else {
            return;
        };
        if !self.chat_panes[i].edit.dragging {
            return;
        }
        let text = self.chat_panes[i].text();
        let count = self.chat_panes[i].glyphs;
        let (x, y) = self.mouse.cursor;
        let Some(pos) = self.ui.text_position_from_xy(element, &text, x, y) else {
            return;
        };
        let shift = self.shift_key_down();
        let now = self.now();
        if self.chat_panes[i].edit.mouse_move(pos, shift, count, now) {
            self.chat_log_caret_moved(i);
        }
    }

    /// `UIElement_Text::MouseUp` on a chat log (`widgets.md` §4.5.4 item 12, `ui/chat.md`
    /// §5.1.1), reached only by a release whose button is in the element's pressed set
    /// (`Notice::Up` — `pressedHere`). Step 1: with the drag bit, the release point
    /// through the door as a move, then only the drag bit clears — the band stays.
    /// Step 2: the glyph under the release → `InqGlyph` → its tag → `HandleClick` →
    /// `SendNotice_TextTag_IIDStringClick(type, id, name)`, whose one receiver is the
    /// main chat ([`App::recv_notice_text_tag_iid_string_click`]). There is no click
    /// versus drag predicate (item 15): a drag that ends on a name opens the tell, and
    /// the entry taking the focus drops the band.
    pub fn chat_log_mouse_up(&mut self, element: usize) {
        let Some(i) = self.chat_log_pane_of(element) else {
            return;
        };
        let text = self.chat_panes[i].text();
        let count = self.chat_panes[i].glyphs;
        let (x, y) = self.mouse.cursor;
        let pos = self.ui.text_position_from_xy(element, &text, x, y);
        let shift = self.shift_key_down();
        let now = self.now();
        if self.chat_panes[i].edit.mouse_up(pos, shift, count, now) {
            self.chat_log_caret_moved(i);
        }
        // `DID` / `IID` / `IIDEnum` tags fire notices whose `NoticeHandler` defaults are
        // empty and no class overrides: their click does nothing (`chat.md` §5.1.2).
        let Some(name) = pos
            .and_then(|pos| self.chat_panes[i].tag_at(pos))
            .filter(|t| t.format == crate::chatscroll::TagFormat::IidString)
            .map(|t| t.name.clone())
        else {
            return;
        };
        // `TextTag_IIDString::HandleClick` ignores the button; the markup parsed is
        // always a `Tell` (`0x10000001`) tag.
        self.recv_notice_text_tag_iid_string_click(TEXT_TAG_TELL, &name);
    }

    /// `SetCursorPosition` step 4 on chat pane `i`'s log (`widgets.md` §4.5.4 items 4 and
    /// 11), after its caret went through the door: the caret out of view →
    /// `ScrollToPosition(caret)`; then, while the drag bit is set, the pointer re-read and
    /// hit-tested under the NEW scroll, and when that position is in view
    /// `SetCursorPositionFromXY(local, Default)`. No timer: the log scrolls only here.
    fn chat_log_caret_moved(&mut self, i: usize) {
        let wid = self.chat_panes[i].window_id;
        let Some(log) = self.ui.chat_log_of(wid).map(|e| e.log) else {
            return;
        };
        let text = self.chat_panes[i].text();
        let caret = self.chat_panes[i].edit.cursor;
        if self.ui.text_position_in_view(log, &text, caret) {
            return;
        }
        // The re-read below runs whenever the drag bit is set, whether or not the scroll
        // moved (item DF1).
        self.ui.text_scroll_to_position(log, &text, caret);
        if !self.chat_panes[i].edit.dragging {
            return;
        }
        let (x, y) = self.mouse.cursor;
        let Some(pos) = self.ui.text_position_from_xy(log, &text, x, y) else {
            return;
        };
        if self.ui.text_position_in_view(log, &text, pos) {
            let count = self.chat_panes[i].glyphs;
            let shift = self.shift_key_down();
            let now = self.now();
            self.chat_panes[i].edit.set_cursor_position(
                pos,
                ac_ui::edit::CursorFlags::Default,
                shift,
                count,
                now,
            );
        }
    }

    /// `RecalculateGlyphList` on chat pane `i`'s log element `log` (`widgets.md` §4.5.5
    /// item 4): the paper re-published from the pane's glyphs — A·R285's weak clamp, never
    /// `paper − box`. The readers (`IsPositionInView`, `ScrollToPosition`) run it first.
    /// Chat pane `i`'s log text, written into its element (item DD1 stage 2): the runs as
    /// `AppendTextWithFont(text, font 0, type)` left them (`ui/chat.md` §4), a `Tell`
    /// tag's glyphs in the tag colour (§5.1.1). Run after every change to the runs.
    pub fn chat_log_write(&mut self, i: usize) {
        let wid = self.chat_panes[i].window_id;
        let Some(e) = self.ui.chat_log_of(wid) else {
            return;
        };
        let spans = self.chat_panes[i]
            .spans()
            .into_iter()
            .map(|(t, ty, ink)| match ink {
                Some(c) => ac_ui::binding::TextSpan::inked(t, ty, c),
                None => ac_ui::binding::TextSpan::new(t, ty),
            })
            .collect();
        self.ui.gameplay.set_text_spans(e.log, Some(spans));
    }

    /// Every window's entry text, written through (item DD1 stage 2): the draft in the
    /// window the entry is open in, empty in the others.
    pub fn chat_entry_write(&mut self) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let mut w = Vec::new();
        for wid in std::iter::once(MAIN_CHAT_WINDOW_ID).chain(CHAT_WINDOW_IDS) {
            let Some(e) = self.chat_entry_of(wid) else {
                continue;
            };
            let text = if wid == self.chat_window {
                self.draft.clone()
            } else {
                String::new()
            };
            w.push((e, crate::panels::held::Held::Text(Some(text))));
        }
        crate::panels::held::apply(&mut self.ui.gameplay, entry, w);
    }

    pub fn chat_log_relayout(&mut self, i: usize, log: usize) {
        let runs = self.chat_panes[i].runs.clone();
        self.ui.sync_text_scrollable_at(log, &runs);
    }

    /// `BeheadText(n)` → `DeleteSection(0, n, true)`'s caret half on chat pane `i`'s log
    /// (`widgets.md` §4.5.4 item 13): the caret past 0 goes through the door with
    /// `Default` — neither the drag bit nor Shift held is the DROP arm, so the band goes;
    /// a caret AT 0 is untouched and the band stays on its indices. Then the door's
    /// scroll.
    pub fn chat_log_beheaded(&mut self, i: usize, n: usize) {
        if n == 0 {
            return;
        }
        let before = self.chat_panes[i].edit.cursor;
        let count = self.chat_panes[i].glyphs;
        let shift = self.shift_key_down();
        let now = self.now();
        self.chat_panes[i]
            .edit
            .section_deleted(0, n, shift, count, now);
        if before > 0 {
            self.chat_log_caret_moved(i);
        }
    }

    /// Focus LOST on a chat log — `0x2F/0` → `Deselect` (`widgets.md` §4.5.4 items 1 and
    /// 13): whichever body moved the focus (the entry's `TakeFocus`, a press over nothing,
    /// a tell opening), a log that no longer holds it drops its band. Run where focus
    /// moves on a log press and on the UI tick, before the band is drawn or copied.
    pub(crate) fn chat_log_focus_edge(&mut self) {
        let focus = self.ui.gameplay.focus();
        for i in 0..self.chat_panes.len() {
            let log = self
                .ui
                .chat_log_of(self.chat_panes[i].window_id)
                .map(|e| e.log);
            let edit = &mut self.chat_panes[i].edit;
            if log != focus && (edit.selecting || edit.dragging) {
                edit.deselect();
                // §4.5.2 item 6 on LOSS: the band drops with the focus — written now, since
                // the log is no longer id 3's listener (item FT1).
                if let Some(l) = log {
                    let caret = self.ui.gameplay.elements[l].caret;
                    self.ui.gameplay.set_text_look(l, None, caret);
                }
            }
        }
    }

    /// Is `el` one of the chat windows' log Texts?
    pub(crate) fn is_chat_log(&self, el: usize) -> bool {
        self.chat_panes.iter().any(|p| {
            self.ui
                .chat_log_of(p.window_id)
                .is_some_and(|e| e.log == el)
        })
    }

    /// The focused log's message-3 arm (item FT1: a `Text` listener while focused): its band
    /// for `DrawSelf` (§4.5.2's inversion). The log draws no caret (not EDITABLE). The
    /// focus-loss edge is `chat_log_focus_edge`, run with the `0x2F` deliveries.
    pub fn tick_chat_log_band(&mut self, log: usize) {
        for i in 0..self.chat_panes.len() {
            if self
                .ui
                .chat_log_of(self.chat_panes[i].window_id)
                .map(|e| e.log)
                != Some(log)
            {
                continue;
            }
            let band = self.chat_panes[i].edit.selection();
            let el = &self.ui.gameplay.elements[log];
            if el.selection != band {
                let caret = el.caret;
                self.ui.gameplay.set_text_look(log, band, caret);
            }
        }
    }

    /// A key press while a chat log holds the focus (`widgets.md` §4.5.4 item 14): the
    /// log registered map 8 `CopyAndPasteControls` alone (bits `0x5`, not EDITABLE), so
    /// the press is walked over that map; a hit is the Text's `OnAction` — `CopyText`
    /// copies, `CutText` is a copy (not EDITABLE), `PasteText` refuses; every in-band id
    /// is consumed. `Copy` is `GetSelectedText` → the clipboard: the visible glyphs
    /// alone, a bare U+000A between lines, no length test — an EMPTY band blanks the
    /// clipboard; with no band nothing. Answers whether the key was taken.
    pub fn chat_log_key(&mut self, dik: u16) -> bool {
        use ac_ui::edit::{action as a, ActionOutcome};
        let Some(focus) = self.ui.gameplay.focus() else {
            return false;
        };
        let Some(i) = self.chat_log_pane_of(focus) else {
            return false;
        };
        let Some((_, id)) = ac_ui::keymap::walk(
            &self.ui.keymap,
            &[ac_ui::edit::COPY_AND_PASTE_CONTROLS],
            ac_dat::keymap::ControlSpec::new(0, 0, dik),
            self.meta_mode(),
            ac_ui::keymap::activation::DOWN,
            true,
        ) else {
            return false;
        };
        if !matches!(id, a::COPY_TEXT | a::CUT_TEXT | a::PASTE_TEXT) {
            return false;
        }
        self.chat_log_focus_edge();
        let mut text = self.chat_panes[i].text();
        let shift = self.shift_key_down();
        let now = self.now();
        let empty = ac_ui::caret::GlyphList::default();
        let lines = ac_ui::edit::Lines {
            list: &empty,
            h_just: 0,
            box_w: 0,
        };
        let out = self.chat_panes[i]
            .edit
            .on_action(id, &mut text, &lines, shift, false, false, now);
        if let ActionOutcome::ToClipboard(s) = out {
            if let Some(g) = self.gfx.as_ref() {
                crate::play::win32::send_string_to_clipboard(&g.window, &s);
            }
        }
        true
    }

    /// `UICore_Text_select_all_on_gainfocus_mousedown` (0xD1) as the Text's chain
    /// resolves it (`widgets.md` §4.5.4 item 9 step 3).
    fn text_select_all_on_gainfocus(&self, element: usize) -> bool {
        let el = &self.ui.gameplay.elements[element];
        self.ui
            .mp
            .name_id(b"UICore_Text_select_all_on_gainfocus_mousedown")
            .and_then(|n| ac_ui::draw::element_prop(el, ac_ui::draw::effective_state(el, None), n))
            .is_some_and(|v| matches!(v, ac_dat::uilayout::PropValue::Bool(true)))
    }

    /// `UIElement_Text::MouseDown` on a chat entry (`widgets.md` §4.5.3, §4.5.4 item 9),
    /// reached by a `Select` (button 7) press the entry took: when it did NOT have focus
    /// and the entry authors `select_all_on_gainfocus_mousedown` (0xD1) true →
    /// `SelectAll` and stop; otherwise `pos = DeterminePositionFromXY(…)` and the ONE
    /// press body the log uses ([`ac_ui::edit::EditState::mouse_down`]).
    pub fn chat_entry_mouse_down(&mut self, element: usize, had_focus: bool) {
        let Some(entry) = self.chat_entry_of(self.chat_window) else {
            return;
        };
        if element != entry {
            return;
        }
        if !had_focus && self.text_select_all_on_gainfocus(entry) {
            self.set_entry_selected(true);
            return;
        }
        let (x, y) = self.mouse.cursor;
        let draft = self.draft.clone();
        if let Some(pos) = self.ui.text_position_from_xy(entry, &draft, x, y) {
            let count = draft.chars().count();
            let shift = self.shift_key_down();
            let now = self.now();
            let door = self.chat.entry.door;
            self.chat.entry.mouse_down(pos, shift, count, now);
            self.chat_entry_caret_moved(door);
        }
    }

    /// `UIElement_Text::MouseMove` on the chat entry holding the capture (`widgets.md`
    /// §4.5.4 item 10): the same move body as the log's.
    pub fn chat_entry_mouse_move(&mut self, element: usize) {
        if !self.chat.entry.dragging || self.chat_entry_of(self.chat_window) != Some(element) {
            return;
        }
        let (x, y) = self.mouse.cursor;
        let draft = self.draft.clone();
        if let Some(pos) = self.ui.text_position_from_xy(element, &draft, x, y) {
            let count = draft.chars().count();
            let shift = self.shift_key_down();
            let now = self.now();
            let door = self.chat.entry.door;
            self.chat.entry.mouse_move(pos, shift, count, now);
            self.chat_entry_caret_moved(door);
        }
    }

    /// `UIElement_Text::MouseUp` on the chat entry (`widgets.md` §4.5.4 item 12): the
    /// release point through the door while dragging, then only the drag bit clears.
    pub fn chat_entry_mouse_up(&mut self, element: usize) {
        if !self.chat.entry.dragging || self.chat_entry_of(self.chat_window) != Some(element) {
            return;
        }
        let (x, y) = self.mouse.cursor;
        let draft = self.draft.clone();
        let count = draft.chars().count();
        let pos = self.ui.text_position_from_xy(element, &draft, x, y);
        let shift = self.shift_key_down();
        let now = self.now();
        let door = self.chat.entry.door;
        self.chat.entry.mouse_up(pos, shift, count, now);
        self.chat_entry_caret_moved(door);
    }

    /// `gmMainChatUI::RecvNotice_TextTag_IIDStringClick` (§5.1.1): a `Tell` tag and the
    /// main chat's entry NOT focused → `StartTell(name)`; the id is unused. While the
    /// entry is focused a click does nothing.
    pub fn recv_notice_text_tag_iid_string_click(&mut self, tag_type: u32, name: &str) {
        let entry_focused = self.typing && self.chat_window == MAIN_CHAT_WINDOW_ID;
        if tag_type == TEXT_TAG_TELL && !entry_focused {
            self.start_tell(name);
        }
    }

    /// `ChatInterface::StartTell` (§1.1): `@tell %s, `, the cursor after the comma.
    pub fn start_tell(&mut self, name: &str) {
        self.open_entry_with(format!("@tell {name}, "));
    }

    /// A `CommandSetup` row rendered with its variables (`PREFIX`, `TARGET`).
    fn command_setup_string(&self, key: &str, vars: &[(&str, &str)]) -> Option<String> {
        let e = self.ui.strings.get_named(COMMAND_SETUP_TABLE, key)?;
        let hashes: Vec<(u32, String)> = vars
            .iter()
            .map(|(n, v)| {
                (
                    ac_dat::stringtable::compute_str_hash(n.as_bytes()),
                    v.to_string(),
                )
            })
            .collect();
        Some(e.render(|id| {
            hashes
                .iter()
                .find(|(h, _)| *h == id)
                .map(|(_, v)| v.clone())
        }))
    }

    // ---------------------------------------------------------------- §1.2 typing

    /// The keyboard while an editable Text has focus — the chat entry or any other field
    /// (`widgets.md` §4.5.4 item 1; item ED1: ONE route for every editable Text): a press is
    /// matched against the focused Text's two input maps — `EditControls` (7) and
    /// `CopyAndPasteControls` (8) of the live key map (the engine's `0x14000002`
    /// sections), the strictly best binding — and the action goes to the focused Text's
    /// owner: for the chat entry `ChatInterface::OnChildAction`'s eight intercepts, then
    /// the entry's own `OnAction` ([`App::chat_entry_action`]); for any other field its
    /// `OnAction` ([`App::text_field_action`]). The characters the key produced reach that
    /// Text's `CharacterHandler` ([`App::entry_type_char`], [`App::text_field_char`]) while
    /// it still has focus. The OS's auto-repeat fires no action (`framework.md` §3.11.7 item 1);
    /// a held type-4 action repeats on the client's own clock ([`App::tick_key_repeat`],
    /// item KR1); the characters (`WM_CHAR`) repeat at the OS rate (item 7).
    pub fn edit_control_key(&mut self, event: &winit::event::KeyEvent) {
        use winit::keyboard::PhysicalKey;
        if !event.repeat {
            let dik = match event.physical_key {
                PhysicalKey::Code(c) => crate::play::input::dik_of(c),
                _ => None,
            };
            let hit = dik.and_then(|d| {
                ac_ui::keymap::walk(
                    &self.ui.keymap,
                    &[
                        ac_ui::edit::EDIT_CONTROLS,
                        ac_ui::edit::COPY_AND_PASTE_CONTROLS,
                    ],
                    ac_dat::keymap::ControlSpec::new(0, 0, d),
                    self.meta_mode(),
                    ac_ui::keymap::activation::DOWN,
                    true,
                )
            });
            if let Some((map, id)) = hit {
                let target = match self.text_field_focused() {
                    Some(e) => RepeatTarget::Field(e),
                    None => RepeatTarget::ChatEntry,
                };
                self.repeat_target_action(target, id);
                // `framework.md` §3.11.7 item 2: a type-4 action's press starts its state
                // (item KR1); the press itself was the one delivery above.
                let toggle = self
                    .ui
                    .action_map
                    .as_ref()
                    .map_or(3, |am| am.toggle_type(map, id));
                if let Some(d) = dik {
                    let now = self.now();
                    self.key_repeat.press(id, toggle, u32::from(d), now, target);
                }
            }
        }
        if let Some(t) = &event.text {
            for c in t.chars() {
                let c = crate::play::win32::typed_char(c, self.ctrl, self.alt);
                match self.text_field_focused() {
                    Some(e) => self.text_field_char(e, c),
                    None if self.typing => self.entry_type_char(c),
                    None => break,
                }
            }
            // A keystroke's write marks the entry, and `DrawDirtyRegions` draws it on the
            // next frame (`widgets.md` §3.1; item DD1).
        }
    }

    /// The target a press went to, and a repeat of it goes to (`framework.md` §3.11.7
    /// item 3: "the PRESS's callback").
    fn repeat_target_action(&mut self, target: RepeatTarget, id: u32) {
        match target {
            RepeatTarget::Field(e) => self.text_field_action(e, id),
            RepeatTarget::ChatEntry => self.chat_entry_action(id),
        }
    }

    /// `CInputManager::UseTime` (`framework.md` §3.11.7 item 3, item KR1): each held
    /// type-4 action whose next repeat is due sends ONE event to the target that took its
    /// press; the consumer takes one step whatever the event's delta (item 6).
    pub fn tick_key_repeat(&mut self) {
        if self.key_repeat.is_empty() {
            return;
        }
        let now = self.now();
        for ev in self.key_repeat.tick(now, self.key_repeat_timing) {
            self.repeat_target_action(ev.target, ev.action);
        }
    }

    /// One pressed action on the focused entry. `ChatInterface::OnChildAction` (§1.2,
    /// `widgets.md` §4.5.4 item 7) takes `0x1C 0x1D 0x1E 0x1F 0x20 0x21 0x25 0x27` for the
    /// window — Ctrl+Home / Ctrl+End and PgUp / PgDn scroll the LOG, Up / Down walk the
    /// history, Return submits, Esc closes (the draft kept) — and everything else is the
    /// entry Text's `OnAction` (§4.5.4 item 2): plain Home / End move the ENTRY's caret.
    pub fn chat_entry_action(&mut self, id: u32) {
        use ac_ui::edit::{action as a, ActionOutcome};
        let wid = self.chat_window;
        match id {
            a::CURSOR_START_OF_DOCUMENT => self.scroll_log(wid, LogScroll::Top),
            a::CURSOR_END_OF_DOCUMENT => self.scroll_log(wid, LogScroll::End),
            a::CURSOR_PREVIOUS_PAGE => self.scroll_log(wid, LogScroll::PageUp),
            a::CURSOR_NEXT_PAGE => self.scroll_log(wid, LogScroll::PageDown),
            a::CURSOR_PREVIOUS_LINE => {
                let edit = self.chat.history.entry(wid).or_default().up();
                self.apply_history_edit(edit);
            }
            a::CURSOR_NEXT_LINE => {
                let non_empty = !self.draft.is_empty();
                let edit = self.chat.history.entry(wid).or_default().down(non_empty);
                self.apply_history_edit(edit);
            }
            a::ACCEPT_INPUT => self.handle_enter_key(),
            a::ESCAPE_KEY => self.deactivate_chat_entry(),
            _ => {
                let shift = self.shift_key_down();
                let now = self.now();
                let mut text = std::mem::take(&mut self.draft);
                // The entry is `one_line`: one line record over the whole draft.
                let list = ac_ui::caret::GlyphList {
                    advances: vec![0; text.chars().count()],
                    newline: vec![false; text.chars().count()],
                    lines: if text.is_empty() {
                        Vec::new()
                    } else {
                        vec![ac_ui::caret::GlyphLine {
                            index: 0,
                            width: 0,
                            height: 0,
                        }]
                    },
                };
                let lines = ac_ui::edit::Lines {
                    list: &list,
                    h_just: 0,
                    box_w: 0,
                };
                // The entry authors neither `lose_focus_on_accept_input` nor
                // `lose_focus_on_escape` (§4.5.4 item 7: bit `0x1000` is unset).
                let door = self.chat.entry.door;
                let out = self
                    .chat
                    .entry
                    .on_action(id, &mut text, &lines, shift, false, false, now);
                self.draft = text;
                // [DERIVED — SILENT (item CE2)] step 4 runs once, on the action's final text:
                // Backspace passes the door BEFORE its `DeleteChar`; the glyphs left of the
                // caret are the same, only the clamp's extent is one glyph shorter here.
                self.chat_entry_caret_moved(door);
                self.chat_entry_write();
                match out {
                    ActionOutcome::ToClipboard(s) => {
                        if let Some(g) = self.gfx.as_ref() {
                            crate::play::win32::send_string_to_clipboard(&g.window, &s);
                        }
                    }
                    ActionOutcome::Paste => {
                        let clip = self
                            .gfx
                            .as_ref()
                            .and_then(|g| crate::play::win32::get_string_from_clipboard(&g.window));
                        // `Paste` (§4.5.4 item 6): EDITABLE and non-empty → `DeleteSelection`,
                        // `\r\n` → `\n`, then each character through `CharacterHandler` — so
                        // each one runs its own door and step-5 scroll (item CE2).
                        if let Some(clip) =
                            clip.filter(|c| self.chat.entry.editable && !c.is_empty())
                        {
                            let mut text = std::mem::take(&mut self.draft);
                            let door = self.chat.entry.door;
                            self.chat.entry.delete_selection(&mut text, now);
                            self.draft = text;
                            self.chat_entry_caret_moved(door);
                            for c in clip.replace("\r\n", "\n").chars() {
                                self.entry_insert_char(c, now);
                            }
                            self.chat_entry_write();
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// `UIElement_Text::CharacterHandler(c)` on the entry (`widgets.md` §4.5.4 item 5):
    /// the character inserted AT the caret (a band is replaced; control characters,
    /// Tab, Escape and — the entry is `one_line` — newlines refused; the 255 cap trims
    /// the insertion's tail), then the character's broadcast (element message `0x12`):
    /// a SPACE runs `HandleTextReplacements` (§1.3).
    pub fn entry_type_char(&mut self, c: char) {
        let now = self.now();
        self.entry_insert_char(c, now);
        self.chat_entry_write();
        if c == ' ' {
            self.handle_text_replacements();
        }
    }

    /// `ui/chat.md` §3.13 (item CB1): a combat event's line
    /// ([`ac_combat::text::combat_line`], rendered with the event) into the one funnel at
    /// window 0. The four notifications first ask `IsSquelched(0, "", 6)` — the global
    /// squelch of type 6 "Combat" — and print nothing when it holds (§3.13.2 item 3);
    /// the kill / death lines are never gated.
    pub fn combat_text_hears(&mut self, ev: &crate::Event) {
        let crate::Event::CombatEvent {
            line: Some(line), ..
        } = ev
        else {
            return;
        };
        if line.squelch_gated
            && self
                .session
                .chat()
                .type_is_squelched(ac_combat::text::COMBAT_SQUELCH_TYPE)
        {
            return;
        }
        self.add_text_to_scroll(&line.text, line.chat_type, 0);
    }

    /// One line TYPED into the main window's entry, as a keyboard types it —
    /// `EnterChatMode`, the characters through [`App::entry_type_char`], Enter through
    /// [`App::handle_enter_key`] (so an `@word` reaches `DoCommand`, CH2). The tools'
    /// one way to say something: `--chat-line` and the probes' `@teleloc` (item PR1).
    pub fn type_chat_line(&mut self, line: &str) {
        self.enter_chat_mode();
        for c in line.chars() {
            self.entry_type_char(c);
        }
        self.handle_enter_key();
    }

    /// `--chat-line TEXT` (measurement only, `--trace-chat` beside it): once in the
    /// world, each line is typed ([`App::type_chat_line`]) — the first five seconds after
    /// the world is up, then one every two seconds — and the client logs off ten seconds
    /// after the last. The same path a keyboard takes; no second parser.
    ///
    /// Item PR1 (BACKLOG WX3): the schedule is the TOOL's wall clock, not `App::now()` — a
    /// game-clock jump (`@settime`) no longer fires every remaining line at once.
    pub fn run_chat_lines(&mut self) {
        if self.args.chat_lines.is_empty() || self.chat.feed_done {
            return;
        }
        if self.chat.feed_started_at.is_none() && !self.world_up() {
            return;
        }
        let started = *self
            .chat
            .feed_started_at
            .get_or_insert_with(std::time::Instant::now);
        let t = started.elapsed().as_secs_f64();
        let due = 5.0 + 2.0 * self.chat.feed_index as f64;
        if t < due {
            return;
        }
        if self.chat.feed_index < self.args.chat_lines.len() {
            let line = self.args.chat_lines[self.chat.feed_index].clone();
            println!("[chat-line {t:9.3}] typing {line:?}");
            self.type_chat_line(&line);
            self.chat.feed_index += 1;
            return;
        }
        if t - due < 10.0 {
            return;
        }
        self.chat.feed_done = true;
        // Item FX4: the feeder's end is a quit from gameplay — save, `0xF653`, the
        // epilogue's `ExecuteLogOff`, then `LogOffServer`.
        self.quit_from_gameplay();
        for out in self.session.logoff() {
            let _ = crate::play::net::send(&self.socket, out.to, &out.datagram);
        }
        println!("[chat-line {t:9.3}] logged off");
        crate::play::consolelog::exit(0);
    }

    fn apply_history_edit(&mut self, edit: HistoryEdit) {
        match edit {
            HistoryEdit::Keep => {}
            HistoryEdit::Set(t) => self.set_entry_text(t),
            HistoryEdit::Clear => self.set_entry_text(String::new()),
        }
    }

    /// `ScrollToPosition(log, 0 / end)` and `ScrollPage(log, up / down)` on one window's
    /// log element (§1.2) — the Text's own bodies (`widgets.md` §4.5.5 items 3 and 5): the
    /// end lands on exactly `paper − box`, and a page is `ScrollPage`'s width-derived
    /// `max(W − w, w)`, not the bar's track page.
    fn scroll_log(&mut self, wid: u32, how: LogScroll) {
        let Some(e) = self.ui.chat_log_of(wid) else {
            return;
        };
        let text = self
            .chat_panes
            .iter()
            .find(|pn| pn.window_id == wid)
            .map(|pn| pn.text())
            .unwrap_or_default();
        match how {
            LogScroll::Top => {
                self.ui.text_scroll_to_position(e.log, &text, 0);
            }
            LogScroll::End => {
                let count = text.chars().count();
                self.ui.text_scroll_to_position(e.log, &text, count);
            }
            LogScroll::PageUp => {
                self.ui.gameplay.text_scroll_page(e.log, true);
            }
            LogScroll::PageDown => {
                self.ui.gameplay.text_scroll_page(e.log, false);
            }
        }
    }

    // ---------------------------------------------------------------- §1.3 the replacement

    /// `HandleTextReplacements` on a space typed: `/r ` etc. → `@tell <name>,`.
    pub fn handle_text_replacements(&mut self) {
        let chat = self.session.chat();
        let teller = chat.last_teller().map(|(n, _)| n.text().into_owned());
        let monarch = chat.last_monarch_speaker().map(|n| n.text().into_owned());
        let patron = chat.last_patron_speaker().map(|n| n.text().into_owned());
        if let Some(t) = chatcmd::text_replacement(
            &self.draft,
            teller.as_deref(),
            monarch.as_deref(),
            patron.as_deref(),
        ) {
            // The whole entry text replaced, the cursor at the end.
            self.set_entry_text(t);
        }
    }

    // ---------------------------------------------------------------- §1.4 submit

    /// `HandleEnterKey`: the entry must be focused (the typing branch is that test);
    /// unless `StayInChatMode`, close the entry; then `ProcessCommand`.
    pub fn handle_enter_key(&mut self) {
        if !self.typing {
            return;
        }
        let wid = self.chat_window;
        if !self.player_option(STAY_IN_CHAT_MODE) {
            self.deactivate_chat_entry();
        }
        self.process_command(wid);
    }

    /// The Send button `0x10000019` (element message 1 → `ProcessCommand`).
    pub fn chat_send_press(&mut self, element: usize) -> bool {
        if self.ui.gameplay.elements[element].desc.element_id != ac_ui::panels::chat::SEND_BUTTON {
            return false;
        }
        let Some(w) = self.window_root_of(element) else {
            return false;
        };
        let Some(wid) = self.ui.input.window_id_of(&self.ui.gameplay, w) else {
            return false;
        };
        if wid != MAIN_CHAT_WINDOW_ID && !CHAT_WINDOW_IDS.contains(&wid) {
            return false;
        }
        // The button submits the draft the window's entry holds; the draft is one
        // App field, owned by the window whose entry is open.
        if wid != self.chat_window {
            return true;
        }
        self.process_command(wid);
        true
    }

    /// A click on a chat window's new-text indicator `0x1000048C` (`ui/chat.md` §5.1):
    /// the log scrolls to its end.
    pub fn chat_indicator_press(&mut self, element: usize) -> bool {
        let Some(wid) = self
            .ui
            .chat_windows()
            .into_iter()
            .map(|(_, w)| w)
            .find(|&w| {
                self.ui
                    .chat_log_of(w)
                    .and_then(|e| e.indicator)
                    .is_some_and(|i| i == element)
            })
        else {
            return false;
        };
        self.scroll_log(wid, LogScroll::End);
        true
    }

    /// The Maximize button `0x1000046F`'s click (element message 1) →
    /// `gmMainChatUI::HandleMaximizeButton` (`ui/chat.md` §5.3.1) on the window that owns
    /// it: the window's own authored `max_height` / `min_height` (either absent → return);
    /// `P` = the parent's height, `half = P >> 1`; the target y = `y0` when the window is
    /// in the upper half with room below (`y0 + h < P` and `y0 < half`), else `y0 −
    /// half`, then `max(·, 0)`. Not maximised: save `y0` / `h`, the flag, the button
    /// state `0x10000047`, `newH = h + half` clamped so `newY + newH ≤ P`, `ResizeTo(width,
    /// newH)` then `MoveTo(x0, newY)`. Maximised: `m_OldHeight` clamped into `[minH,
    /// maxH]`, `m_OldY` into `[0, P − minH]`, the flag cleared, state `0x10000048`, the
    /// saved box restored. The predicate is the flag alone; the width is never touched.
    pub fn chat_maximize_press(&mut self, element: usize) -> bool {
        if self.ui.gameplay.elements[element].desc.element_id != MAXIMIZE_BUTTON {
            return false;
        }
        let Some(w) = self.window_root_of(element) else {
            return false;
        };
        let bounds = self.ui.input.bounds;
        let word = |app: &App, name: Option<u32>| match name
            .and_then(|n| app.ui.gameplay.elements[w].inq_property(n))
        {
            Some(ac_dat::uilayout::PropValue::Integer(v)) => Some(*v as i32),
            Some(ac_dat::uilayout::PropValue::Enum(v)) => Some(*v as i32),
            _ => None,
        };
        let (Some(max_h), Some(min_h)) =
            (word(self, bounds.max_height), word(self, bounds.min_height))
        else {
            return true;
        };
        let Some(parent) = self.ui.gameplay.elements[w].parent else {
            return true;
        };
        let p = self.ui.gameplay.elements[parent].rect.h;
        let half = p >> 1;
        let before = self.ui.gameplay.elements[w].rect;
        let (x0, y0, width, h) = (before.x, before.y, before.w, before.h);
        let new_y = if y0 + h < p && y0 < half {
            y0
        } else {
            y0 - half
        }
        .max(0);
        let (state, to_y, to_h) = if !self.chat.maximized {
            self.chat.old_y = y0;
            self.chat.old_height = h;
            self.chat.maximized = true;
            let mut new_h = h + half;
            if new_y + new_h > p {
                new_h = p - new_y;
            }
            (MAXIMIZED_STATE, new_y, new_h)
        } else {
            self.chat.old_height = self.chat.old_height.clamp(min_h, max_h.max(min_h));
            self.chat.old_y = self.chat.old_y.clamp(0, (p - min_h).max(0));
            self.chat.maximized = false;
            (RESTORED_STATE, self.chat.old_y, self.chat.old_height)
        };
        self.ui.gameplay.set_state(element, state);
        let wid = self.ui.input.window_id_of(&self.ui.gameplay, w);
        // `gmMainChatUI::ResizeTo` (`widgets.md` §4.5.5 item 8): a log that was at its end
        // stays at its end — the latch, the base resize, `ScrollToPosition(count)` (item TEXT2).
        self.resize_window(w, width, to_h);
        self.ui.gameplay.move_to(w, x0, to_y);
        // `panels.md` §5.3.3's placement writers run as for any move.
        self.record_placement(w);
        if self.args.trace_chat {
            let now = self.ui.gameplay.elements[w].rect;
            println!(
                "[chat] maximize: window {wid:?} P {p} ({}, {}, {}, {}) -> ({}, {}, {}, {}) maximised {} state {state:#010x}",
                before.x, before.y, before.w, before.h, now.x, now.y, now.w, now.h,
                self.chat.maximized
            );
        }
        true
    }

    /// A window's `ResizeTo(width, height)` (item TEXT2). A chat window's is
    /// `ChatInterface::ResizeTo` — `gmMainChatUI::ResizeTo` runs the same three steps around
    /// it (`widgets.md` §4.5.5 item 8): [`App::chat_resize_latch`], the base `ResizeTo` (the
    /// box and §3.6's re-anchor of every child, the log's included), then
    /// [`App::chat_resize_follow`]. Any other window: the base `ResizeTo` alone. Answers the
    /// box the clamp gave.
    pub fn resize_window(&mut self, w: usize, width: i32, height: i32) -> ac_ui::Rect {
        let latch = self.chat_resize_latch(w);
        let r = self
            .ui
            .gameplay
            .resize_to(w, width, height, self.ui.input.bounds);
        self.chat_resize_follow(latch);
        r
    }

    /// `ChatInterface::ResizeTo`'s first step (`widgets.md` §4.5.5 item 8): when window `w` is
    /// a chat window with a log, its id and the log's `IsAtVerticalEnd` (item 1, one of its four
    /// callers — the last glyph in view, never the offset against the travel), read at the box
    /// BEFORE the resize. `None` for any other window.
    pub fn chat_resize_latch(&mut self, w: usize) -> Option<(u32, bool)> {
        let wid = self.ui.input.window_id_of(&self.ui.gameplay, w)?;
        if wid != MAIN_CHAT_WINDOW_ID && !CHAT_WINDOW_IDS.contains(&wid) {
            return None;
        }
        let e = self.ui.chat_log_of(wid)?;
        let text = self
            .chat_panes
            .iter()
            .find(|pn| pn.window_id == wid)
            .map(|pn| pn.text())
            .unwrap_or_default();
        Some((wid, self.ui.text_at_vertical_end(e.log, &text)))
    }

    /// `ChatInterface::ResizeTo`'s last step (`widgets.md` §4.5.5 item 8): **only when the
    /// latch held**, `ScrollToPosition(log, count)` — item 3, which first runs
    /// `RecalculateGlyphList` (the log's resize set the relayout bit, §4.5.7 item 2: the
    /// re-wrap at the NEW width, [`App::chat_log_recalculate`]) and lands on `paper − box` of
    /// the new size. No scroll fraction. A log that was not at its end gets no offset write
    /// here; its re-wrap waits for the next reader or the draw (§4.5.7 item 3).
    pub fn chat_resize_follow(&mut self, latch: Option<(u32, bool)>) {
        let Some((wid, true)) = latch else {
            return;
        };
        let Some(e) = self.ui.chat_log_of(wid) else {
            return;
        };
        let Some(i) = self.chat_panes.iter().position(|pn| pn.window_id == wid) else {
            return;
        };
        self.chat_log_recalculate(i, e.log);
        let text = self.chat_panes[i].text();
        let count = text.chars().count();
        self.ui.text_scroll_to_position(e.log, &text, count);
    }

    /// `RecalculateGlyphList` on chat pane `i`'s log (`widgets.md` §4.5.7 item 1, item
    /// UIFRAME1): the re-wrap runs only while the relayout bit is set — the pane's text
    /// revision, the tree's shape (font / justification) or the log's box changed since the
    /// last wrap (item 2's setters; never the input counter or the frame) — and spends it.
    pub fn chat_log_recalculate(&mut self, i: usize, log: usize) {
        let wid = self.chat_panes[i].window_id;
        let r = self.ui.gameplay.elements[log].rect;
        let key = (
            self.chat_panes[i].rev,
            self.ui.gameplay.structure_rev,
            (r.x, r.y, r.w, r.h),
        );
        if self.chat_paper_keys.get(&wid) == Some(&key) {
            return;
        }
        self.chat_paper_keys.insert(wid, key);
        self.chat_log_relayout(i, log);
    }

    /// `ProcessCommand`: an empty text does nothing at all; else `OnChatCommand(text,
    /// window)`, the history push (whether or not the command succeeded), the clear.
    pub fn process_command(&mut self, wid: u32) {
        let text = std::mem::take(&mut self.draft);
        // `ClearAllText(entry)`: no glyphs, the caret at 0, no band.
        // [DERIVED — SILENT (item CE2)] the caret goes to 0 through the door, so step 4
        // scrolls the entry back to x 0; whether `ClearAllText` resets a bar-less Text's
        // offset is not stated (§4.5.5 item 4's weak clamp is stated for a bound bar).
        self.set_entry_text(String::new());
        if text.is_empty() {
            return;
        }
        self.on_chat_command(&text, wid);
        self.chat.history.entry(wid).or_default().push(&text);
    }

    // ---------------------------------------------------------------- §1.5 OnChatCommand

    /// `ClientCommunicationSystem::OnChatCommand(text, window)`.
    pub fn on_chat_command(&mut self, text: &str, window: u32) {
        // Step 1 (a Decal plugin is offered the line) — item EXT1 seam 5: the host sees the
        // line first and may consume it (`crate::ext::Extensions::chat_line`).
        if self.ext.chat_line(text, window) {
            return;
        }
        // Step 2.
        self.chat.command_source = window;
        self.chat.last_command_line = text.trim().to_string();
        // Step 3.
        match chatcmd::prefix_switch(text) {
            Line::Command(line) => {
                self.chat.last_command_line = line;
                if !self.do_command() {
                    self.chat_failure(0x26, "");
                }
            }
            Line::Plain(plain) => {
                // Step 4: a floaty window has no talk focus and always SAYS.
                if window != 1 && window != MAIN_CHAT_WINDOW_ID {
                    self.public_chat(&plain);
                    return;
                }
                self.plain_text_by_talk_focus(&plain);
            }
        }
    }

    /// §1.5's table: plain text in the main window by `GetTalkFocus()`.
    fn plain_text_by_talk_focus(&mut self, text: &str) {
        let rooms = self.session.chat().rooms().copied();
        match self.chat.talk_focus {
            2 => {
                let target = self.chat.last_speakable_target;
                if target != 0 {
                    self.send_payload(&send::tell_by_id(ac_types::ObjectId(target), text));
                }
            }
            3 => self.broadcast_bit(0x800, text),
            4 => self.broadcast_bit(0x2000, text),
            5 => self.broadcast_bit(0x4000, text),
            6 => self.broadcast_bit(0x1000, text),
            // Focus 7–12 send with the ALLEGIANCE enum and the `HearAllegianceChat`
            // gate — the room id is the right one, the enum and the flag are not
            // (§1.5's quirk, built as stated).
            7..=12 => {
                let room = match (self.chat.talk_focus, rooms) {
                    (7, Some(r)) => r.allegiance(),
                    (8, Some(r)) => r.slot("general").unwrap_or(0),
                    (9, Some(r)) => r.slot("trade").unwrap_or(0),
                    (10, Some(r)) => r.slot("lfg").unwrap_or(0),
                    (11, Some(r)) => r.slot("roleplay").unwrap_or(0),
                    (12, Some(r)) => r.society(),
                    _ => 0,
                };
                let listening = self.player_option(HEAR_ALLEGIANCE_CHAT);
                self.send_turbine_chat(room, 1, text, listening);
            }
            13 => {
                let room = rooms.map_or(0, |r| r.olthoi());
                let olthoi = self.session.is_olthoi();
                self.send_turbine_chat(room, 10, text, olthoi);
            }
            _ => self.public_chat(text),
        }
    }

    fn broadcast_bit(&mut self, channel: u32, text: &str) {
        if let Ok(p) = send::broadcast_on_bit(channel, text) {
            self.send_payload(&p);
        }
    }

    /// `PublicChat` (§1.9): `RemoveTextBetween('*', '*')` then `('<', '>')` over the
    /// line, each bracketed phrase offered to `Pose` and deleted (brackets included)
    /// only when `Pose` returns true; then the trim and `0x0015 Talk` of what is left —
    /// a line that was only `*wave*` sends nothing on `0x0015`.
    pub fn public_chat(&mut self, text: &str) {
        let (after_stars, _) = remove_text_between(text, '*', '*', |phrase| self.pose(phrase));
        let (rest, _) = remove_text_between(&after_stars, '<', '>', |phrase| self.pose(phrase));
        let t = rest.trim();
        if !t.is_empty() {
            self.send_payload(&send::talk(t));
        }
    }

    /// `Pose(text)` (§1.10): `InqChatPoseCommand` over the `ChatPoseTable`
    /// (`0x0E000007`) — the phrase → a command name → two sentences; `string2command`
    /// → a motion id, non-zero → the command issued to the player's `CmdInterp` (the
    /// animation plays locally and goes out through the movement path). **True iff
    /// the id is non-zero.** Then `otherEmote` with `%p` → `his` if `PropertyInt 113
    /// Gender` is 1 else `her`, out as `0x01E1 SoulEmote`; `myEmote` rendered locally
    /// through `HearSoulEmote(0, "You", myEmote)` → `You <myEmote>` at type `0xC`.
    fn pose(&mut self, phrase: &str) -> bool {
        let Some((command, emote)) = self
            .ui
            .chat_poses
            .as_ref()
            .and_then(|t| t.inq_chat_pose_command(phrase))
            .map(|(c, e)| (c.to_string(), e.clone()))
        else {
            return false;
        };
        // §1.10 step 1 — what a miss does (A·R294): only the `CmdInterp` call and the return
        // value are gated on the id; steps 2 and 3 run on the table hit alone — the
        // `SoulEmote` goes out and the `You …` line prints, no animation, no error line.
        let id = ac_physics::command::string2command(&command).filter(|id| *id != 0);
        if self.args.trace_chat {
            println!(
                "[chat {:9.3}] pose {phrase:?} -> {command} {:#010x}",
                self.now(),
                id.unwrap_or(0)
            );
        }
        // The key's own entry (`physics/movement.md` §3.9.2 (c): `Pose` builds the same struct
        // and calls the same `HandleKeyboardCommand`): the take-back, the posture rules, an
        // action's stop-first, the refusal lines, one `0xF61C` (two for an action).
        if let Some(id) = id {
            self.set_motion_key(id);
        }
        if !emote.other_emote.is_empty() {
            let male = self
                .session
                .player_properties()
                .and_then(|p| p.ints.get(&crate::panels::prop_ints::GENDER).copied())
                == Some(1);
            let pronoun = if male { "his" } else { "her" };
            let other = emote.other_emote.replace("%p", pronoun);
            self.send_payload(&send::soul_emote(&other));
        }
        if !emote.my_emote.is_empty() {
            let ev = ChatEvent::HearSoulEmote {
                sender_id: 0,
                sender_name: PString::new("You"),
                text: PString::new(&emote.my_emote),
            };
            if let Received::Line(l) = self.session.chat_mut().receive(&ev, Audible::InRange) {
                if let Some(sc) = &l.scroll {
                    let (text, ty, w) = (sc.text.clone(), sc.chat_type, sc.window);
                    self.add_text_to_scroll(&text, ty, w);
                }
            }
        }
        // `Pose` returns true iff the id is non-zero (§1.10 step 1): a miss leaves the
        // `*phrase*` in the line, to be `Talk`ed as well (§1.9).
        id.is_some()
    }

    /// `SendTurbineChat(roomId, ChatTypeEnum, text, listening)` (§1.11): steps 1–5 as
    /// stated. Step 5 is [`Session::send_turbine_chat`] — one `0xF7DE` REQUEST 3/2 on
    /// queue 4 (`messages-outbound.md` §3.12.11); nothing is printed on success (the
    /// player's own line arrives as the server's EVENT echo, §3.9).
    fn send_turbine_chat(
        &mut self,
        room: u32,
        chat_enum: u32,
        text: &str,
        listening: bool,
    ) -> bool {
        if !self.chat.table.turbine_chat || room == 0 {
            self.chat_reply("Turbine chat is not available.\n", 0);
            return true;
        }
        if !listening {
            let name = turbine_room_name(chat_enum);
            self.chat_failure(0x551, name);
            return true;
        }
        // Step 3: a spoofed `<tell:` tag — nothing sent, nothing printed.
        if !is_message_safe(text) {
            return false;
        }
        // Step 4: `IsMessageSpam(0)` (§1.11, A·R293): 32-bit integers in whole `time()`
        // seconds (`Timer::get_real_time`, `physics/frame.md` §3.3). The stamp moves on
        // every check; the session's first check (old stamp 0) only stamps; otherwise
        // `count + 1 − (now − old)`, clamped at 0; `> 0` is spam.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i32);
        let old = std::mem::replace(&mut self.chat.last_spam_check, now);
        if old != 0 {
            let count = self
                .chat
                .spam_count
                .wrapping_add(1)
                .wrapping_sub(now.wrapping_sub(old));
            self.chat.spam_count = count.max(0);
        }
        if old != 0 && self.chat.spam_count > 0 {
            // The `%d` is the immediate 0 pushed beside the literal; nothing reads the
            // count here, so every refusal prints `0s` (§1.11 step 4).
            self.chat_reply(
                &format!("You must wait {}s before communicating again!", 0),
                0,
            );
            return false;
        }
        // Step 5: the 12-byte `TurbineChatBlob` `{own id, 0, chat_enum}` and
        // `CSendToTurbineRoomByID`; a false return prints the room's display name.
        let (step, sent) = self.session.send_turbine_chat(room, text, chat_enum);
        let _ = self.emit(&step);
        if self.args.trace_chat {
            println!(
                "[chat {:9.3}] turbine send room {room:#x} enum {chat_enum} {text:?} -> {}",
                self.now(),
                if sent { "0xF7DE 3/2" } else { "no chat client" }
            );
        }
        if !sent {
            let name = turbine_room_name(chat_enum);
            self.chat_reply(
                &format!(
                    "Failed to send text to channel: {name}
"
                ),
                0,
            );
        }
        sent
    }

    // ---------------------------------------------------------------- §1.7 DoCommand

    /// `DoCommand` over `m_strLastCommandLine`: the table lookup, the handler, the two
    /// fallbacks. `false` = the caller prints `That is not a valid command.`
    pub fn do_command(&mut self) -> bool {
        let line = self.chat.last_command_line.clone();
        let Some((word, argv)) = chatcmd::split_command(&line) else {
            // An empty line → return false, nothing happens (the caller's failure
            // line is what a false return prints; an EMPTY line prints nothing).
            return true;
        };
        let row = self.chat.table.lookup(&word).copied();
        match row.and_then(|r| r.func) {
            Some(handler) => self.run_handler(handler, &word, &argv),
            None => {
                // Not found, or a null `func`: the channel-alias fallback, else SAID.
                if self.do_channel_command(&word, &argv) {
                    return true;
                }
                self.send_payload(&send::talk(&line));
                true
            }
        }
    }

    /// `DoChannelCommand`: the command word resolved through `GetChannelID`; a channel
    /// other than `0x400 Help` with `argc ≥ 1` → `0x0147 ChannelBroadcast(channel,
    /// JoinArgs(argv))`.
    fn do_channel_command(&mut self, word: &str, argv: &[String]) -> bool {
        let channel = channel_id(word);
        if channel == 0 || channel == 0x400 || argv.is_empty() {
            return false;
        }
        self.broadcast_bit(channel, &chatcmd::join_args(argv));
        true
    }

    // ---------------------------------------------------------------- §1.8 DoHelp

    fn do_help(&mut self, argv: &[String]) -> bool {
        if argv.is_empty() {
            let (note, block) = chathelp::overview();
            self.chat_reply(&note, 0);
            self.chat_reply(&block, 0);
            return true;
        }
        let name = argv[0].trim_start_matches(['/', '@']);
        let row = self.chat.table.lookup(name).copied();
        // The out string is SEEDED; a body appends to it, `HelpMessageTypes` alone
        // replaces it (§2.9). A true return prints the Note, then the out string.
        let out = match row.and_then(|r| r.help) {
            Some(chathelp::HelpKind::MessageTypes) => Some(self.message_types_text()),
            Some(kind) => chathelp::help_output(kind, name, HelpType::Detailed)
                .map(|text| format!("{}{text}", chathelp::HELP_SEED)),
            None => None,
        };
        match out {
            Some(text) => {
                self.chat_reply(chathelp::HELP_NOTE, 0);
                self.chat_reply(&text, 0);
            }
            None => self.chat_error("Unknown command"),
        }
        true
    }

    /// `GetListofSquelchChannels`' text — `@messagetypes` (row 87) and
    /// `HelpMessageTypes` (§2.9) print the same line.
    fn message_types_text(&self) -> String {
        let names: Vec<&str> = SQUELCHABLE
            .iter()
            .filter_map(|t| chat_type_name(*t))
            .collect();
        format!("Squelch channels are as follows:\n  {}\n", names.join(", "))
    }

    // ---------------------------------------------------------------- §2 the handlers

    fn run_handler(&mut self, h: Handler, word: &str, argv: &[String]) -> bool {
        let argc = argv.len();
        let joined = chatcmd::join_args(argv);
        match h {
            Handler::Help => self.do_help(argv),
            Handler::Allegiance => self.do_allegiance(argv),
            Handler::AllegianceBroadcast => {
                self.broadcast_bit(0x200_0000, &joined);
                true
            }
            Handler::AllegianceHometown => {
                if argc > 0 {
                    self.chat_error("This command takes no arguments!");
                    return true;
                }
                self.send_payload(&ActionPayload::Allegiance(
                    AllegianceAction::RecallAllegianceHometown,
                ));
                true
            }
            Handler::Motd => {
                self.do_motd(argv);
                true
            }
            Handler::Speaker => {
                self.chat_reply(
                    "This command is no longer in use, please see @allegiance officer.\n",
                    0,
                );
                true
            }
            Handler::StupidChannelHack => {
                if argc == 0 {
                    self.chat_error("You must specify the text you wish to broadcast!");
                    return true;
                }
                self.do_channel_command(word, argv)
            }
            Handler::JoinChat => self.do_join_leave(argv, true),
            Handler::LeaveChat => self.do_join_leave(argv, false),
            Handler::ChatToggle => {
                if argc != 1 {
                    self.chat_error("Please specify if you want chat text on or off.");
                    return true;
                }
                match argv[0].to_ascii_lowercase().as_str() {
                    "on" => self.send_payload(&send::modify_global_squelch(false, 2)),
                    "off" => self.send_payload(&send::modify_global_squelch(true, 2)),
                    _ => self.chat_error("Please specify on or off."),
                }
                true
            }
            Handler::NoTell => {
                if argc != 1 {
                    self.chat_error("Please specify if you want tells on or off.");
                    return true;
                }
                let add = !argv[0].eq_ignore_ascii_case("off");
                self.send_payload(&send::modify_global_squelch(add, 3));
                true
            }
            Handler::Reply => {
                if joined.is_empty() {
                    self.chat_error("You must specify the text you wish to say!");
                    return true;
                }
                match self.session.chat_mut().reply(&joined) {
                    Some(p) => self.send_payload(&p),
                    None => self.chat_error("Someone must @tell you first!"),
                }
                true
            }
            Handler::ReTell => {
                if joined.is_empty() {
                    return true;
                }
                match self.session.chat().retell(&joined) {
                    Some(p) => self.send_payload(&p),
                    None => self.chat_error("You must first provide a name using @tell"),
                }
                true
            }
            Handler::Say => {
                if joined.is_empty() {
                    self.chat_error("You must specify the text you wish to say!");
                    return true;
                }
                self.public_chat(&joined);
                true
            }
            Handler::Tell => {
                // `JoinArgsAsName`: the words re-joined; the split at the first comma is
                // `do_tell`'s; a comma at index 0 is "no name".
                if joined.starts_with(',') {
                    self.chat_error("Use comma after the name for targeted chat.");
                    return true;
                }
                match self.session.chat_mut().tell(&joined) {
                    Ok(p) => self.send_payload(&p),
                    Err(r) => {
                        if let Some(m) = r.message() {
                            self.chat_error(m);
                        }
                    }
                }
                true
            }
            Handler::Afk => self.do_afk(argv),
            Handler::Consent => self.do_consent(argv),
            Handler::Corpse => {
                self.do_corpse();
                true
            }
            Handler::Die => {
                if argc > 0 {
                    self.chat_error(
                        "Please see @help die for more information on how to use this command.",
                    );
                    return true;
                }
                self.raise_die_confirmation();
                true
            }
            Handler::Lifestone => self.recall(argv, "lifestone", InteractAction::TeleToLifestone),
            Handler::Marketplace => {
                self.recall(argv, "marketplace", InteractAction::TeleToMarketplace)
            }
            Handler::Permit => {
                self.do_permit(argv);
                true
            }
            Handler::PkArena => self.recall(argv, "pkarena", InteractAction::TeleToPKArena),
            Handler::PklArena => self.recall(argv, "pklarena", InteractAction::TeleToPKLArena),
            Handler::Emote => {
                if !joined.is_empty() {
                    self.send_payload(&send::emote(&joined));
                }
                true
            }
            Handler::EmoteList => {
                self.chat_reply(chathelp::EMOTE_LIST, 0);
                true
            }
            Handler::FillComponents => {
                self.do_fillcomps(argv);
                true
            }
            Handler::LoadFile => {
                self.do_load_file(argv);
                true
            }
            Handler::Friends => {
                self.do_friends(argv);
                true
            }
            Handler::FriendsAdd => {
                let mut v = vec!["add".to_string()];
                v.extend_from_slice(argv);
                self.do_friends(&v);
                true
            }
            Handler::FriendsRemove => {
                let mut v = vec!["remove".to_string()];
                v.extend_from_slice(argv);
                self.do_friends(&v);
                true
            }
            Handler::House => {
                self.do_house(argv);
                true
            }
            Handler::HouseAvailableList => {
                self.do_hslist(argv);
                true
            }
            Handler::HouseRecall => {
                if argc > 0 {
                    self.chat_error(
                        "Please see @help House for more information on how to use this command",
                    );
                    return true;
                }
                self.send_interact(InteractAction::TeleToHouse);
                true
            }
            Handler::MansionRecall => {
                self.send_interact(InteractAction::TeleToMansion);
                true
            }
            Handler::Squelch => self.do_squelch(argv, true),
            Handler::UnSquelch => self.do_squelch(argv, false),
            Handler::MessageTypes => {
                let text = self.message_types_text();
                self.chat_reply(&text, 0);
                true
            }
            // `0x01C2 QueryAge(0)` / `0x01C4 QueryBirth(0)` (`messages-outbound.md`
            // §3.20.4); the PSR arm (the selected player's age) is not ours to reach.
            Handler::Age => {
                self.send_payload(&ActionPayload::QueryAge { target: 0 });
                true
            }
            Handler::Birth => {
                self.send_payload(&ActionPayload::QueryBirth { target: 0 });
                true
            }
            Handler::Day => {
                let on = !self.atmos.lscape_time.always_daylight;
                self.atmos.lscape_time.set_day(on);
                self.set_option(PERSISTENT_AT_DAY, on);
                self.chat_error(if on {
                    "Let there be light!"
                } else {
                    "Normality has been restored."
                });
                true
            }
            Handler::Endurance => {
                self.chat_reply(chathelp::ENDURANCE, 0);
                true
            }
            Handler::FrameRate => {
                if argc > 0 {
                    self.chat_error("Unexpected arguments to @framerate");
                    return true;
                }
                // `fShowFramerate` toggled and sent (`world/envcell.md` §3.13.2.2
                // 'The meter itself').
                self.do_frame_rate();
                true
            }
            Handler::Loc => {
                if argc > 0 {
                    self.chat_error("Unexpected arguments to @loc");
                    return true;
                }
                // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create
                // `DoLoc` finds no `player` and returns handled with no line.
                let Some(p) = self.body_position() else {
                    return true;
                };
                if p.objcell.raw() == 0 {
                    self.chat_reply("Not in valid cell!", 0);
                } else {
                    let loc = crate::debugline::Loc::from_position(&p);
                    self.chat_reply(&format!("Your location is: {loc}\n"), 0);
                }
                true
            }
            Handler::PkLite => self.recall(argv, "pklite", InteractAction::EnterPKLite),
            Handler::RenderOption => self.do_render_option(argv),
            Handler::Version => {
                if argc > 0 {
                    self.chat_error("Unexpected arguments to @version");
                    return true;
                }
                if self.chat.table.turbine_chat {
                    self.chat_reply("Using Turbine Chat.\n", 0);
                }
                // Item PUB3: `%s` is the version line, `acre <semver> (<sha>[+dirty])`.
                let v = crate::debugline::VERSION;
                self.chat_reply(&format!("Client version {v}\n"), 0);
                true
            }
            Handler::SaveUi | Handler::LoadUi => {
                let which = if h == Handler::SaveUi {
                    "saveui"
                } else {
                    "loadui"
                };
                if argc >= 2 {
                    self.chat_error(&format!("Please use @help {which} for proper usage."));
                    return true;
                }
                // The length word counts the NUL and must not exceed 0x10: 15 characters
                // is the longest accepted (§2's CONTRADICTION note, A·R310).
                let name = argv.first().map_or("", |n| n.as_str());
                if crate::layoutfile::name_too_long(name) {
                    self.chat_error("The file name must be 16 characters or less.");
                    return true;
                }
                // `SendNotice_SaveUI` / `LoadUI` → `gmGamePlayUI`'s `SaveScreenLayout` /
                // `LoadScreenLayout` (`ui/panels.md` §5.3.8): no name is `UI-Default`.
                if h == Handler::SaveUi {
                    self.save_screen_layout(name);
                } else {
                    self.load_screen_layout(name);
                }
                true
            }
            Handler::SaveAutoUi | Handler::LoadAutoUi => {
                if argc > 0 {
                    let which = if h == Handler::SaveAutoUi {
                        "saveautoui"
                    } else {
                        "loadautoui"
                    };
                    self.chat_error(&format!("Please use @help {which} for proper usage."));
                    return true;
                }
                // `SendNotice_SaveUI("#auto")` / `LoadUI("#auto")` (`ui/panels.md` §5.3.8).
                if h == Handler::SaveAutoUi {
                    self.save_screen_layout(crate::layoutfile::AUTO);
                } else {
                    self.load_screen_layout(crate::layoutfile::AUTO);
                }
                true
            }
            Handler::LockUi => {
                if argc > 0 {
                    self.chat_error("Please use @help lockui for proper usage.");
                    return true;
                }
                self.toggle_lock_ui();
                true
            }
            Handler::Clear => {
                let all = argv.first().is_some_and(|a| a.eq_ignore_ascii_case("all"));
                let window = if all { 0 } else { self.chat.command_source };
                self.clear_chat_buffer(window);
                true
            }
            Handler::Filter => self.do_filter(argv, true),
            Handler::UnFilter => self.do_filter(argv, false),
            Handler::SetOutput => {
                self.do_set_output(argv);
                true
            }
            Handler::Title => {
                self.do_title(&joined);
                true
            }
            Handler::ChannelIndex => {
                self.send_payload(&send::channel_index());
                true
            }
            Handler::ChannelList => {
                match argv.first() {
                    None => self.chat_error("Please specify the channel name."),
                    Some(name) => {
                        if let Ok(p) = send::channel_list(name) {
                            self.send_payload(&p);
                        }
                    }
                }
                true
            }
            Handler::ChannelOn | Handler::ChannelOff => {
                let Some(name) = argv.first() else {
                    self.chat_error("Please specify the channel name.");
                    return true;
                };
                let r = if h == Handler::ChannelOn {
                    send::channel_on(name)
                } else {
                    send::channel_off(name)
                };
                match r {
                    Ok(p) => self.send_payload(&p),
                    Err(_) => self.chat_failure(1058, ""),
                }
                true
            }
            Handler::TurbineChat(room_enum) => {
                if argc == 0 {
                    return false;
                }
                let rooms = self.session.chat().rooms().copied();
                let (room, listening) = match room_enum {
                    1 => {
                        let r = rooms.map_or(0, |r| r.allegiance());
                        if r == 0 {
                            self.chat_failure(0x414, "");
                            return true;
                        }
                        (r, self.player_option(HEAR_ALLEGIANCE_CHAT))
                    }
                    2 => (
                        rooms.and_then(|r| r.slot("general")).unwrap_or(0),
                        self.player_option(0x23),
                    ),
                    3 => (
                        rooms.and_then(|r| r.slot("trade")).unwrap_or(0),
                        self.player_option(0x24),
                    ),
                    4 => (
                        rooms.and_then(|r| r.slot("lfg")).unwrap_or(0),
                        self.player_option(0x25),
                    ),
                    5 => (
                        rooms.and_then(|r| r.slot("roleplay")).unwrap_or(0),
                        self.player_option(0x26),
                    ),
                    6 => (rooms.map_or(0, |r| r.society()), self.player_option(0x2E)),
                    _ => (rooms.map_or(0, |r| r.olthoi()), self.session.is_olthoi()),
                };
                self.send_turbine_chat(room, room_enum, &joined, listening);
                true
            }
        }
    }

    /// The five argument-less recalls (§2 rows 57–67, 98): args → the help line.
    fn recall(&mut self, argv: &[String], name: &str, action: InteractAction) -> bool {
        if !argv.is_empty() {
            self.chat_error(&format!(
                "Please see @help {name} for more information on how to use this command."
            ));
            return true;
        }
        self.send_interact(action);
        true
    }

    fn do_motd(&mut self, argv: &[String]) {
        let action = match argv.first().map(|a| a.to_ascii_lowercase()).as_deref() {
            None => AllegianceAction::QueryMotd,
            Some("set") => AllegianceAction::SetMotd {
                motd: ac_proto::PString::new(&chatcmd::join_args(&argv[1..])),
            },
            Some("clear") => AllegianceAction::ClearMotd,
            Some(_) => AllegianceAction::QueryMotd,
        };
        self.send_payload(&ActionPayload::Allegiance(action));
    }

    /// `@join` / `@leave <Allegiance|General|Trade|LFG|Roleplay|Society|Soc>` → the
    /// matching `SetHear*Chat` (an auto-save option: a changed bit sends `0x0005` at
    /// once, §2 row 32 as corrected by A·R239); anything else → false.
    fn do_join_leave(&mut self, argv: &[String], on: bool) -> bool {
        let Some(tag) = argv.first() else {
            return false;
        };
        let ordinal = match tag.to_ascii_lowercase().as_str() {
            "allegiance" => HEAR_ALLEGIANCE_CHAT,
            "general" => 0x23,
            "trade" => 0x24,
            "lfg" => 0x25,
            "roleplay" => 0x26,
            "society" | "soc" => 0x2E,
            _ => return false,
        };
        self.set_option(ordinal, on);
        true
    }

    /// `DoAFK` (§2 row 51, `messages-outbound.md` §3.12.4).
    fn do_afk(&mut self, argv: &[String]) -> bool {
        let currently = self
            .session
            .player_id()
            .and_then(|p| self.session.qualities().get(p.0))
            .and_then(|o| {
                o.qualities
                    .base
                    .props
                    .bools
                    .get(&AFK_PROPERTY_BOOL)
                    .copied()
            })
            .is_some_and(|v| v != 0);
        match argv.first().map(|a| a.to_ascii_lowercase()).as_deref() {
            None | Some("on") => {
                if let Ok(p) = send::set_afk_mode(true, currently) {
                    self.send_payload(&p);
                }
            }
            Some("off") => {
                if let Ok(p) = send::set_afk_mode(false, currently) {
                    self.send_payload(&p);
                }
            }
            Some("msg") => {
                let text = chatcmd::join_args(&argv[1..]);
                self.send_payload(&send::set_afk_message(&text));
                let shown = if text.trim().is_empty() {
                    "New AFK message set: I am currently away from the keyboard.".to_string()
                } else {
                    format!("New AFK message set: {}", text.trim())
                };
                self.chat_reply(&shown, 0);
            }
            Some(_) => return false,
        }
        true
    }

    /// `DoConsent` (§2 row 53): `on`/`off` are the option; `who`/`clear`/`remove` are
    /// `0x0217` / `0x0216` / `0x0218` (`messages-outbound.md` §3.20.4).
    fn do_consent(&mut self, argv: &[String]) -> bool {
        match argv.first().map(|a| a.to_ascii_lowercase()).as_deref() {
            Some("on") => {
                self.set_option(ACCEPT_LOOT_PERMITS, true);
                self.chat_reply(
                    "You can now accept corpse looting permissions from other players.\n",
                    0,
                );
            }
            Some("off") => {
                self.set_option(ACCEPT_LOOT_PERMITS, false);
                self.chat_reply(
                    "You are no longer accepting corpse looting permissions from other players.\n",
                    0,
                );
            }
            Some("who") => self.send_payload(&ActionPayload::DisplayPlayerConsentList),
            Some("clear") => self.send_payload(&ActionPayload::ClearPlayerConsentList),
            // §2.10: the name is the REST of the line (`JoinArgsAsName`).
            Some("remove") => match chatcmd::join_args_as_name(&argv[1..]) {
                name if name.is_empty() => {
                    self.chat_error("Please specify a person to remove from your consent list.")
                }
                name => self.send_payload(&ActionPayload::RemoveFromPlayerConsentList {
                    name: ac_proto::PString::new(&name),
                }),
            },
            _ => self.chat_error("Please specify a valid consent command."),
        }
        true
    }

    /// `DoCorpse` (§2 row 54): the player's `PropertyPosition 0x0E` cell id through
    /// `LandDefs::CellidToCoordinateString` (§2.8).
    fn do_corpse(&mut self) {
        let cell = self
            .session
            .player_id()
            .and_then(|p| self.session.qualities().get(p.0))
            .and_then(|o| {
                o.qualities
                    .base
                    .props
                    .positions
                    .get(&LAST_OUTSIDE_DEATH)
                    .map(|p| p.objcell.raw())
            });
        match cell.and_then(cellid_to_coordinate_string) {
            Some(s) => self.chat_reply(
                &format!("The last time you died outside, your corpse was located at ({s}).\n"),
                0,
            ),
            None => self.chat_reply(
                "We're sorry, but we have no record of your last outside corpse location.\n",
                0,
            ),
        }
    }

    /// `@die` (§2 row 56): the confirmation dialog; Yes → `0x0279 Suicide`.
    fn raise_die_confirmation(&mut self) {
        if self.chat.die_confirm.is_some() {
            return;
        }
        let req = ac_ui::dialog::DialogRequest::confirmation(
            "Do you really want to kill your character? You may drop items and accrue a vitae penalty.",
        )
        .queued_on(ac_ui::dialog::NON_QUEUED);
        match self.make_dialog(req) {
            Ok(ctx) => {
                self.chat.die_confirm = Some(ctx);
                self.ui.fit_dialog(&mut self.dialogs, ctx);
            }
            Err(e) => println!("@die dialog: {e:?}"),
        }
    }

    /// The chat dialogs' answers (`DieDialogCallback`, the two abandon callbacks). Returns
    /// whether the context was one of ours.
    pub fn chat_dialog_result(&mut self, context: u32, yes: bool) -> bool {
        if self.chat.die_confirm == Some(context) {
            self.chat.die_confirm = None;
            if yes {
                self.send_interact(InteractAction::Suicide);
            }
            return true;
        }
        if let Some((ctx, stage)) = self.chat.abandon_confirm {
            if ctx == context {
                self.chat.abandon_confirm = None;
                // §2.7: `HouseAbandonDialogCallback_First` — Yes raises dialog B;
                // `_Second` — Yes sends `0x021F`. No (or absent) at either → nothing.
                if yes {
                    match stage {
                        1 => self.raise_abandon_confirmation(2),
                        _ => self.send_interact(InteractAction::AbandonHouse),
                    }
                }
                return true;
            }
        }
        false
    }

    /// `Handle_Character__QueryAgeResponse` (§3.10.1): ONE line at type 0, window 0 (by
    /// the windows' filters); the age verbatim.
    pub fn query_age_response(&mut self, name: &str, age: &str) {
        let text = if name.is_empty() {
            format!("You have played for {age}.\n")
        } else {
            format!("{name} has played for {age}.\n")
        };
        self.add_text_to_scroll(&text, 0, 0);
    }

    /// `@house abandon`'s dialogs (§2.7): `0x8E` = 1 (confirmation) and `0xC5` = the
    /// text, nothing else — default queue, not modal, not topmost, Yes / No labels.
    fn raise_abandon_confirmation(&mut self, stage: u8) {
        let text = if stage == 1 {
            "Do you really want to abandon your house? Any items in the house (on hooks or in storage) will stay with the house, and you will lose access to them."
        } else {
            "Are you absolutely certain you wish to abandon your house? Click yes only if you are sure!"
        };
        let req = ac_ui::dialog::DialogRequest::confirmation(text);
        match self.make_dialog(req) {
            Ok(ctx) => {
                self.chat.abandon_confirm = Some((ctx, stage));
                self.ui.fit_dialog(&mut self.dialogs, ctx);
            }
            Err(e) => println!("@house abandon dialog: {e:?}"),
        }
    }

    /// `DoPermit` (§2 row 63): `add` / `remove <name>` → `0x0219` / `0x021A`
    /// (`messages-outbound.md` §3.20.4).
    fn do_permit(&mut self, argv: &[String]) {
        let add = match argv.first().map(|a| a.to_ascii_lowercase()).as_deref() {
            Some("add") => true,
            Some("remove") => false,
            _ => return self.chat_error("Please specify a valid permit command."),
        };
        // §2.10: the name is the REST of the line (`JoinArgsAsName`).
        let name = chatcmd::join_args_as_name(&argv[1..]);
        if name.is_empty() {
            return self.chat_error("Please specify a person for the permit command.");
        }
        let name = ac_proto::PString::new(&name);
        self.send_payload(&if add {
            ActionPayload::AddPlayerPermission { name }
        } else {
            ActionPayload::RemovePlayerPermission { name }
        });
    }

    /// `DoFillComponents` (§2 row 73): the §2.6 parse and its senders (`0x0224`,
    /// `messages-outbound.md` §3.20.4; `@fillcomps clear` = `(0, −1)`).
    fn do_fillcomps(&mut self, argv: &[String]) {
        // Items CP1 / CP2 — `ui/chat.md` §2.6, `panels.md` §6.4.3.
        self.do_fillcomps_parse(argv);
    }

    /// `DoLoadFile` (§2 row 74): `fopen(name, "rt")`; each line (≤ 1023 chars) with
    /// `%DATE%` → `strftime("%Y-%m-%d-%a")`, echoed to the source window (type 0), then
    /// `OnChatCommand(line, window 0)`.
    fn do_load_file(&mut self, argv: &[String]) {
        let Some(name) = argv.first() else {
            self.chat_error("You must provide a file name.");
            return;
        };
        let Ok(text) = std::fs::read_to_string(name) else {
            self.chat_error(&format!("Cannot open file {name}"));
            return;
        };
        let date = local_date_stamp();
        let source = self.chat.command_source;
        for raw in text.lines() {
            let line: String = raw
                .chars()
                .take(1023)
                .collect::<String>()
                .replace("%DATE%", &date);
            self.chat.command_source = source;
            self.chat_reply(&format!("{line}\n"), 0);
            self.on_chat_command(&line, 0);
        }
        self.chat.command_source = source;
    }

    /// `DoFriends` (§2 row 75) → the friends panel's notices (`panels.md` §6.30, FR1).
    fn do_friends(&mut self, argv: &[String]) {
        self.friends_command(argv);
    }

    /// `DoHouse` (§2 row 78; `messages-outbound.md` §3.17.5 owns the senders).
    fn do_house(&mut self, argv: &[String]) {
        let miss = "Please see @help House for more information on how to use this command";
        let sub = argv.first().map(|a| a.to_ascii_lowercase());
        let arg2 = argv.get(1).map(|a| a.to_ascii_lowercase());
        let name = |i: usize| argv.get(i).map(|s| ac_proto::PString::new(s));
        let action = match (sub.as_deref(), arg2.as_deref()) {
            (Some("open"), _) => InteractAction::SetOpenHouseStatus { open: 1 },
            (Some("close"), _) => InteractAction::SetOpenHouseStatus { open: 0 },
            (Some("recall"), _) | (Some("re"), _) => InteractAction::TeleToHouse,
            (Some("mansion_recall"), _) | (Some("ma"), _) | (Some("alleg_recall"), _) => {
                InteractAction::TeleToMansion
            }
            (Some("storage"), Some("add")) => match name(2) {
                Some(c) => InteractAction::ChangeStoragePermission {
                    character: c,
                    permission: 1,
                },
                None => return self.chat_error(miss),
            },
            (Some("storage"), Some("remove")) => match argv.get(2).map(String::as_str) {
                Some("-all") => InteractAction::RemoveAllStoragePermission,
                Some(c) => InteractAction::ChangeStoragePermission {
                    character: ac_proto::PString::new(c),
                    permission: 0,
                },
                None => return self.chat_error(miss),
            },
            (Some("storage"), Some("remove_all")) => InteractAction::RemoveAllStoragePermission,
            (Some("storage"), Some("add_allegiance")) => {
                InteractAction::ModifyAllegianceStoragePermission { allow: 1 }
            }
            (Some("storage"), Some("remove_allegiance")) => {
                InteractAction::ModifyAllegianceStoragePermission { allow: 0 }
            }
            (Some("storage"), Some("list")) | (Some("storage"), Some("show")) => {
                InteractAction::RequestFullGuestList
            }
            (Some("boot"), Some("-all")) | (Some("boot"), Some("boot_all")) => {
                InteractAction::BootEveryone
            }
            (Some("boot"), Some(_)) => InteractAction::BootSpecificHouseGuest {
                character: name(1).expect("checked"),
            },
            (Some("guest"), Some("add")) => match name(2) {
                Some(c) => InteractAction::AddPermanentGuest { character: c },
                None => return self.chat_error(miss),
            },
            (Some("guest"), Some("remove")) => match name(2) {
                Some(c) => InteractAction::RemovePermanentGuest { character: c },
                None => return self.chat_error(miss),
            },
            (Some("guest"), Some("remove_all")) => InteractAction::RemoveAllPermanentGuests,
            (Some("guest"), Some("list")) | (Some("guest"), Some("show")) => {
                InteractAction::RequestFullGuestList
            }
            (Some("guest"), Some("add_allegiance")) => {
                InteractAction::ModifyAllegianceGuestPermission { allow: 1 }
            }
            (Some("guest"), Some("remove_allegiance")) => {
                InteractAction::ModifyAllegianceGuestPermission { allow: 0 }
            }
            (Some("abandon"), _) => {
                // §2.7: dialog A now; its Yes raises B, B's Yes sends `0x021F`. No line.
                if self.chat.abandon_confirm.is_none() {
                    self.raise_abandon_confirmation(1);
                }
                return;
            }
            (Some("available"), _) => return self.do_hslist(&argv[1..]),
            (Some("hooks"), Some("on")) => InteractAction::SetHooksVisibility { visible: 1 },
            (Some("hooks"), Some("off")) => InteractAction::SetHooksVisibility { visible: 0 },
            _ => return self.chat_error(miss),
        };
        self.send_interact(action);
    }

    /// `DoHouseAvailableList` (§2 row 80).
    fn do_hslist(&mut self, argv: &[String]) {
        let house_type = match argv.first().map(|a| a.to_ascii_lowercase()).as_deref() {
            Some("apartment") => 4,
            Some("cottage") => 1,
            Some("villa") => 2,
            Some("mansion") => 3,
            _ => {
                self.chat_error(
                    "Please see @help hslist for more information on how to use this command",
                );
                return;
            }
        };
        // §2.7: `DoHouseAvailableList`'s four compares → `HouseType` (§3.17.9).
        self.send_interact(InteractAction::ListAvailableHouses { house_type });
    }

    /// `DoSquelch` / `DoUnSquelch` (§2 rows 85–86): no args → the listing (§2.5, CH3's
    /// item 12 — STOP); else `ProcessSquelchArgs` (`messages-outbound.md` §3.12.3):
    /// `-reply`, `-account`, `-<chat type name>`, then the name.
    fn do_squelch(&mut self, argv: &[String], add: bool) -> bool {
        if argv.is_empty() {
            // `DoSquelchQuery` (§2.5): the listing, type 0, to the source window.
            let text = squelch_query_text(self.session.chat().squelch().database());
            self.chat_reply(&text, 0);
            return true;
        }
        let mut reply = false;
        let mut account = false;
        // `@squelch <name>` squelches "all messages" (§2.3): the wildcard, 1 All.
        let mut chat_type: u32 = 1;
        let mut name: Option<String> = None;
        for a in argv {
            if let Some(flag) = a.strip_prefix('-') {
                match flag.to_ascii_lowercase().as_str() {
                    "reply" => reply = true,
                    "account" => account = true,
                    other => match chat_type_from_name(other) {
                        Some(t) => chat_type = t,
                        None => {
                            self.chat_reply(
                                &format!("\"{flag}\" is not a valid squelch category."),
                                0,
                            );
                            return true;
                        }
                    },
                }
            } else {
                name = Some(a.clone());
            }
        }
        if reply {
            match self.session.chat().last_teller() {
                Some((n, _)) => name = Some(n.text().into_owned()),
                None => {
                    self.chat_error(
                        "A player must @tell you before you can squelch them with this command.",
                    );
                    return true;
                }
            }
        }
        let Some(name) = name else {
            self.chat_error("You have not specified a squelch target.");
            return true;
        };
        let payload = if account {
            send::modify_account_squelch(add, &name)
        } else {
            send::modify_character_squelch(add, ac_types::ObjectId(0), &name, chat_type)
        };
        self.send_payload(&payload);
        true
    }

    /// `DoFilter` / `DoUnFilter` (§2 rows 109–110): `PerformGlobalSquelchMod`.
    /// `DoRenderOption` → `SmartBox::HandleRenderOption` → `GraphicsOptions::HandleRenderOption`
    /// (§2.11, A·R379): the body reads `argv` as if `argv[0]` were the command word, so the
    /// option is the SECOND argument and the value the THIRD. Every step-3/4 line is the error
    /// out-string (`0x1A`, printed first); only the usage is the message (type 0). `false` (no
    /// option, or `usage`) is `DoCommand`'s *That is not a valid command.* after it. The three
    /// option words compare by `_stricmp` and the value is the CRT's wrapping `atoi`
    /// (§2.11, A·R480 — `chatcmd::atoi`), so `RADIUS` matches and `4294967301` reads 5.
    fn do_render_option(&mut self, argv: &[String]) -> bool {
        const USAGE: &str = "Usage:\n@render <option> <value>\n  radius #        : set landscape radius (between 5 and 25)\n  fov #           : set field of view (between 10 and 160)\n";
        let argc = argv.len();
        let (err, msg, handled): (&str, &str, bool) =
            if argc < 2 || argv[1].eq_ignore_ascii_case("usage") {
                ("", USAGE, false)
            } else if argv[1].eq_ignore_ascii_case("radius") {
                match argv.get(2).map(|v| chatcmd::atoi(v) as u32) {
                    None => ("Must specify a radius", "", true),
                    Some(n @ 5..=25) => {
                        // `UIPreferences::ModifyPreference(Render_LandscapeDrawDistance, n)`.
                        self.config_apply("Render.LandscapeDrawDistance", Value::U32(n));
                        ("Landscape radius set", "", true)
                    }
                    Some(_) => ("Radius must be between 5 and 25", "", true),
                }
            } else if argv[1].eq_ignore_ascii_case("fov") {
                match argv.get(2).map(|v| chatcmd::atoi(v) as u32) {
                    None => ("Must specify a field of view", "", true),
                    Some(n @ 10..=160) => {
                        // `ModifyPreference(Render_FieldOfView, (float)n)`.
                        self.config_apply("Render.FieldOfView", Value::F32(n as f32));
                        ("Field of view set", "", true)
                    }
                    Some(_) => ("Field of view must be between 10 and 160", "", true),
                }
            } else {
                ("", "", true)
            };
        if !err.is_empty() {
            self.chat_error(err);
        }
        if !msg.is_empty() {
            self.chat_reply(msg, 0);
        }
        handled
    }

    fn do_filter(&mut self, argv: &[String], add: bool) -> bool {
        let Some(first) = argv.first() else {
            // `DoGlobalSquelchQuery` (§2.5): the global entry's listing, type 0.
            let text = global_squelch_query_text(self.session.chat().squelch().database());
            self.chat_reply(&text, 0);
            return true;
        };
        let Some(flag) = first.strip_prefix('-') else {
            self.chat_error("You must specify a valid message type prefixed by a dash.");
            return true;
        };
        match flag.to_ascii_lowercase().as_str() {
            "account" | "reply" => {
                self.chat_error("Incorrect usage, use @help for proper arguements.");
            }
            other => match chat_type_from_name(other) {
                Some(t) => self.send_payload(&send::modify_global_squelch(add, t)),
                None => self.chat_reply(&format!("\"{flag}\" is not a valid squelch category."), 0),
            },
        }
        true
    }

    /// `DoSetOutput` (§6): `@log` closes; `@log <name>` opens `name` (`.txt` appended to
    /// a name with no extension) with `fopen(name, "a+")` in the working directory.
    fn do_set_output(&mut self, argv: &[String]) {
        if argv.is_empty() {
            if self.chat_funnel.log_file.is_some() {
                let name = self.chat_log_name.clone();
                self.chat_funnel.log_file = None;
                self.chat_reply(&format!("Chat log {name} closed.\n"), 0);
                self.chat_reply("Chat output now directed only to the screen.\n", 0);
            } else {
                self.chat_reply("Please specify a file to append chat messages to.\n", 0);
            }
            return;
        }
        let mut name = chatcmd::join_args(argv);
        if !name.contains('.') {
            name.push_str(".txt");
        }
        self.chat_log_name = name.clone();
        // A previous log is closed silently first.
        self.chat_funnel.log_file = None;
        match std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .read(true)
            .open(&name)
        {
            Ok(f) => {
                self.chat_funnel.log_file = Some(f);
                self.chat_reply(
                    &format!(
                        "Copying chat to {name}.  Run command again with no arguments to turn off logging.\n"
                    ),
                    0,
                );
            }
            Err(_) => self.chat_reply(&format!("Failed to redirect to file {name}!\n"), 0),
        }
    }

    /// `DoTitle` (§2 row 112): from a floaty window only; ≤ 99 chars; the title Text
    /// and `Option_Placement_Title` in the PlayerModule.
    fn do_title(&mut self, text: &str) {
        let wid = self.chat.command_source;
        if wid == 1 || wid == MAIN_CHAT_WINDOW_ID {
            self.chat_reply("This command must be issued from a popup chat window.", 0);
            return;
        }
        if text.is_empty() {
            self.chat_error("You must provide a new title for the window.");
            return;
        }
        if text.chars().count() > 99 {
            self.chat_error("Window title length cannot exceed 100 characters.");
            return;
        }
        self.ui.set_chat_window_title(wid, text);
        self.chat.titles.insert(wid, text.to_string());
        self.mark_module_dirty();
    }

    /// `@clear` → `SendNotice_ClearChatBuffer(window)`: every window whose id matches,
    /// or all for 0 (§5.1).
    fn clear_chat_buffer(&mut self, window: u32) {
        for i in 0..self.chat_panes.len() {
            let wid = self.chat_panes[i].window_id;
            if window != 0 && wid != window {
                continue;
            }
            self.chat_panes[i].clear();
            if let Some(e) = self.ui.chat_log_of(wid) {
                self.ui.sync_text_scrollable_at(e.log, &[]);
            }
            self.chat_log_write(i);
        }
    }

    /// `DoAllegiance` (§2 row 5): the sub-commands, each the stated sender; the error arms
    /// are §2.11's (A·R379) — `false` is `DoCommand`'s *That is not a valid command.*
    fn do_allegiance(&mut self, argv: &[String]) -> bool {
        let help = "Please see @help Allegiance for more information on how to use this command.";
        let actual = "Please specify an actual name.";
        let member = "Please specify the name of an allegiance member.";
        let sub = argv.first().map(|a| a.to_ascii_lowercase());
        let a2 = argv.get(1).map(|a| a.to_ascii_lowercase());
        let name_at = |i: usize| argv.get(i).map(|s| s.to_string());
        let ps = |s: &str| ac_proto::PString::new(s);
        let action: AllegianceAction = match sub.as_deref() {
            Some("boot") => {
                let (account, name) = match a2.as_deref() {
                    Some("-account") => (1, name_at(2)),
                    _ => (0, name_at(1)),
                };
                let Some(name) = name else {
                    self.chat_error("Please specify an actual name.");
                    return true;
                };
                self.chat_reply(
                    &format!(
                        "Attempting to boot {name}{}...\n",
                        if account == 1 { " (Account)" } else { "" }
                    ),
                    0,
                );
                AllegianceAction::BreakAllegianceBoot {
                    character: ps(&name),
                    account,
                }
            }
            Some("info") => match name_at(1) {
                Some(n) => AllegianceAction::AllegianceInfoRequest { character: ps(&n) },
                None => {
                    self.chat_error(actual);
                    return true;
                }
            },
            Some("chat") => match a2.as_deref() {
                Some("on") => {
                    self.set_option(HEAR_ALLEGIANCE_CHAT, true);
                    return true;
                }
                Some("off") => {
                    self.set_option(HEAR_ALLEGIANCE_CHAT, false);
                    return true;
                }
                Some("kick") => match name_at(2) {
                    Some(n) => {
                        let reason = if argv.len() > 3 {
                            chatcmd::join_args(&argv[3..])
                        } else {
                            "No reason given.".to_string()
                        };
                        AllegianceAction::AllegianceChatBoot {
                            character: ps(&n),
                            reason: ps(&reason),
                        }
                    }
                    None => {
                        self.chat_error("Please specify the name of an allegiance member.");
                        return true;
                    }
                },
                Some("gag") | Some("ungag") => match name_at(2) {
                    Some(n) => AllegianceAction::AllegianceChatGag {
                        character: ps(&n),
                        gagged: u32::from(a2.as_deref() == Some("gag")),
                    },
                    None => {
                        self.chat_error(actual);
                        return true;
                    }
                },
                None => {
                    self.chat_error(help);
                    return true;
                }
                // §2.11: `chat` + an unknown word returns false.
                Some(_) => return false,
            },
            Some("broadcast") | Some("br") => {
                // §2.11: no text returns false.
                if argv.len() < 2 {
                    return false;
                }
                self.broadcast_bit(0x200_0000, &chatcmd::join_args(&argv[1..]));
                return true;
            }
            Some("ban") => match a2.as_deref() {
                Some("list") => AllegianceAction::ListAllegianceBans,
                // §2.11: the name is tested BEFORE `add` / `remove` is compared — any word
                // but `list` with no name prints the name line; a named unknown word is false.
                _ => match name_at(2) {
                    None => {
                        self.chat_error(actual);
                        return true;
                    }
                    Some(n) => match a2.as_deref() {
                        Some("add") => AllegianceAction::AddAllegianceBan { character: ps(&n) },
                        Some("remove") => {
                            AllegianceAction::RemoveAllegianceBan { character: ps(&n) }
                        }
                        _ => return false,
                    },
                },
            },
            Some("officer") => match a2.as_deref() {
                Some("list") | None => AllegianceAction::ListAllegianceOfficers,
                Some("clear") => AllegianceAction::ClearAllegianceOfficers,
                Some("remove") => match name_at(2) {
                    Some(n) => AllegianceAction::RemoveAllegianceOfficer { character: ps(&n) },
                    None => {
                        self.chat_error(member);
                        return true;
                    }
                },
                Some("set") | Some("add") => {
                    // §2 row 5 / §2.11 (A·R379): `NextArg` → `strtol` (base 0; a missing or
                    // non-numeric word is 0) → `JoinArgsAsName` — the LEVEL first, then the
                    // rest of the line is the name; the level is judged before the name.
                    let level = chatcmd::strtol_base0(argv.get(2).map_or("", String::as_str));
                    if !(1..=3).contains(&level) {
                        self.chat_error(
                            "Please specify a valid officer level as a number between 1 and 3. Check the game help files for more information on officer levels.",
                        );
                        return true;
                    }
                    let n = chatcmd::join_args_as_name(argv.get(3..).unwrap_or(&[]));
                    if n.is_empty() {
                        self.chat_error(member);
                        return true;
                    }
                    AllegianceAction::SetAllegianceOfficer {
                        character: ps(&n),
                        level: level as u32,
                    }
                }
                // §2.11: an unknown word returns false.
                Some(_) => return false,
            },
            Some("title") => match a2.as_deref() {
                Some("list") | None => AllegianceAction::ListAllegianceOfficerTitles,
                Some("clear") => AllegianceAction::ClearAllegianceOfficerTitles,
                Some("set") => {
                    let level = argv.get(2).and_then(|l| l.parse::<u32>().ok());
                    match level {
                        Some(l) if (1..=3).contains(&l) && argv.len() > 3 => {
                            AllegianceAction::SetAllegianceOfficerTitle {
                                level: l,
                                title: ps(&chatcmd::join_args(&argv[3..])),
                            }
                        }
                        _ => {
                            self.chat_error(
                                "Please specify a valid officer level as a number between 1 and 3.",
                            );
                            return true;
                        }
                    }
                }
                Some(_) => return false,
            },
            // §2.11: `@allegiance hometown` ignores any further words — the *takes no
            // arguments* test is rows 8–9's `DoAllegianceHometown` only.
            Some("hometown") | Some("ho") => AllegianceAction::RecallAllegianceHometown,
            Some("motd") => {
                self.do_motd(&argv[1..]);
                return true;
            }
            Some("name") => match a2.as_deref() {
                None => AllegianceAction::QueryAllegianceName,
                Some("set") => AllegianceAction::SetAllegianceName {
                    name: ps(&chatcmd::join_args(&argv[2..])),
                },
                Some("clear") => AllegianceAction::ClearAllegianceName,
                Some(_) => return false,
            },
            Some("lock") => {
                use ac_social::allegiance::LockAction as L;
                let lock = |l: L| AllegianceAction::DoAllegianceLockAction { action: l.value() };
                match a2.as_deref() {
                    Some("on") => lock(L::OnLock),
                    Some("off") => lock(L::OffLock),
                    Some("toggle") => lock(L::ToggleLock),
                    Some("check") | None => lock(L::CheckLock),
                    Some("bypass") => match argv.get(2).map(String::as_str) {
                        None => lock(L::CheckApproved),
                        Some("clear") => lock(L::ClearApproved),
                        Some(n) => {
                            AllegianceAction::SetAllegianceApprovedVassal { character: ps(n) }
                        }
                    },
                    Some("clear") => lock(L::ClearApproved),
                    Some(_) => return false,
                }
            }
            Some("house") => {
                use ac_social::allegiance::HouseAction as Hs;
                let third = argv.get(2).map(|a| a.to_ascii_lowercase());
                let act = match (a2.as_deref(), third.as_deref()) {
                    (None, _) => Hs::CheckStatus,
                    (Some("guest"), Some("open")) => Hs::GuestOpen,
                    (Some("guest"), Some("close")) => Hs::GuestClose,
                    (Some("storage"), Some("open")) => Hs::StorageOpen,
                    (Some("storage"), Some("close")) => Hs::StorageClose,
                    _ => return false,
                };
                AllegianceAction::DoAllegianceHouseAction {
                    action: act.value(),
                }
            }
            _ => {
                self.chat_error(help);
                return true;
            }
        };
        self.send_payload(&ActionPayload::Allegiance(action));
        true
    }
}

/// How a key moves the log (§1.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogScroll {
    Top,
    End,
    PageUp,
    PageDown,
}

/// `ChannelSystem::GetGlobalChannelName(enum)` — the ten static room display names
/// (§1.11), for `HandleFailureEvent(0x551)`.
fn turbine_room_name(chat_enum: u32) -> &'static str {
    match chat_enum {
        1 => "Allegiance",
        2 => "General",
        3 => "Trade",
        4 => "LFG",
        5 => "Roleplay",
        6 => "Society",
        7 => "Celestial Hand",
        8 => "Eldrytch Web",
        9 => "Radiant Blood",
        10 => "Olthoi",
        _ => "",
    }
}

/// `LandDefs::CellidToCoordinateString` (§2.8): the cell id's lcoord through
/// `(l − 1024)·0.1 + 0.5`, printed `%.1f%s, %.1f%s` — N/S first, a space after the comma,
/// no letter on an exact zero. `None` = the "no record" line.
/// [DERIVED — an indoor id (low word ≥ `0x100`) or low word 0: retail formats two unwritten
/// stack words (§2.8, undefined); ours prints the "no record" line instead.]
pub fn cellid_to_coordinate_string(cell: u32) -> Option<String> {
    let low = cell & 0xFFFF;
    if low == 0 || low >= 0x100 {
        return None;
    }
    let x = ((cell >> 21) & 0x7F8) + ((low - 1) >> 3);
    let y = (((cell >> 16) & 0xFF) << 3) + ((cell - 1) & 7);
    let axis = |l: u32| (l as f64 - 1024.0) * 0.1 + 0.5;
    let letter = |v: f64, neg: &'static str, pos: &'static str| {
        if v < 0.0 {
            neg
        } else if v > 0.0 {
            pos
        } else {
            ""
        }
    };
    let (fx, fy) = (axis(x), axis(y));
    Some(format!(
        "{:.1}{}, {:.1}{}",
        fy.abs(),
        letter(fy, "S", "N"),
        fx.abs(),
        letter(fx, "W", "E")
    ))
}

/// `strftime("%Y-%m-%d-%a")` of the local wall clock (§2 row 74).
fn local_date_stamp() -> String {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (y, m, d, _, _, _) = crate::panels::launched::local_time(unix);
    // Zeller's congruence on the civil date, 0 = Sunday.
    let (yy, mm) = if m < 3 { (y - 1, m + 12) } else { (y, m) };
    let k = yy % 100;
    let j = yy / 100;
    let h = (d as i64 + (13 * (mm as i64 + 1)) / 5 + k + k / 4 + j / 4 + 5 * j) % 7;
    let dow = ((h + 6) % 7) as usize;
    let names = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    format!("{y:04}-{m:02}-{d:02}-{}", names[dow])
}

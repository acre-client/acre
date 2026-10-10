//! The edit control — `ui/widgets.md` §4.5.2 items 4–6 (the caret's box, colour and
//! blink) and §4.5.4 (A·R234: the keys, the one door `SetCursorPosition`, the insertion
//! rule, the selection, the deletes and the clipboard).
//!
//! ONE body for every Text a key or a click edits: the state is `UIElement_Text`'s
//! caret and band members, and every caret change goes through
//! [`EditState::set_cursor_position`] — the door the spec says fifteen call sites share.
//! The text itself is the caller's (`&mut String`, one glyph per `char`); the Text
//! element's draw reads the band ([`EditState::selection`]) and the caret
//! ([`EditState::caret_drawn`]) off this state. The clipboard is the caller's too
//! (`Device::SendStringToClipboard` / `GetStringFromClipboard` are the OS's).

use crate::caret::GlyphList;

/// `TextDefs::Direction` (§4.5.4 item 2): the immediates `OnAction`'s arms push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Home = 0,
    End = 1,
    LineHome = 2,
    LineEnd = 3,
    PageUp = 4,
    PageDown = 5,
    WordLeft = 6,
    WordRight = 7,
    Left = 8,
    Right = 9,
    Up = 0xA,
    Down = 0xB,
}

/// `CursorMovementFlags` (§4.5.4 item 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorFlags {
    Default = 0,
    SelectText = 1,
    DontSelectText = 2,
}

/// The EditControls / CopyAndPasteControls action ids (`0x2200002B`, §4.5.4 item 1).
pub mod action {
    pub const CURSOR_CHAR_LEFT: u32 = 0x16;
    pub const CURSOR_CHAR_RIGHT: u32 = 0x17;
    pub const CURSOR_WORD_LEFT: u32 = 0x18;
    pub const CURSOR_WORD_RIGHT: u32 = 0x19;
    pub const CURSOR_START_OF_LINE: u32 = 0x1A;
    pub const CURSOR_END_OF_LINE: u32 = 0x1B;
    pub const CURSOR_START_OF_DOCUMENT: u32 = 0x1C;
    pub const CURSOR_END_OF_DOCUMENT: u32 = 0x1D;
    pub const CURSOR_PREVIOUS_LINE: u32 = 0x1E;
    pub const CURSOR_NEXT_LINE: u32 = 0x1F;
    pub const CURSOR_PREVIOUS_PAGE: u32 = 0x20;
    pub const CURSOR_NEXT_PAGE: u32 = 0x21;
    pub const COPY_TEXT: u32 = 0x22;
    pub const CUT_TEXT: u32 = 0x23;
    pub const PASTE_TEXT: u32 = 0x24;
    pub const ACCEPT_INPUT: u32 = 0x25;
    pub const DELETE_KEY: u32 = 0x26;
    pub const ESCAPE_KEY: u32 = 0x27;
    pub const BACKSPACE_KEY: u32 = 0x28;
}

/// The two input maps `RegisterInputMaps` adds for a focused editable Text (§4.5.4 item
/// 1, `types/enums.md` §11.3): `EditControls` and `CopyAndPasteControls`.
pub const EDIT_CONTROLS: u32 = 7;
pub const COPY_AND_PASTE_CONTROLS: u32 = 8;

/// `Timer::INVALID_TIME` — both blink stamps' constructor seed (§4.5.2 item 6).
pub const INVALID_TIME: f64 = -1.0;

/// What one `OnAction` arm asks of the caller, beyond the state it changed here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionOutcome {
    /// The arm ran on the state and the text (or did nothing); consumed.
    Done,
    /// `Copy()` / `Cut()`: `Device::SendStringToClipboard(text)`.
    ToClipboard(String),
    /// `Paste()`: the caller reads `Device::GetStringFromClipboard` and hands the text
    /// to [`EditState::paste`].
    Paste,
    /// `AcceptInput` with `lose_focus_on_accept_input`, or `EscapeKey` with
    /// `lose_focus_on_escape`: `RelinquishFocus`.
    RelinquishFocus,
    /// `CursorPreviousPage` / `CursorNextPage`: `ScrollPage(up)` on the element's own
    /// scrollable, then `DeterminePositionFromXY(0, 0)` → [`EditState::set_cursor_position`].
    /// The scroll is the caller's (the tree owns it); `true` = down.
    Page(bool),
    /// Not an in-band id: the action is not the widget's.
    NotMine,
}

/// The two `m_filter` functions retail has (§4.5.4 item 5a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFilter {
    /// `NumberInputFilter` @ `0x663F0`: `isdigit(ch)` — `0`–`9`. (For a unit above `0xFF`
    /// the CRT's answer is unread; the ASCII digits are what it accepts.)
    Number,
}

impl InputFilter {
    /// Whether the filter lets `c` through.
    pub fn accepts(self, c: char) -> bool {
        match self {
            InputFilter::Number => c.is_ascii_digit(),
        }
    }
}

/// `Glyph::IsWhiteSpace` (§4.5.4 item 3): exactly U+0009, U+000D and U+0020 — a `\n` is
/// word material to the walk, and so is punctuation.
pub fn is_white_space(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{D}' | ' ')
}

/// `GlyphList::FindPrevWord(caret)`: walk `0..caret` with `inSpace` seeded TRUE; a
/// non-whitespace glyph seen while `inSpace` is a word start; the last one wins, 0 with
/// none.
pub fn find_prev_word(text: &[char], caret: usize) -> usize {
    let mut in_space = true;
    let mut start = 0;
    for (i, &c) in text.iter().enumerate().take(caret) {
        if is_white_space(c) {
            in_space = true;
        } else if in_space {
            start = i;
            in_space = false;
        }
    }
    start
}

/// `GlyphList::FindNextWord(caret)`: from `caret` forward with `seenSpace` FALSE; the
/// first non-whitespace glyph after a whitespace one; none → the count.
pub fn find_next_word(text: &[char], caret: usize) -> usize {
    let mut seen_space = false;
    for (i, &c) in text.iter().enumerate().skip(caret) {
        if is_white_space(c) {
            seen_space = true;
        } else if seen_space {
            return i;
        }
    }
    text.len()
}

/// The line layout `MoveCursor`'s line and up/down arms read: the Text's glyph list (its
/// line records) and `CalcJustification`'s inputs.
pub struct Lines<'a> {
    pub list: &'a GlyphList,
    pub h_just: u32,
    pub box_w: i32,
}

impl Lines<'_> {
    /// `FindCurrentLine`: the last line record starting at or before `pos`; 0 with none.
    fn current_line(&self, pos: usize) -> usize {
        self.list
            .lines
            .iter()
            .rposition(|l| l.index <= pos)
            .unwrap_or(0)
    }

    /// `CalcJustification`'s horizontal offset of line `line` (§4.5.1).
    fn just(&self, line: usize) -> i32 {
        let w = self.list.lines.get(line).map_or(0, |l| l.width);
        // §4.5.1 (item LK1): `MAX(paper width, W)` less both margins.
        let box_w = self
            .list
            .lines
            .iter()
            .map(|l| l.width)
            .max()
            .unwrap_or(0)
            .max(self.box_w);
        crate::text::just_offset(self.h_just, box_w, w)
    }

    /// `FindPixelsFromPos`: the advances from the line's first glyph to `pos`.
    fn pixels_from_pos(&self, line: usize, pos: usize) -> i32 {
        let from = self.list.lines.get(line).map_or(0, |l| l.index);
        self.list.advances[from.min(pos)..pos.min(self.list.count())]
            .iter()
            .sum()
    }
}

/// A `UIElement_Text`'s edit members (§4.5.2, §4.5.4): the caret (`m_nCursorPos`
/// `+0x640`), the band (`m_nSelectionStart` / `m_nSelectionEnd`, bits `0x80` a selection
/// exists and `0x40` dragging), the blink (bit `0x200`, `m_lastCursorMoveTime` `+0x6E0`,
/// `m_lastFlashFlipTime` `+0x6E8`) and the authored bits it reads (EDITABLE `0x01`,
/// `one_line` `0x02`, SELECTABLE `0x04`, `max_chars`).
#[derive(Debug, Clone, PartialEq)]
pub struct EditState {
    pub editable: bool,
    pub one_line: bool,
    pub selectable: bool,
    /// `m_nMaxCharacters` — the constructor's `0xFFFF` unless `max_chars` is authored.
    pub max_chars: usize,
    pub cursor: usize,
    pub selecting: bool,
    pub dragging: bool,
    pub sel_start: usize,
    pub sel_end: usize,
    /// Bit `0x200` — the constructor's `0x300` seed sets it.
    pub caret_bit: bool,
    pub last_cursor_move_time: f64,
    pub last_flash_flip_time: f64,
    /// `m_filter` (`+0x6A0`, §4.5.4 item 5a): consulted once, in `CharacterHandler`'s
    /// printable arm; `false` refuses the character. Constructor-NULL; four installers
    /// in retail (`NumberInputFilter` on the split-stack box, item ED2).
    pub filter: Option<InputFilter>,
    /// How many times the caret has gone through `SetCursorPosition` (wrapping) — the owner
    /// compares it across an operation to run the door's step 4 (`ScrollToPosition` when
    /// the caret is out of view), which needs the laid-out glyphs this state does not hold
    /// (§4.5.4 item 4; item CE2).
    pub door: u32,
}

impl Default for EditState {
    fn default() -> EditState {
        EditState::new(false, false, false, 0xFFFF)
    }
}

impl EditState {
    /// The constructor's members with the authored bits.
    pub fn new(editable: bool, one_line: bool, selectable: bool, max_chars: usize) -> EditState {
        EditState {
            editable,
            one_line,
            selectable,
            max_chars,
            cursor: 0,
            selecting: false,
            dragging: false,
            sel_start: 0,
            sel_end: 0,
            caret_bit: true,
            last_cursor_move_time: INVALID_TIME,
            last_flash_flip_time: INVALID_TIME,
            filter: None,
            door: 0,
        }
    }

    /// `GetSelection` (§4.5.2): the two endpoints in ascending order while bit `0x80`
    /// is set.
    pub fn selection(&self) -> Option<(usize, usize)> {
        self.selecting.then(|| {
            (
                self.sel_start.min(self.sel_end),
                self.sel_start.max(self.sel_end),
            )
        })
    }

    /// `SetSelectionStart(pos)`: clamped to the count, and the end COLLAPSED onto it.
    pub fn set_selection_start(&mut self, pos: usize, count: usize) {
        self.sel_start = pos.min(count);
        self.sel_end = self.sel_start;
    }

    /// `SetSelectionEnd(pos)`, clamped.
    pub fn set_selection_end(&mut self, pos: usize, count: usize) {
        self.sel_end = pos.min(count);
    }

    /// `SelectAll` (§4.5.2): refused unless SELECTABLE; bit `0x80`, then the start
    /// (which collapses) and only then the end.
    pub fn select_all(&mut self, count: usize) -> bool {
        if !self.selectable {
            return false;
        }
        self.selecting = true;
        self.set_selection_start(0, count);
        self.set_selection_end(count, count);
        true
    }

    /// `Deselect` / `SetSelecting(false)`: bits `0x80|0x40` off, both endpoints 0.
    pub fn deselect(&mut self) {
        self.selecting = false;
        self.dragging = false;
        self.sel_start = 0;
        self.sel_end = 0;
    }

    /// `SetCursorPosition(pos, flags)` (§4.5.4 item 4) — the one door. `shift` is
    /// `ShiftKeyDown()`. Steps 4 (scroll into view) and 7 (the redraw) are the caller's.
    pub fn set_cursor_position(
        &mut self,
        pos: usize,
        flags: CursorFlags,
        shift: bool,
        count: usize,
        now: f64,
    ) {
        let extend = flags == CursorFlags::SelectText
            || (flags == CursorFlags::Default && (self.dragging || shift));
        if extend {
            if !self.selecting && self.selectable {
                self.selecting = true;
                self.set_selection_start(self.cursor, count);
            }
        } else if self.selecting || self.dragging {
            self.deselect();
        }
        self.cursor = pos.min(count);
        self.door = self.door.wrapping_add(1);
        self.last_cursor_move_time = now;
        if self.selecting {
            self.set_selection_end(self.cursor, count);
        }
    }

    /// `MoveCursor(direction)` (§4.5.4 item 3): every arm ends in `SetCursorPosition(…,
    /// Default)`. The two page arms are the caller's ([`ActionOutcome::Page`]).
    pub fn move_cursor(
        &mut self,
        dir: Direction,
        text: &[char],
        lines: &Lines<'_>,
        shift: bool,
        now: f64,
    ) {
        let count = text.len();
        let caret = self.cursor.min(count);
        let target = match dir {
            Direction::Left => caret.saturating_sub(1),
            Direction::Right => caret + 1,
            Direction::Home => 0,
            Direction::End => count,
            Direction::LineHome => lines
                .list
                .lines
                .get(lines.current_line(caret))
                .map_or(0, |l| l.index),
            Direction::LineEnd => {
                let line = lines.current_line(caret);
                match lines.list.lines.get(line + 1) {
                    Some(next) => next.index.saturating_sub(1),
                    None => count,
                }
            }
            Direction::WordLeft => find_prev_word(text, caret),
            Direction::WordRight => find_next_word(text, caret),
            Direction::Up | Direction::Down => {
                let line = lines.current_line(caret);
                let n = lines.list.lines.len();
                let to = match dir {
                    Direction::Up if line > 0 => Some(line - 1),
                    Direction::Down if line + 1 < n => Some(line + 1),
                    _ => None,
                };
                match to {
                    // `MoveUpDown`: the caret's x on its line (plus this line's
                    // justification, minus the target's), dropped on the target line
                    // by the halving walk.
                    Some(to) => {
                        let x =
                            lines.pixels_from_pos(line, caret) + lines.just(line) - lines.just(to);
                        lines
                            .list
                            .find_pos_from_line_and_pixels(to, x, true)
                            .unwrap_or(caret)
                    }
                    None => caret,
                }
            }
            Direction::PageUp | Direction::PageDown => return,
        };
        self.set_cursor_position(target, CursorFlags::Default, shift, count, now);
    }

    /// `UIElement_Text::OnAction` (§4.5.4 item 2) on a press: the 19-arm table, every
    /// in-band id consumed. `lose_focus_on_accept` / `lose_focus_on_escape` are bits
    /// `0x2000` / `0x1000`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_action(
        &mut self,
        id: u32,
        text: &mut String,
        lines: &Lines<'_>,
        shift: bool,
        lose_focus_on_accept: bool,
        lose_focus_on_escape: bool,
        now: f64,
    ) -> ActionOutcome {
        use action::*;
        let chars: Vec<char> = text.chars().collect();
        let dir = match id {
            CURSOR_CHAR_LEFT => Some(Direction::Left),
            CURSOR_CHAR_RIGHT => Some(Direction::Right),
            CURSOR_WORD_LEFT => Some(Direction::WordLeft),
            CURSOR_WORD_RIGHT => Some(Direction::WordRight),
            CURSOR_START_OF_LINE => Some(Direction::LineHome),
            CURSOR_END_OF_LINE => Some(Direction::LineEnd),
            CURSOR_START_OF_DOCUMENT => Some(Direction::Home),
            CURSOR_END_OF_DOCUMENT => Some(Direction::End),
            CURSOR_PREVIOUS_LINE => Some(Direction::Up),
            CURSOR_NEXT_LINE => Some(Direction::Down),
            _ => None,
        };
        if let Some(d) = dir {
            self.move_cursor(d, &chars, lines, shift, now);
            return ActionOutcome::Done;
        }
        match id {
            CURSOR_PREVIOUS_PAGE => ActionOutcome::Page(false),
            CURSOR_NEXT_PAGE => ActionOutcome::Page(true),
            COPY_TEXT => self
                .copy(text)
                .map_or(ActionOutcome::Done, ActionOutcome::ToClipboard),
            CUT_TEXT => self
                .cut(text, now)
                .map_or(ActionOutcome::Done, ActionOutcome::ToClipboard),
            PASTE_TEXT => ActionOutcome::Paste,
            ACCEPT_INPUT if lose_focus_on_accept => ActionOutcome::RelinquishFocus,
            ESCAPE_KEY if lose_focus_on_escape => ActionOutcome::RelinquishFocus,
            ACCEPT_INPUT | ESCAPE_KEY => ActionOutcome::Done,
            DELETE_KEY => {
                match self.selection() {
                    Some((a, b)) if a != b => self.delete_selection(text, now),
                    _ => self.delete_char(text, now),
                }
                ActionOutcome::Done
            }
            BACKSPACE_KEY => {
                match self.selection() {
                    Some((a, b)) if a != b => self.delete_selection(text, now),
                    _ if self.cursor > 0 => {
                        let count = text.chars().count();
                        self.set_cursor_position(
                            self.cursor - 1,
                            CursorFlags::Default,
                            shift,
                            count,
                            now,
                        );
                        self.delete_char(text, now);
                    }
                    _ => {}
                }
                ActionOutcome::Done
            }
            _ => ActionOutcome::NotMine,
        }
    }

    /// `DeleteSection(start, end)` (§4.5.4 item 6): nothing when `start ≥ count`, `end >
    /// count` or `start ≥ end`; `[start, end)` removed; the caret beyond `end` →
    /// `caret − deleted`, inside `(start, end]` → `start`, at or before `start` →
    /// untouched (through the door, Default). Answers whether anything went.
    pub fn delete_section(
        &mut self,
        text: &mut String,
        start: usize,
        end: usize,
        now: f64,
    ) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let count = chars.len();
        if start >= count || end > count || start >= end {
            return false;
        }
        *text = chars[..start].iter().chain(&chars[end..]).collect();
        self.section_deleted(start, end, false, count - (end - start), now);
        true
    }

    /// `DeleteSection`'s caret half, after `GlyphList::Delete` removed `[start, end)`:
    /// the caret beyond `end` → `caret − deleted`, inside `(start, end]` → `start`, at or
    /// before `start` → untouched — through the door with `Default`, so `shift` / the
    /// drag bit extend and neither drops the band. The endpoints are not adjusted.
    /// The log's `BeheadText` (`DeleteSection(0, n, true)`, §4.5.4 item 13) owns its
    /// text elsewhere and calls this alone.
    pub fn section_deleted(
        &mut self,
        start: usize,
        end: usize,
        shift: bool,
        count: usize,
        now: f64,
    ) {
        let caret = self.cursor;
        let to = if caret > end {
            Some(caret - (end - start))
        } else if caret > start {
            Some(start)
        } else {
            None
        };
        if let Some(to) = to {
            self.set_cursor_position(to, CursorFlags::Default, shift, count, now);
        }
    }

    /// `ClearAllText` (§4.5.4 item 13): the band, the drag bit and the caret to 0.
    pub fn clear_all_text(&mut self) {
        self.deselect();
        self.cursor = 0;
    }

    /// `UIElement_Text::MouseDown`'s Text half (§4.5.4 item 9 steps 4–8), for a LEFT
    /// press (button 7) at the hit-tested `pos` on a Text with bits `0x5`: the anchor
    /// is read first (`m_nSelectionStart` while a band exists, else the caret), then
    /// `SetCursorPosition(pos, DontSelectText)` drops any band; SELECTABLE → bit `0x80`
    /// and the drag bit, and Shift → the band from the old anchor to the caret, else
    /// `SetSelectionStart(caret)` — an EMPTY band `[pos, pos)`. `Activate` and the focus
    /// (steps 1 and 7) are the caller's. Answers whether the press was taken.
    pub fn mouse_down(&mut self, pos: usize, shift: bool, count: usize, now: f64) -> bool {
        if !(self.editable || self.selectable) {
            return false;
        }
        let anchor = if self.selecting {
            self.sel_start
        } else {
            self.cursor
        };
        self.set_cursor_position(pos, CursorFlags::DontSelectText, shift, count, now);
        if self.selectable {
            self.selecting = true;
            self.dragging = true;
            if shift {
                self.set_selection_start(anchor, count);
                self.set_selection_end(self.cursor, count);
            } else {
                self.set_selection_start(self.cursor, count);
            }
        }
        true
    }

    /// `UIElement_Text::MouseMove` (§4.5.4 item 10): with the drag bit, the hit-tested
    /// `pos` → `SetCursorPosition(pos, Default)` — the drag bit takes the extend arm, so
    /// the band's end follows the caret; without it nothing. Answers whether the caret
    /// went through the door (the caller then scrolls it into view, item 11).
    pub fn mouse_move(&mut self, pos: usize, shift: bool, count: usize, now: f64) -> bool {
        if !self.dragging {
            return false;
        }
        self.set_cursor_position(pos, CursorFlags::Default, shift, count, now);
        true
    }

    /// `UIElement_Text::MouseUp` step 1 (§4.5.4 item 12): with the drag bit, the release
    /// point's `pos` through the door exactly as a move, then ONLY the drag bit clears —
    /// bit `0x80` and both endpoints stay. The tag under the release (step 2) is the
    /// caller's. Answers whether the caret went through the door.
    pub fn mouse_up(&mut self, pos: Option<usize>, shift: bool, count: usize, now: f64) -> bool {
        if !self.dragging {
            return false;
        }
        let moved = pos.is_some();
        if let Some(pos) = pos {
            self.set_cursor_position(pos, CursorFlags::Default, shift, count, now);
        }
        self.dragging = false;
        moved
    }

    /// `DeleteChar` = `DeleteSection(caret, caret + 1)` — the glyph AT the caret.
    pub fn delete_char(&mut self, text: &mut String, now: f64) {
        let c = self.cursor;
        self.delete_section(text, c, c + 1, now);
    }

    /// `DeleteSelection`: the ordered band removed, then bits `0x80|0x40` and both
    /// endpoints cleared.
    pub fn delete_selection(&mut self, text: &mut String, now: f64) {
        if let Some((a, b)) = self.selection() {
            self.delete_section(text, a, b, now);
        }
        self.deselect();
    }

    /// `AddText_Internal(s, 0)` (§4.5.4 item 5, step 4): EDITABLE → `DeleteSelection`
    /// first; the glyphs inserted BEFORE the glyph at the caret; the cap trims the
    /// insertion's TAIL (`m_bTrimFromTop` FALSE); then `SetCursorPosition(caret +
    /// inserted, DontSelectText)`. Returns the glyphs kept.
    pub fn add_text(&mut self, text: &mut String, s: &str, now: f64) -> usize {
        if self.editable {
            self.delete_selection(text, now);
        }
        let mut chars: Vec<char> = text.chars().collect();
        let at = self.cursor.min(chars.len());
        let ins: Vec<char> = s.chars().collect();
        let inserted = ins.len();
        chars.splice(at..at, ins);
        let excess = chars.len().saturating_sub(self.max_chars);
        let deleted = excess.min(inserted);
        chars.drain(at + inserted - deleted..at + inserted);
        let kept = inserted - deleted;
        *text = chars.iter().collect();
        self.set_cursor_position(
            at + kept,
            CursorFlags::DontSelectText,
            false,
            chars.len(),
            now,
        );
        kept
    }

    /// `CharacterHandler(wchar)` (§4.5.4 item 5): not EDITABLE, Tab, Escape, every other
    /// code point `≤ 0x1F` and `0x7F` → refused; `\n` / `\r` → a `\n` unless `one_line`;
    /// else inserted at the caret. Answers whether the text changed (step 6's broadcast
    /// of the character is the caller's, refused or not).
    pub fn character_handler(&mut self, text: &mut String, c: char, now: f64) -> bool {
        let Some(ins) = self.inserts(c) else {
            return false;
        };
        self.add_text(text, ins.encode_utf8(&mut [0u8; 4]), now) > 0
    }

    /// `CharacterHandler`'s steps 2–3: the glyph `c` reaches `AddText_Internal` as, or
    /// `None` when it is refused before it (step 5's `ScrollToPosition(count)` runs only
    /// after the insertion; item CE2).
    pub fn inserts(&self, c: char) -> Option<char> {
        if !self.editable {
            return None;
        }
        match c {
            '\u{9}' | '\u{1B}' => None,
            '\n' | '\r' if self.one_line => None,
            '\n' | '\r' => Some('\n'),
            c if (c as u32) <= 0x1F || c as u32 == 0x7F => None,
            // Item 5a: the filter sees the printable arm only.
            c if self.filter.is_some_and(|f| !f.accepts(c)) => None,
            c => Some(c),
        }
    }

    /// `Copy` (§4.5.4 item 6): a selection → its plain text (`GetSelectedText`).
    pub fn copy(&self, text: &str) -> Option<String> {
        let (a, b) = self.selection()?;
        Some(text.chars().skip(a).take(b - a).collect())
    }

    /// `Cut` = `Copy`, then EDITABLE → `DeleteSelection`.
    pub fn cut(&mut self, text: &mut String, now: f64) -> Option<String> {
        let copied = self.copy(text);
        if copied.is_some() && self.editable {
            self.delete_selection(text, now);
        }
        copied
    }

    /// `Paste`'s head (§4.5.4 item 6), with the clipboard's text: EDITABLE and non-empty →
    /// `DeleteSelection`, and the text with every `\r\n` → `\n`, which the caller hands
    /// **each character through its field's whole `CharacterHandler`** (steps 1–6: the
    /// insert here, the step-5 scroll and the step-6 `0x12` its owner hears — item TEXT2).
    /// `None` (nothing done) when not EDITABLE or the clipboard is empty.
    pub fn paste_begin(&mut self, text: &mut String, clip: &str, now: f64) -> Option<String> {
        if !self.editable || clip.is_empty() {
            return None;
        }
        self.delete_selection(text, now);
        Some(clip.replace("\r\n", "\n"))
    }

    /// `UIElement_Text::Global_Loop` on the UI tick (§4.5.2 item 6): nothing unless
    /// editable-or-selectable and focused; a caret move since the last flip → the bit
    /// SET; else a full `period` since the last flip → the bit TOGGLES; the acting arms
    /// stamp the flip time. Answers whether the caret box needs a redraw.
    pub fn global_loop(&mut self, now: f64, period: f64, focused: bool) -> bool {
        if !(self.editable || self.selectable) || !focused {
            return false;
        }
        if self.last_cursor_move_time > self.last_flash_flip_time {
            self.caret_bit = true;
        } else if now - self.last_flash_flip_time < period {
            return false;
        } else {
            self.caret_bit = !self.caret_bit;
        }
        self.last_flash_flip_time = now;
        true
    }

    /// `DrawSelf`'s caret condition (§4.5.2): focused and EDITABLE and bit `0x200` →
    /// the caret index the draw puts the bar at.
    pub fn caret_drawn(&self, focused: bool, count: usize) -> Option<usize> {
        (focused && self.editable && self.caret_bit).then_some(self.cursor.min(count))
    }
}

//! Every editable Text the gameplay tree holds besides the chat entries — items ED1, ED2.
//!
//! `ui/widgets.md` §4.5.4 is the law for EVERY Text that authors `UICore_Text_editable`
//! (0x16): a press focuses it (item 9 step 1, `UIElement_Scrollable::MouseDown` →
//! `TakeFocus`), the focused element registers maps 1 / 7 / 8 and the character handler
//! (item 1), the keys run `OnAction`'s 19 arms (item 2) and the characters
//! `CharacterHandler` (item 5, with the element's `m_filter`, item 5a), the caret draws and
//! blinks (§4.5.2 items 4–6), and focus loss runs `Deselect`. The state is the ONE
//! [`ac_ui::edit::EditState`] the chat entry (CH7) and the chat log (CH9) run; the key
//! route is the ONE [`App::edit_control_key`].
//!
//! Focus changes run through ONE edge, [`App::sync_focus_edges`]: the old holder's
//! element message `0x2F`/0 before the new holder's `0x2F`/1 (`framework.md` §3.16.6.1
//! item 4). The owners that listen: the split-stack box `0x100001A3` (`panels.md` §6.18 —
//! `SelectAll` on gain, the `wcstoul` commit on loss), the inscription `0x1000013E`
//! (`panels.md` §6.25.9 items 4 and 6, `play::inscription`), and the chat entries (a
//! chat entry that loses the focus to anything but another chat entry stops typing).
//! [`App::defocus_on_press`] is `gmGamePlayUI`'s 0x1C arm (§3.16.6.1): every press in the
//! gameplay tree except on the focused element ends its focus.
//!
//! Not routed here: the five chat entries (their owner is `ChatInterface`, `play::chat`).

use std::collections::HashMap;

use ac_dat::uilayout::PropValue;
use ac_ui::binding::{Bindings, MeterValue};
use ac_ui::edit::{ActionOutcome, CursorFlags, EditState};
use ac_ui::panels;

use super::app::App;

/// One editable Text's widget state: the caret / band / blink ([`EditState`]), its glyphs,
/// and the two authored focus bits `OnAction` reads.
pub struct TextField {
    pub edit: EditState,
    pub text: String,
    /// `UICore_Text_lose_focus_on_acceptinput` (0xCC) — bit `0x2000`.
    pub lose_focus_on_accept: bool,
    /// `UICore_Text_lose_focus_on_escape` (0xCB) — bit `0x1000`.
    pub lose_focus_on_escape: bool,
}

/// The gameplay tree's editable Texts by tree index, the one that holds the focus, and
/// the focus holder the last edge saw.
#[derive(Default)]
pub struct TextFields {
    pub fields: HashMap<usize, TextField>,
    pub focused: Option<usize>,
    /// The manager's focus element as [`App::sync_focus_edges`] last delivered it.
    pub focus_seen: Option<usize>,
}

/// The fields' glyphs by element id — what each draws in place of its authored entry —
/// plus the texts an owner writes beside its field (the inscription's signature).
pub struct TextFieldBindings {
    pub texts: HashMap<u32, String>,
}

impl Bindings for TextFieldBindings {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        self.texts.get(&element_id).cloned()
    }
}

/// `PStringBase<ushort>::to_spstring` — the text narrowed to 8-bit. [DERIVED — the
/// narrowing's code page is not read (`messages-outbound.md` §3.13.3.1): a unit ≤ `0xFF`
/// is its byte, any other becomes `?`.]
/// A Text's edit members as its constructor and properties leave them (§4.5.4): the resolved
/// `UICore_Text_editable` / `one_line` / `selectable` bits and `max_chars` (the constructor's
/// `0xFFFF` unauthored). The one reading for every tree — the world's fields and the creator's
/// (item CG5).
pub fn authored_edit_state(
    mp: &ac_dat::uilayout::MasterProperty,
    el: &ac_ui::tree::UiElement,
) -> EditState {
    let flag = |spelling: &[u8]| {
        mp.name_id(spelling)
            .and_then(|n| el.inq_property(n).cloned())
            .is_some_and(|v| matches!(v, PropValue::Bool(true)))
    };
    let max_chars = mp
        .name_id(b"UICore_Text_max_chars")
        .and_then(|n| el.inq_property(n).cloned())
        .and_then(|v| match v {
            PropValue::Integer(n) => usize::try_from(n).ok(),
            _ => None,
        })
        .unwrap_or(0xFFFF);
    EditState::new(
        flag(b"UICore_Text_editable"),
        flag(b"UICore_Text_one_line"),
        flag(b"UICore_Text_selectable"),
        max_chars,
    )
}

pub fn narrow(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

/// The 8-bit string widened back (each byte its own code unit).
pub fn widen(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

impl App {
    /// A resolved boolean Text property by its MASTER_PROPERTY spelling.
    pub(crate) fn text_bool(&self, e: usize, spelling: &[u8]) -> bool {
        self.ui
            .mp
            .name_id(spelling)
            .and_then(|n| self.ui.gameplay.elements[e].inq_property(n).cloned())
            .is_some_and(|v| matches!(v, PropValue::Bool(true)))
    }

    pub(crate) fn is_chat_entry(&self, e: usize) -> bool {
        self.ui.gameplay.elements[e].desc.element_id == panels::chat::ENTRY
    }

    /// The Text at `e` as §4.5.4 builds it, with its authored bits read NOW. `None` for a
    /// chat entry or a non-Text. `max_chars` 0x1E, the constructor's `0xFFFF` unauthored;
    /// the split box's `m_filter` is `NumberInputFilter` (§4.5.4 item 5a).
    fn build_text_field(&self, e: usize) -> Option<TextField> {
        let el = &self.ui.gameplay.elements[e];
        if el.widget != ac_ui::tree::Widget::Text || self.is_chat_entry(e) {
            return None;
        }
        let mut edit = authored_edit_state(&self.ui.mp, el);
        // Item CP1 — `panels.md` §6.4.3: the components row's desired level takes the same
        // `NumberInputFilter`, installed at row creation.
        if el.desc.element_id == panels::toolbar::STACK_ENTRY
            || el.desc.element_id == crate::play::components::ROW_DESIRED
        {
            edit.filter = Some(ac_ui::edit::InputFilter::Number);
        }
        Some(TextField {
            edit,
            text: String::new(),
            lose_focus_on_accept: self.text_bool(e, b"UICore_Text_lose_focus_on_acceptinput"),
            lose_focus_on_escape: self.text_bool(e, b"UICore_Text_lose_focus_on_escape"),
        })
    }

    /// Whether the Text at `e` takes the press / focus bodies of §4.5.4 items 1 and 9 as an
    /// EDITABLE field — its resolved `UICore_Text_editable`, read BEFORE a field is made.
    /// A press or a focus gain never makes a field for any other Text: a field's text is
    /// bound over the authored `UICore_Text_entry`, so an empty one made for a tab label
    /// blanked it (item TL1).
    fn takes_edit_state(&self, e: usize) -> bool {
        self.ui.gameplay.elements[e].widget == ac_ui::tree::Widget::Text
            && self.text_bool(e, b"UICore_Text_editable")
    }

    /// The field at `e`, made on first use (`None` for a chat entry or a non-Text). Only
    /// an editable Text's press / focus or a `SetText` writer makes one.
    pub(crate) fn ensure_text_field(&mut self, e: usize) -> bool {
        if self.text_fields.fields.contains_key(&e) {
            return true;
        }
        match self.build_text_field(e) {
            Some(f) => {
                self.text_fields.fields.insert(e, f);
                true
            }
            None => false,
        }
    }

    /// `UIElement_Text::SetText` on the field `e`: the glyphs replaced, the band dropped,
    /// the caret kept inside the new count.
    pub(crate) fn set_field_text(&mut self, e: usize, text: String) {
        if !self.ensure_text_field(e) {
            return;
        }
        if let Some(f) = self.text_fields.fields.get_mut(&e) {
            f.edit.deselect();
            f.edit.cursor = f.edit.cursor.min(text.chars().count());
            f.text = text;
        }
        self.text_field_write(e);
    }

    /// The field's glyphs written into its element (`SetText` → `MakeRootDirtyHere`,
    /// `widgets.md` §3.1.2; item DD1 stage 2): what it draws in place of its entry.
    pub(crate) fn text_field_write(&mut self, e: usize) {
        let Some(text) = self.text_fields.fields.get(&e).map(|f| f.text.clone()) else {
            return;
        };
        if let Some(entry) = self.ui.text_props().map(|tp| tp.entry) {
            crate::panels::held::apply(
                &mut self.ui.gameplay,
                entry,
                vec![(e, crate::panels::held::Held::Text(Some(text)))],
            );
        }
    }

    /// `SetText` on every element carrying `element_id` (an owner's text beside a field —
    /// the inscription's signature, the abuse result, the Open/Close label), written
    /// through (item DD1 stage 2).
    pub(crate) fn write_text_by_id(&mut self, element_id: u32, text: Option<String>) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let w = self
            .ui
            .gameplay
            .find_all(element_id)
            .into_iter()
            .map(|i| (i, crate::panels::held::Held::Text(text.clone())))
            .collect();
        crate::panels::held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// The editable Text that holds the gameplay focus, if one does.
    pub fn text_field_focused(&self) -> Option<usize> {
        self.text_fields
            .focused
            .filter(|&e| self.ui.gameplay.focus() == Some(e))
    }

    /// The text an owner reads off its field on its own action (`None`: never written).
    pub fn text_field_text(&self, element_id: u32) -> Option<&str> {
        let e = self.ui.index_of(element_id)?;
        self.text_fields.fields.get(&e).map(|f| f.text.as_str())
    }

    /// The bindings the HUD compose asks first: every field draws its own glyphs, and the
    /// inscription's signature line its owner's text.
    pub fn text_field_bindings(&self) -> TextFieldBindings {
        let mut texts: HashMap<u32, String> = self
            .text_fields
            .fields
            .iter()
            .map(|(&e, f)| (self.ui.gameplay.elements[e].desc.element_id, f.text.clone()))
            .collect();
        texts.insert(
            panels::examination::ITEM_INSCRIPTION_SIGNATURE,
            self.inscription.signature.clone(),
        );
        // `gmAbuseUI::SetPageThreeText` (`chat.md` §3.8.1 side call 2).
        if let Some(t) = &self.abuse_result_text {
            texts.insert(crate::play::releasers::abuse::RESULT_TEXT, t.clone());
        }
        // `UpdateButtons`' `SetText` on the Open/Close button (`panels.md` §6.5.1 item 2).
        if let Some(label) = &self.fellowship_open_label {
            texts.insert(panels::fellowship::OPEN_BUTTON, label.clone());
        }
        TextFieldBindings { texts }
    }

    /// The ONE focus edge: when the manager's focus element moved since the last call,
    /// the old holder's `0x2F`/0 listeners run, then the new holder's `0x2F`/1
    /// (`framework.md` §3.16.6.1 item 4 — the old field loses focus before the new one
    /// takes it).
    pub(crate) fn sync_focus_edges(&mut self) {
        let now = self.ui.gameplay.focus();
        if now == self.text_fields.focus_seen {
            return;
        }
        let old = std::mem::replace(&mut self.text_fields.focus_seen, now);
        if let Some(o) = old {
            self.focus_lost(o, now);
        }
        if let Some(n) = now {
            self.focus_gained(n);
        }
    }

    /// `0x2F`/0 to `e`: §4.5.4 item 1's `Deselect` on a field, then its owner — the split
    /// box's commit (§6.18), the inscription's (§6.25.9 item 6). A chat entry that loses
    /// the focus to anything but another chat entry is no longer the text sink.
    fn focus_lost(&mut self, e: usize, now: Option<usize>) {
        if self.is_chat_entry(e) {
            if !now.is_some_and(|n| self.is_chat_entry(n)) {
                self.typing = false;
                self.set_entry_selected(false);
            }
            // §4.5.2 item 6 on LOSS: the band and caret drop with the focus — written here,
            // since the entry is no longer id 3's listener (item FT1).
            self.ui.gameplay.set_text_look(e, None, None);
            return;
        }
        if let Some(f) = self.text_fields.fields.get_mut(&e) {
            f.edit.deselect();
            f.edit.dragging = false;
        }
        if self.text_fields.focused == Some(e) {
            self.text_fields.focused = None;
        }
        self.ui.gameplay.set_text_look(e, None, None);
        match self.ui.gameplay.elements[e].desc.element_id {
            panels::toolbar::STACK_ENTRY => self.commit_split_entry(),
            // Item CP1 — the desired level's commit (element message `0x2F`/0).
            crate::play::components::ROW_DESIRED => self.component_desired_commit(e),
            panels::examination::ITEM_INSCRIPTION => self.inscription_losing_focus(),
            _ => {}
        }
    }

    /// `0x2F`/1 to `e`: an editable Text becomes the field the keys reach; its owner — the
    /// split box's `SelectAll` (§6.18), the inscription's gain (§6.25.9 item 4).
    fn focus_gained(&mut self, e: usize) {
        if self.is_chat_entry(e) || !self.takes_edit_state(e) || !self.ensure_text_field(e) {
            return;
        }
        if !self.text_fields.fields[&e].edit.editable {
            return;
        }
        self.text_fields.focused = Some(e);
        match self.ui.gameplay.elements[e].desc.element_id {
            panels::toolbar::STACK_ENTRY => {
                if let Some(f) = self.text_fields.fields.get_mut(&e) {
                    let count = f.text.chars().count();
                    f.edit.select_all(count);
                }
            }
            panels::examination::ITEM_INSCRIPTION => self.inscription_gaining_focus(),
            crate::play::components::ROW_DESIRED => self.component_desired_focus_gained(e),
            _ => {}
        }
    }

    /// `gmGamePlayUI::ListenToElementMessage`'s 0x1C arm (`framework.md` §3.16.6.1): a
    /// press — any action — on an element that is not the focus element relinquishes the
    /// focus, before the pressed element's own handling.
    pub fn defocus_on_press(&mut self, element: usize) {
        if let Some(f) = self.ui.gameplay.focus() {
            if f != element {
                self.ui.gameplay.set_focus(None);
            }
        }
        self.sync_focus_edges();
    }

    /// `UIElement_Text::MouseDown` on an editable Text (§4.5.4 item 9), off `Notice::Down`:
    /// `hadFocus` read first; `TakeFocus` on ANY button (the gameplay root authors
    /// `activatable`); only a LEFT press goes on: `select_all_on_gainfocus_mousedown`
    /// without focus → `SelectAll`; else the hit test and the one press body. Answers
    /// whether `element` is an editable field.
    /// `UIElement_Scrollable::MouseDown` (`widgets.md` §4.5.4 item 9 step 1, A·R238; item
    /// CT2 — the ledger's U82 retired): on ANY button, when the element's root answers
    /// `GetActivatable` — the gameplay root `0x10000495` authors `activatable` 1 and every
    /// window of the gameplay tree is a node of it, not a root — `root->Activate()` and
    /// `this->TakeFocus()`. It runs for every class whose `MouseDown` chains through the
    /// Scrollable's: `UIElement_Text` (and the classes over it: `Button` → `Text` →
    /// `Scrollable`, §4.4 item 2; `Menu` is a Button, §4.9; `UIOption_Menu` 0x10000038 is
    /// a Menu; `UIOption_ActionKeyMap` is registered as a Text), `UIElement_ListBox` and
    /// `ItemList` 0x10000031 (§4.2: it extends ListBox / Scrollable). The chat logs and the
    /// editable Texts take theirs in [`Self::chat_log_mouse_down`] /
    /// [`Self::text_field_mouse_down`], which run first; a chat entry's press is its own
    /// window's (`activate_chat_entry`).
    pub fn scrollable_mouse_down(&mut self, element: usize) {
        use ac_ui::tree::Widget;
        let scrollable = match self.ui.gameplay.elements[element].widget {
            Widget::Button | Widget::Text | Widget::ListBox | Widget::Menu => true,
            Widget::Game(t) => t == 0x1000_0031 || t == 0x1000_0038,
            _ => false,
        };
        if !scrollable || self.is_chat_entry(element) || self.ui.gameplay.focus() == Some(element) {
            return;
        }
        self.keyboard_focus_to_ui(element);
        self.sync_focus_edges();
    }

    pub fn text_field_mouse_down(&mut self, element: usize, action: u32) -> bool {
        if !self.takes_edit_state(element)
            || !self.ensure_text_field(element)
            || !self.text_fields.fields[&element].edit.editable
        {
            return false;
        }
        let had_focus = self.ui.gameplay.focus() == Some(element);
        if !had_focus {
            self.keyboard_focus_to_ui(element);
            self.sync_focus_edges();
        }
        if action != ac_ui::input::SELECT_LEFT {
            return true;
        }
        let shift = self.shift_key_down();
        let now = self.now();
        if !had_focus && self.text_bool(element, b"UICore_Text_select_all_on_gainfocus_mousedown") {
            if let Some(f) = self.text_fields.fields.get_mut(&element) {
                let count = f.text.chars().count();
                f.edit.select_all(count);
            }
            return true;
        }
        let (x, y) = self.mouse.cursor;
        let text = self.text_fields.fields[&element].text.clone();
        if let Some(pos) = self.ui.text_position_from_xy(element, &text, x, y) {
            let count = text.chars().count();
            if let Some(f) = self.text_fields.fields.get_mut(&element) {
                f.edit.mouse_down(pos, shift, count, now);
            }
            self.text_field_caret_moved(element);
        }
        true
    }

    /// `UIElement_Text::MouseMove` on the field holding the capture (§4.5.4 item 10).
    pub fn text_field_mouse_move(&mut self, element: usize) {
        let Some(f) = self.text_fields.fields.get(&element) else {
            return;
        };
        if !f.edit.dragging {
            return;
        }
        let text = f.text.clone();
        let (x, y) = self.mouse.cursor;
        let shift = self.shift_key_down();
        let now = self.now();
        if let Some(pos) = self.ui.text_position_from_xy(element, &text, x, y) {
            let count = text.chars().count();
            if let Some(f) = self.text_fields.fields.get_mut(&element) {
                if f.edit.mouse_move(pos, shift, count, now) {}
            }
            self.text_field_caret_moved(element);
        }
    }

    /// `UIElement_Text::MouseUp` on a field (§4.5.4 item 12): the release through the door
    /// while dragging, then only the drag bit clears.
    pub fn text_field_mouse_up(&mut self, element: usize) {
        let Some(f) = self.text_fields.fields.get(&element) else {
            return;
        };
        if !f.edit.dragging {
            return;
        }
        let text = f.text.clone();
        let (x, y) = self.mouse.cursor;
        let shift = self.shift_key_down();
        let now = self.now();
        let pos = self.ui.text_position_from_xy(element, &text, x, y);
        let count = text.chars().count();
        if let Some(f) = self.text_fields.fields.get_mut(&element) {
            f.edit.mouse_up(pos, shift, count, now);
        }
        self.text_field_caret_moved(element);
    }

    /// `SetCursorPosition` step 4 (and `CharacterHandler` step 5): a caret out of view →
    /// `ScrollToPosition(caret)`.
    fn text_field_caret_moved(&mut self, e: usize) {
        let Some(f) = self.text_fields.fields.get(&e) else {
            return;
        };
        // `SetCursorPosition` → `MakeRootDirtyHere` (`widgets.md` §3.1.2's caret row) — the
        // whole box, on the press, the drag and the release. Without it the click-in drew
        // nothing: the tick's first ON looked like a pure blink flip and marked only
        // `m_lastCursor`, the box the caret last drew — elsewhere, or never (item DD2).
        self.ui.gameplay.make_root_dirty_here(e);
        let (text, caret) = (f.text.clone(), f.edit.cursor);
        if !self.ui.text_position_in_view(e, &text, caret) {
            self.ui.text_scroll_to_position(e, &text, caret);
        }
    }

    /// One pressed action from maps 7 / 8 on the focused field — `UIElement_Text::OnAction`
    /// (§4.5.4 item 2), every in-band id consumed. `AcceptInput` / `EscapeKey` relinquish
    /// the focus only when the field authors the bit; the text is kept either way. The
    /// split box's Escape is its owner's first (`panels.md` §6.18: `ListenToGlobalMessage`
    /// hears 0x27 while the box has focus — the text reset to the committed value, then
    /// `RelinquishFocus`, so the commit is a no-op).
    pub fn text_field_action(&mut self, e: usize, id: u32) {
        if id == ac_ui::edit::action::ESCAPE_KEY
            && self.ui.gameplay.elements[e].desc.element_id == panels::toolbar::STACK_ENTRY
        {
            let committed = self.split.split_size.to_string();
            self.set_field_text(e, committed);
            self.ui.gameplay.set_focus(None);
            self.sync_focus_edges();
            return;
        }
        let Some(f) = self.text_fields.fields.get(&e) else {
            return;
        };
        let before = f.text.chars().count();
        let mut text = f.text.clone();
        let (lfa, lfe) = (f.lose_focus_on_accept, f.lose_focus_on_escape);
        let shift = self.shift_key_down();
        let now = self.now();
        let Some((list, h_just, box_w)) = self.ui.text_glyph_lines(e, &text) else {
            return;
        };
        let lines = ac_ui::edit::Lines {
            list: &list,
            h_just,
            box_w,
        };
        let Some(f) = self.text_fields.fields.get_mut(&e) else {
            return;
        };
        let out = f
            .edit
            .on_action(id, &mut text, &lines, shift, lfa, lfe, now);
        f.text = text;
        self.text_field_write(e);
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
                // `\r\n` → `\n`, then **each character through `CharacterHandler`** — its
                // filter, cap, step-4/5 scroll and step-6 `0x12` per glyph (item UITXT1).
                if let (Some(clip), Some(f)) = (clip, self.text_fields.fields.get_mut(&e)) {
                    let mut text = std::mem::take(&mut f.text);
                    let pasted = f.edit.paste_begin(&mut text, &clip, now);
                    f.text = text;
                    if let Some(pasted) = pasted {
                        self.text_field_write(e);
                        self.text_field_caret_moved(e);
                        for c in pasted.chars() {
                            self.text_field_char(e, c);
                        }
                    }
                }
            }
            ActionOutcome::RelinquishFocus => {
                self.ui.gameplay.set_focus(None);
                self.sync_focus_edges();
                return;
            }
            ActionOutcome::Page(down) => {
                let text = self.text_fields.fields[&e].text.clone();
                if let Some(pos) = self.ui.text_scroll_page(e, &text, down) {
                    let count = text.chars().count();
                    if let Some(f) = self.text_fields.fields.get_mut(&e) {
                        f.edit
                            .set_cursor_position(pos, CursorFlags::Default, shift, count, now);
                    }
                }
            }
            ActionOutcome::Done | ActionOutcome::NotMine => {}
        }
        self.text_field_caret_moved(e);
        // §4.5.4 item 6: element message `0x44` when a deletion removed anything (a paste
        // already broadcast `0x12` per character) — the owners' releasers (item FE5).
        let after = self
            .text_fields
            .fields
            .get(&e)
            .map_or(before, |f| f.text.chars().count());
        if after < before {
            self.text_edited(e);
        }
    }

    /// `UIElement_Text::CharacterHandler(c)` on the focused field (§4.5.4 item 5): insert AT
    /// the caret (a band replaced; control characters, Tab, Escape, a refused `m_filter`
    /// character and — on a `one_line` field — newlines refused; the `max_chars` cap trims
    /// the insertion's tail).
    pub fn text_field_char(&mut self, e: usize, c: char) {
        let now = self.now();
        let Some(f) = self.text_fields.fields.get_mut(&e) else {
            return;
        };
        let reaches = f.edit.inserts(c).is_some();
        let mut text = std::mem::take(&mut f.text);
        f.edit.character_handler(&mut text, c, now);
        f.text = text;
        self.text_field_write(e);
        self.text_field_caret_moved(e);
        // §4.5.4 item 5 step 5 (item CE2): after an insertion, a caret at the glyph count →
        // `ScrollToPosition(count)` — on a one-line field, §4.5.5 item 3's x arm.
        if let Some(f) = self.text_fields.fields.get(&e).filter(|_| reaches) {
            let (text, caret) = (f.text.clone(), f.edit.cursor);
            if caret == text.chars().count() {
                self.ui.text_scroll_to_position(e, &text, caret);
            }
        }
        // §4.5.4 item 5 step 6: element message `0x12`, broadcast even for a refused
        // character — the owners' releasers listen (`panels.md` §6.29, item FE5).
        self.text_edited(e);
    }

    /// The UI tick's half (§4.5.2 item 6, §4.5.4 item 1): the focus edge (a focus the
    /// dispatcher moved runs its listeners here at the latest), then `Global_Loop` on the
    /// focused field, whose band and caret go to `DrawSelf`.
    pub fn tick_text_fields(&mut self) {
        self.sync_focus_edges();
        let Some(e) = self.text_fields.focused else {
            return;
        };
        let now = self.now();
        let period = self.chat.caret_blink_period;
        let Some(f) = self.text_fields.fields.get_mut(&e) else {
            return;
        };
        f.edit.global_loop(now, period, true);
        let count = f.text.chars().count();
        let (sel, car) = (f.edit.selection(), f.edit.caret_drawn(true, count));
        let el = &self.ui.gameplay.elements[e];
        if el.selection != sel || el.caret != car {
            self.ui.gameplay.set_text_look(e, sel, car);
        }
    }

    /// `gmFellowshipUI::CreateFellowship` — the Create button `0x10000274`
    /// (`net/messages-outbound.md` §3.13.3.1 / §3.13.4): the name box's text narrowed to
    /// 8-bit, `ACCharGenData::FormatName` in place, the result written back into the box
    /// (`SetText`, widened), the box read AGAIN, and `Event_Create {name, share_xp}` with
    /// the `FellowshipShareXP` option READ NOW (§3.13.7). Not gated: an empty name goes
    /// too (§3.13.5); every rule is the server's.
    pub fn fellowship_create_press(&mut self, element: usize) -> bool {
        let mut n = Some(element);
        let mut hit = false;
        while let Some(k) = n {
            if self.ui.gameplay.elements[k].desc.element_id == panels::fellowship::CREATE_BUTTON {
                hit = true;
                break;
            }
            n = self.ui.gameplay.elements[k].parent;
        }
        if !hit {
            return false;
        }
        let typed = self
            .text_field_text(panels::fellowship::NAME_ENTRY)
            .unwrap_or_default()
            .to_string();
        let formatted = widen(&ac_character::chargen::format_name(&narrow(&typed)));
        if let Some(e) = self.ui.index_of(panels::fellowship::NAME_ENTRY) {
            self.set_field_text(e, formatted);
        }
        let name = self
            .text_field_text(panels::fellowship::NAME_ENTRY)
            .unwrap_or_default()
            .to_string();
        let share_xp = self.player_option(ac_social::vocab::player_option::FELLOWSHIP_SHARE_XP);
        self.log(&format!(
            "fellowship: Create {typed:?} → FormatName {name:?} (share XP {share_xp}) → 0x00A2"
        ));
        self.send_payload(&ac_social::FellowshipModel::create(&name, share_xp));
        true
    }
}

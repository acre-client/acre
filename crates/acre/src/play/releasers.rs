//! The authored-ghosted Buttons and what releases each — `ui/panels.md` §6.29 (A·R246),
//! item FE5.
//!
//! `widgets.md` §4.4.3 item 8: a Button authored `default_state` `0xD` is built with the
//! ghosted ATTRIBUTE (`ac_ui::tree`, at creation), so it does not click until its panel
//! writes `SetState(x ≠ 0xD)`. This module holds the panels' writers §6.29's census names,
//! every write through `UiManager::set_button_state`. The friends page's three are written
//! by `play::friends` (§6.30, item FR1).

use ac_ui::panels::{self as ids, allegiance, fellowship, squelch};
use ac_ui::tree::{ListBoxMessage, ListBoxPress, STATE_GHOSTED};

use super::app::App;

const ENABLED: u32 = 1;

/// The abuse form (`gmAbuseUI`, layout `0x21000018`): the name box, the complaint box, the
/// submit `0x10000109`, and the page-three result Text `0x1000010B`.
pub mod abuse {
    pub const NAME_BOX: u32 = 0x1000_0105;
    pub const COMPLAINT_BOX: u32 = 0x1000_0107;
    pub const SUBMIT: u32 = 0x1000_0109;
    pub const RESULT_TEXT: u32 = 0x1000_010B;
}

/// The urgent-assistance form (`gmUrgentAssistanceUI`, `0x2100001F`).
pub mod urgent {
    pub const ENTRY: u32 = 0x1000_01BA;
    pub const SUBMIT: u32 = 0x1000_01BD;
}

/// The friends / squelch list cap in 11.6096 (§6.29: 50 in 11.4186, **100** in 11.6096).
pub const LIST_CAP: usize = 100;

/// `gmSquelchUI::m_squelchList`'s count: no method but the constructor / destructor touches
/// the list, so the two cap tests always read 0 (`panels.md` §6.31).
const SQUELCH_LIST_COUNT: usize = 0;

impl App {
    fn button_state(&mut self, id: u32, on: bool) {
        if let Some(e) = self.ui.index_of(id) {
            self.ui
                .gameplay
                .set_button_state(e, if on { ENABLED } else { STATE_GHOSTED });
        }
    }

    fn field_empty(&self, id: u32) -> bool {
        self.text_field_text(id).map_or(true, str::is_empty)
    }

    fn under(&self, host: u32, e: usize) -> bool {
        self.ui
            .index_of(host)
            .is_some_and(|h| h == e || self.ui.gameplay.is_descendant(e, h))
    }

    /// Element messages `0x12` (a character offered to a Text) / `0x44` (a deletion that
    /// removed anything) from the Text `e`, as each owning panel's listener hears them:
    /// - `gmFellowshipUI` (no element test): Create `0xD` while the name entry is empty,
    ///   else `1` (`widgets.md` §4.4.3 item 8);
    /// - `gmAbuseUI::HandleTextEntry` (either box): the submit `1` iff BOTH are non-empty;
    /// - `gmUrgentAssistanceUI` (its entry): the submit `0xD` when empty, else `1`;
    /// - `gmSquelchUI` (under the cap — always: §6.31's `m_squelchList` is never filled):
    ///   both squelch buttons `0xD` when the entry is empty, else `1`;
    /// - `gmFriendsUI` (under the cap): Add `0xD` when the name entry is empty, else `1`.
    pub fn text_edited(&mut self, e: usize) {
        // Item EXT1 seam 4: the host hears every edit (its own elements included).
        self.ext.text_edited(e);
        // Item FT4: the split box's text is a value the item cells' badge reads — its edit
        // is the cells' notice (`ui/widgets.md` §4.2.1).
        if self.ui.gameplay.elements[e].desc.element_id == ac_ui::panels::toolbar::STACK_ENTRY {
            self.item_notice();
        }
        if self.under(crate::play::hud::SUB_FELLOWSHIP, e) {
            let empty = self.field_empty(fellowship::NAME_ENTRY);
            self.button_state(fellowship::CREATE_BUTTON, !empty);
            return;
        }
        let id = self.ui.gameplay.elements[e].desc.element_id;
        match id {
            abuse::NAME_BOX | abuse::COMPLAINT_BOX => {
                let both =
                    !self.field_empty(abuse::NAME_BOX) && !self.field_empty(abuse::COMPLAINT_BOX);
                self.button_state(abuse::SUBMIT, both);
            }
            urgent::ENTRY => {
                let empty = self.field_empty(urgent::ENTRY);
                self.button_state(urgent::SUBMIT, !empty);
            }
            ids::friends::NAME_ENTRY => self.friends_name_edited(),
            squelch::NAME_ENTRY if SQUELCH_LIST_COUNT < LIST_CAP => {
                let on = !self.field_empty(squelch::NAME_ENTRY);
                self.button_state(squelch::SQUELCH_CHARACTER_BUTTON, on);
                self.button_state(squelch::SQUELCH_ACCOUNT_BUTTON, on);
            }
            _ => {}
        }
    }

    /// `gmSquelchUI::UpdateButtons` (§6.29 / §6.31): both squelch buttons `1` iff the
    /// panel's `m_squelchList` count is under the cap — never filled, so always; Remove `1`
    /// iff a list row is selected. Run by the list's messages 4 / `0x43` and
    /// `RefreshSquelchDisplay` (the squelch database arriving).
    pub fn squelch_update_buttons(&mut self) {
        let under = SQUELCH_LIST_COUNT < LIST_CAP;
        self.button_state(squelch::SQUELCH_CHARACTER_BUTTON, under);
        self.button_state(squelch::SQUELCH_ACCOUNT_BUTTON, under);
        let selected = self
            .ui
            .index_of(squelch::SQUELCH_LIST)
            .and_then(|l| self.ui.gameplay.listbox_selected(l))
            .is_some();
        self.button_state(squelch::REMOVE_BUTTON, selected);
    }

    /// The squelch and vassal lists' row messages (4 / `0x43`), raised ON THE PRESS by the
    /// ListBox's own `SetSelectedItem` ([`App::listbox_press`], `framework.md` §3.12.5.1; item
    /// LISTSEL1 — the row's states are the list's): the owner's writer — squelch
    /// `UpdateButtons`; the allegiance vassal arm: `m_iidSelectedVassal` ← the row's instance
    /// id and Kick `1` iff it is non-zero. Answers whether `p` is one of the two lists'.
    pub fn release_list_row_message(&mut self, p: &ListBoxPress, _m: ListBoxMessage) -> bool {
        if Some(p.list) == self.ui.index_of(squelch::SQUELCH_LIST) {
            self.squelch_update_buttons();
            return true;
        }
        if Some(p.list) == self.ui.index_of(allegiance::VASSAL_LIST) {
            let b = crate::panels::AllegiancePanelBindings {
                model: self.session.allegiance(),
            };
            let id = b.vassals().get(p.index).map_or(0, |v| v.id().0);
            self.vassal_selected = (id != 0).then_some(id);
            self.ui_notice();
            self.button_state(allegiance::KICK_BUTTON, id != 0);
            return true;
        }
        false
    }

    /// `gmAbuseUI::RecvNotice_AbuseReportResponse` (`chat.md` §3.8.1 side call 2): codes
    /// `0x4B8` / `0x4B9` / `0x4BA` → `SetPageThreeText` — one UI string into the result Text
    /// `0x1000010B`; any other code does nothing.
    pub fn abuse_report_response(&mut self, code: u32) {
        let key = match code {
            0x4B8 => "ID_Abuse_Response_NoSuchCharacter",
            0x4B9 => "ID_Abuse_Response_Self",
            0x4BA => "ID_Abuse_Response_Success",
            _ => return,
        };
        self.abuse_result_text = self
            .ui
            .strings
            .get_named(crate::panels::launched::UI_TABLE, key)
            .map(|e| e.render(|_| None));
        // `gmAbuseUI::SetPageThreeText` → `SetText` (item DD1 stage 2).
        let t = self.abuse_result_text.clone();
        self.write_text_by_id(abuse::RESULT_TEXT, t);
    }
}

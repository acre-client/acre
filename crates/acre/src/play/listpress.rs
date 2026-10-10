//! The ListBox's press — ONE body for every list that authors `click_select` (item LISTSEL1).
//!
//! `framework.md` §3.12.5.1 ("ListBox rows", "The select-on-press gate, exactly" — A·R504 /
//! A·R505) and `widgets.md` §4.9.1: a left press (action 7) or a double-click's second press
//! (action 10) selects the row under the cursor AT ONCE — `UIElement_ListBox::MouseDown` /
//! `ListenToElementMessage` → `SetSelectedItem(row, notify)` → element message **4** (a new
//! row) or **0x43** (the same row again), the state push under 0x61. A right press never
//! selects; a list without `click_select` selects nothing on a press. The body is
//! [`ac_ui::tree::UiManager::listbox_press`]; this file hands its messages to the panel that
//! owns the list — the `ListenToElementMessage` arms that until LISTSEL1 ran off the release
//! (`App::on_click`, where a double-click's second press never reached them) or off per-panel
//! hand wiring on the press.

use ac_ui::tree::{ListBoxMessage, ListBoxPress};

use super::app::App;

impl App {
    /// `UIElement_ListBox`'s two press arms over the gameplay tree, then each message to the
    /// owning panel's arm, in broadcast order. Answers whether a list selected a row.
    pub fn listbox_press(&mut self, element: usize, action: u32) -> bool {
        let Some(wp) = self.ui.wprops else {
            return false;
        };
        let at = (self.cursor.0 as i32, self.cursor.1 as i32);
        let Some(p) = self.ui.gameplay.listbox_press(&wp, element, at, action) else {
            return false;
        };
        for m in p.messages.clone() {
            self.listbox_message(&p, m);
        }
        true
    }

    /// One list message (4 / 0x43) to its panel. Each arm answers only its own list; a list
    /// no panel listens to falls through — the stat lists (`panels.md` §6.2.3's arm is the
    /// panel's OWN 0x1C, not these messages; no 0x61, so the selection is invisible) and the
    /// creator's summary list.
    fn listbox_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) {
        let _ = self.vendor_menu_row_message(p, m)
            || self.config_menu_row_message(p, m)
            || self.book_menu_row_message(p, m)
            || self.release_list_row_message(p, m)
            || self.titles_row_message(p, m)
            || self.friends_row_message(p, m)
            || self.pagelist_row_message(p, m)
            || self.contracts_row_message(p, m)
            || self.components_row_message(p, m)
            || self.spell_examine_row_message(p, m)
            || self.fellow_row_message(p, m);
    }
}

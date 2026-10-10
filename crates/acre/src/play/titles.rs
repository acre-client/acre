//! The Titles tab — `gmCharacterTitleUI`, `ui/panels.md` §6.27 (A·R55), item TI1.
//!
//! The panel keeps its OWN copy of the title table (`m_characterTitleTable`, +0x608), fed by
//! the three notices of §6.27.5, and a ListBox whose rows are clones of template 0 — each
//! carrying its title id in the row attribute `0x1000008E` and its name in the child Text
//! `0x10000537`. The list is alphabetical by display text (§6.27.2), rebuilt whole by
//! `Refresh` (§6.27.3), and the one button sends `0x002C` (§6.27.4). The session's
//! `ac_character::TitleTable` is the §6.2 identity line's source and is not this.

use std::cmp::Ordering;

use ac_dat::stringtable::compute_str_hash;
use ac_dat::uilayout::PropValue;
use ac_proto::outbound::ActionPayload;
use ac_proto::titles::{TitleAction, TitleEvent};
use ac_ui::binding::{Bindings, MeterValue, Scope};
use ac_ui::panels::titles as ids;
use ac_ui::tree::{ListBoxMessage, ListBoxPress, STATE_GHOSTED};

use super::app::App;
use super::hud::UiEnv;

/// `Refresh`'s literal when `mDisplayTitle` does not resolve (§6.27.3).
pub const UNKNOWN: &str = "Unknown";

/// `m_characterTitleTable` and the ListBox's rows, in row order.
#[derive(Debug, Clone, Default)]
pub struct TitlePanel {
    /// `mDisplayTitle`.
    pub display: u32,
    /// `mTitleList` — every owned id, in the order the notices left it.
    pub list: Vec<u32>,
    /// Each row's `0x1000008E` and its `0x10000537` text, top to bottom.
    pub rows: Vec<(u32, String)>,
}

/// `wcscmp`: UTF-16 code unit order.
pub(crate) fn wcscmp(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `FindSortedInsertPosition` (§6.27.2): the first row whose text compares greater than
/// `name`, or the end.
pub fn sorted_insert_position(rows: &[(u32, String)], name: &str) -> usize {
    rows.iter()
        .position(|(_, t)| wcscmp(t, name) == Ordering::Greater)
        .unwrap_or(rows.len())
}

impl UiEnv {
    /// `CharacterTitleTable::GetCharacterTitleFromID` (§6.27.1): id 0 fails; EnumMapper
    /// `0x10000006` → the key; the key's `compute_str_hash` → string table `0x10000007`.
    pub fn title_name(&self, id: u32) -> Option<String> {
        if id == 0 {
            return None;
        }
        let token = self.titles.as_ref()?.name_for(id)?;
        let t = self
            .strings
            .get(self.title_strings, compute_str_hash(token))?;
        Some(t.render(|_| None))
    }
}

impl App {
    /// `AddTitleToList` (§6.27.2): refuse id 0 and an id the DAT cannot name, else insert
    /// one row at its sorted place. Answers whether a row was added.
    fn add_title_to_list(&mut self, id: u32) -> bool {
        let Some(name) = self.ui.title_name(id) else {
            return false;
        };
        let at = sorted_insert_position(&self.title_panel.rows, &name);
        self.title_panel.rows.insert(at, (id, name));
        true
    }

    /// Clone one row per entry of `rows` and write each row's `0x1000008E`.
    fn title_rows_rebuild(&mut self) -> Vec<usize> {
        let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(ids::TITLE_LIST)) else {
            return Vec::new();
        };
        let count = self.title_panel.rows.len();
        let made = match self
            .ui
            .gameplay
            .listbox_set_items(&self.ui.set, &wp, list, count)
        {
            Ok(r) => r,
            Err(e) => {
                self.log(&format!("titles: the list did not build: {e}"));
                return Vec::new();
            }
        };
        self.ui.list_counts.insert(ids::TITLE_LIST, count);
        for (&row, &(id, _)) in made.iter().zip(&self.title_panel.rows) {
            let e = &mut self.ui.gameplay.elements[row];
            e.instance_props
                .retain(|(n, _)| *n != ids::ROW_TITLE_ATTRIBUTE);
            e.instance_props
                .push((ids::ROW_TITLE_ATTRIBUTE, PropValue::Enum(id)));
        }
        // `AddTitleToList`'s row text `0x10000537`, written into each clone (item DD1).
        if let Some(entry) = self.ui.text_props().map(|tp| tp.entry) {
            use crate::panels::held::{self, Held};
            let mut w = Vec::new();
            for (&row, (_, text)) in made.iter().zip(&self.title_panel.rows) {
                held::each(
                    &self.ui.gameplay,
                    row,
                    ids::ROW_TEXT,
                    Held::Text(Some(text.clone())),
                    &mut w,
                );
            }
            held::apply(&mut self.ui.gameplay, entry, w);
        }
        made
    }

    /// The selected row's `0x1000008E`, if a row is selected.
    fn title_selected(&self) -> Option<u32> {
        let list = self.ui.index_of(ids::TITLE_LIST)?;
        let row = self.ui.gameplay.listbox_selected(list)?;
        match self.ui.gameplay.elements[row].inq_property(ids::ROW_TITLE_ATTRIBUTE) {
            Some(PropValue::Enum(id)) => Some(*id),
            _ => None,
        }
    }

    /// `UpdateButtons` (§6.27.4) — the button's only writer: `1` when a row is selected
    /// and its id is not `mDisplayTitle`, else `0xD`.
    pub fn titles_update_buttons(&mut self) {
        let on = self
            .title_selected()
            .is_some_and(|id| id != self.title_panel.display);
        if let Some(e) = self.ui.index_of(ids::DISPLAY_BUTTON) {
            self.ui
                .gameplay
                .set_button_state(e, if on { 1 } else { STATE_GHOSTED });
        }
    }

    /// `Refresh` (§6.27.3): the display text is read through [`TitlePanelBindings`];
    /// `Flush`, `SetSelectedItem(null)`, `AddTitleToList` over a COPY of `mTitleList` in
    /// list order, then `UpdateButtons`.
    pub fn titles_refresh(&mut self) {
        // `Refresh`'s first step: `m_pDisplayTitleText` ← the resolved `mDisplayTitle`, or
        // the literal `Unknown` — written through (item DD1 stage 2).
        let display = TitlePanelBindings::new(&self.ui, &self.title_panel).display;
        if let (Some(entry), Some(t)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.index_of(ids::DISPLAY_TITLE_TEXT),
        ) {
            crate::panels::held::apply(
                &mut self.ui.gameplay,
                entry,
                vec![(t, crate::panels::held::Held::Text(Some(display)))],
            );
        }
        self.title_panel.rows.clear();
        for id in self.title_panel.list.clone() {
            self.add_title_to_list(id);
        }
        // A rebuild makes new rows and drops the selection — `SetSelectedItem(null)`.
        self.title_rows_rebuild();
        self.titles_update_buttons();
    }

    /// The three notices (§6.27.5), as `ClientUISystem` raises them from the two wire
    /// messages: `0x0029` → `UpdateCharacterTitleTable`; `0x002B` → `AddCharacterTitle`
    /// unconditionally, then `SetDisplayCharacterTitle` iff the flag is set (§3.12.3).
    pub fn titles_notice(&mut self, e: &TitleEvent) {
        match e {
            TitleEvent::CharacterTitleTable {
                display_title,
                titles,
                ..
            } => {
                self.titles_update_table(*display_title, titles.clone());
                // `gmStatManagementUI::RecvNotice_UpdateCharacterTitleTable` → `Update()`.
                self.stat_panels_update();
            }
            TitleEvent::AddOrSetCharacterTitle {
                title,
                set_as_display,
            } => {
                self.titles_add(*title);
                if *set_as_display != 0 {
                    self.titles_set_display(*title);
                    // `gmStatManagementUI::RecvNotice_SetDisplayCharacterTitle` → `Update()`.
                    self.stat_panels_update();
                }
            }
        }
    }

    /// `RecvNotice_UpdateCharacterTitleTable`: assign the whole table, then `Refresh`.
    pub fn titles_update_table(&mut self, display: u32, list: Vec<u32>) {
        self.title_panel.display = display;
        self.title_panel.list = list;
        self.titles_refresh();
    }

    /// `RecvNotice_AddCharacterTitle`: if the id is absent, insert it and add ONE row. No
    /// `Refresh` — the rest of the list, its selection and the button are untouched.
    fn titles_add(&mut self, id: u32) {
        if self.title_panel.list.contains(&id) {
            return;
        }
        self.title_panel.list.push(id);
        if !self.add_title_to_list(id) {
            return;
        }
        // Ours inserts by rebuilding the clones, which drops the selection; put it back
        // on the row that holds the same title, as retail's one-row insert leaves it.
        let kept = self.title_selected();
        let rows = self.title_rows_rebuild();
        if let (Some(keep), Some(wp), Some(list)) =
            (kept, self.ui.wprops, self.ui.index_of(ids::TITLE_LIST))
        {
            if let Some(i) = self.title_panel.rows.iter().position(|(t, _)| *t == keep) {
                self.ui
                    .gameplay
                    .listbox_select(&wp, list, rows.get(i).copied());
            }
        }
    }

    /// `RecvNotice_SetDisplayCharacterTitle`: store `mDisplayTitle`, insert it into
    /// `mTitleList` if absent (it does not reject), then `Refresh`.
    fn titles_set_display(&mut self, id: u32) {
        self.title_panel.display = id;
        if !self.title_panel.list.contains(&id) {
            self.title_panel.list.push(id);
        }
        self.titles_refresh();
    }

    /// `ListenToElementMessage` 4 / `0x43` from the list — raised on the PRESS by the
    /// ListBox's own `SetSelectedItem` ([`App::listbox_press`], LISTSEL1): the engine selected
    /// the row, the panel only re-runs `UpdateButtons`. Answers whether `p` is the title list's.
    pub fn titles_row_message(&mut self, p: &ListBoxPress, _m: ListBoxMessage) -> bool {
        if Some(p.list) != self.ui.index_of(ids::TITLE_LIST) {
            return false;
        }
        self.titles_update_buttons();
        true
    }

    /// Message 1 from `0x10000535`: the selected row's `0x1000008E` →
    /// `CM_Social::Event_SetDisplayCharacterTitle`, the `0x002C` GameAction. The table
    /// waits for the server's `0x002B` (§3.12.3). A ghosted button never gets here.
    pub fn titles_button_press(&mut self, element: usize) -> bool {
        let Some(button) = self.ui.index_of(ids::DISPLAY_BUTTON) else {
            return false;
        };
        if element != button && !self.ui.gameplay.is_descendant(element, button) {
            return false;
        }
        let Some(title) = self.title_selected() else {
            return true;
        };
        let payload = ActionPayload::Title(TitleAction::SetDisplayCharacterTitle { title });
        let step = self.session.send_action(&payload);
        let _ = self.emit(&step);
        let name = self.ui.title_name(title).unwrap_or_default();
        self.log(&format!(
            "-> SetDisplayCharacterTitle {title} \"{name}\" (0x002C)"
        ));
        true
    }
}

/// The two texts the panel writes: `m_pDisplayTitleText` and each row's `0x10000537`.
pub struct TitlePanelBindings<'a> {
    pub display: String,
    pub rows: &'a [(u32, String)],
}

impl TitlePanelBindings<'_> {
    /// `Refresh`'s first step: the resolved `mDisplayTitle`, or the literal `Unknown`.
    pub fn new<'a>(ui: &UiEnv, panel: &'a TitlePanel) -> TitlePanelBindings<'a> {
        TitlePanelBindings {
            display: ui
                .title_name(panel.display)
                .unwrap_or_else(|| UNKNOWN.to_string()),
            rows: &panel.rows,
        }
    }
}

impl Bindings for TitlePanelBindings<'_> {
    fn meter(&self, _element_id: u32) -> Option<MeterValue> {
        None
    }
    fn text(&self, element_id: u32) -> Option<String> {
        (element_id == ids::DISPLAY_TITLE_TEXT).then(|| self.display.clone())
    }
    fn text_in(&self, scope: Scope, element_id: u32) -> Option<String> {
        if scope.host != ids::TITLE_LIST || element_id != ids::ROW_TEXT {
            return None;
        }
        self.rows.get(scope.index).map(|(_, t)| t.clone())
    }
}

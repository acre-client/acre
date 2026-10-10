//! The Quest panel's Contracts tab — `gmContractsUI` (`ui/contracts.md` §5, A·R344, item
//! JN2). The store and every text are [`crate::contracts`]; this is the tab over them.
//!
//! The list is rebuilt on show and on every `0x0314` / `0x0315`, visible or not (§5.1);
//! the selection follows the ROW INDEX, not the contract; the 0.5 s refresh rewrites the
//! rows' texts and never re-sorts (§5.9); Abandon sends `0x0316` at once, with no box and
//! no local change (§5.8).

use std::sync::Arc;

use ac_dat::contract::{ContractTable, CONTRACT_TABLE_DID};
use ac_proto::contracts::ContractEvent;
use ac_proto::outbound::ActionPayload;
use ac_ui::panels::contracts as ids;
use ac_ui::tree::{ListBoxMessage, ListBoxPress};

use super::app::App;
use crate::contracts::{self as ct, Row, SortBy};

/// `gmContractsUI`'s own fields (§5).
#[derive(Debug, Clone, Default)]
pub struct ContractsUi {
    /// `+0x5FC` — the `ContractInfo` vector, in list order.
    pub rows: Vec<Row>,
    /// `+0x624` / `+0x628` — name, not reversed, at construction.
    pub sort: SortBy,
    pub reverse: bool,
    /// `+0x62C` / `+0x630` — `CheckForDoubleClick`'s memory (index, `cur_time`).
    pub last_click: Option<(usize, f64)>,
    /// `+0x638` — the next 0.5 s refresh.
    pub next_refresh: f64,
    /// The tab's effective visibility last seen (the `OnVisibilityChanged` edge).
    pub shown: bool,
    /// The CONTRACT_TABLE, read once; `Some(None)` when it could not be read.
    pub table: Option<Option<Arc<ContractTable>>>,
}

impl App {
    /// `DBObj::GetByEnum(0x17, 2, 0x10000010)` → `0x0E00001D` (§5.1), read once.
    fn contract_table(&mut self) -> Option<Arc<ContractTable>> {
        if self.contracts_ui.table.is_none() {
            let bytes = {
                use ac_dat::DatSource;
                let mut dat = self.dats.portal();
                match dat.lookup(CONTRACT_TABLE_DID) {
                    Ok(Some(e)) => dat.read(&e).ok(),
                    _ => None,
                }
            };
            let parsed = match bytes {
                Some(bytes) => match ContractTable::parse(&bytes) {
                    Ok(t) => Some(Arc::new(t)),
                    Err(e) => {
                        self.log(&format!("contracts: {e}"));
                        None
                    }
                },
                _ => {
                    self.log("contracts: CONTRACT_TABLE 0x0E00001D is not in the portal");
                    None
                }
            };
            self.contracts_ui.table = Some(parsed);
        }
        self.contracts_ui.table.clone().flatten()
    }

    fn contracts_hits(&self, element: usize, id: u32) -> bool {
        self.ui
            .index_of(id)
            .is_some_and(|b| b == element || self.ui.gameplay.is_descendant(element, b))
    }

    /// `CPlayerSystem::UpdateContractTrackerTable` / `UpdateContractTracker` (§4) at
    /// `stamp`, then the tab's notice (`0x4DD281` / `0x4DD282`): rebuild and sort, visible
    /// or not (§5.1). The display flag reaches nothing (§4.3).
    pub fn contracts_notice(&mut self, event: &ContractEvent, stamp: f64) {
        let change = self.contracts.apply(event, stamp);
        match event {
            ContractEvent::Table { entries, .. } => {
                self.log(&format!("<- 0x0314 contract table: {} contracts", entries.len()))
            }
            ContractEvent::Tracker {
                tracker,
                delete,
                display,
                ..
            } => self.log(&format!(
                "<- 0x0315 contract {} stage {} done {} repeats {} delete {delete} display {display} -> {change:?}",
                tracker.contract_id, tracker.stage, tracker.time_when_done, tracker.time_when_repeats
            )),
        }
        self.contracts_rebuild();
    }

    /// `RebuildContractList` then `SortContractList` (§5.1).
    pub fn contracts_rebuild(&mut self) {
        let now = self.now();
        self.contracts_ui.rows = match self.contract_table() {
            Some(t) if !self.contracts.held.is_empty() => ct::rows(&self.contracts, &t, now),
            _ => Vec::new(),
        };
        self.contracts_sort();
    }

    /// `SortContractList` (§5.1): `RebuildContractListbox`, sort the vector (§5.4),
    /// `RebuildContractListbox` again.
    fn contracts_sort(&mut self) {
        self.contracts_rebuild_listbox();
        let now = self.now();
        let (by, rev) = (self.contracts_ui.sort, self.contracts_ui.reverse);
        ct::sort(&mut self.contracts_ui.rows, by, rev, now);
        self.contracts_rebuild_listbox();
    }

    fn contracts_selected(&self) -> Option<usize> {
        let list = self.ui.index_of(ids::LIST)?;
        let row = self.ui.gameplay.listbox_selected(list)?;
        self.ui
            .gameplay
            .list_items(list)
            .iter()
            .position(|&r| r == row)
    }

    /// `RebuildContractListbox` (§5.1): remember the selected INDEX, flush, add one row per
    /// vector entry, `SetSelectedIndex(index)` (past the end → nothing, a hit scrolled into
    /// view top-anchored), then `UpdateButtons`.
    fn contracts_rebuild_listbox(&mut self) {
        let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(ids::LIST)) else {
            return;
        };
        let keep = self.contracts_selected();
        self.ui.gameplay.listbox_select(&wp, list, None);
        let n = self.contracts_ui.rows.len();
        match self
            .ui
            .gameplay
            .listbox_set_items(&self.ui.set, &wp, list, n)
        {
            Ok(_) => {
                self.ui.list_counts.insert(ids::LIST, n);
            }
            Err(e) => {
                self.log(&format!("contract list did not build: {e}"));
                return;
            }
        }
        self.contracts_write_rows();
        if let Some(i) = keep.filter(|&i| i < n) {
            let row = self.ui.gameplay.list_items(list)[i];
            self.ui.gameplay.listbox_select(&wp, list, Some(row));
            if let Some((origin, _)) = self.ui.gameplay.listbox_cell(list, i) {
                self.ui.gameplay.scroll_to_show_at(&wp, list, origin);
            }
        }
        self.contracts_update_buttons();
    }

    /// `AddContractToListbox`'s two texts per row: name → `0x100005D1`, status → `0x100005D2`.
    /// [DERIVED — a name cut by `truncate_text_to_fit` gets no tooltip: the row's
    /// `auto_tooltip_truncated_text` (0xD0) code path is UNKNOWN (§2.2, §10 item 3).]
    fn contracts_write_rows(&mut self) {
        use crate::panels::held::{self, Held};
        let (Some(entry), Some(list)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.index_of(ids::LIST),
        ) else {
            return;
        };
        let g = &self.ui.gameplay;
        let items = g.list_items(list);
        if items.len() != self.contracts_ui.rows.len() {
            return;
        }
        let mut w = Vec::new();
        for (&r, row) in items.iter().zip(&self.contracts_ui.rows) {
            held::each(
                g,
                r,
                ids::ROW_NAME,
                Held::Text(Some(row.name.clone())),
                &mut w,
            );
            held::each(
                g,
                r,
                ids::ROW_STATUS,
                Held::Text(Some(row.status.clone())),
                &mut w,
            );
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// `UpdateButtons` (§5.5): the six detail Texts from the selected row. Writes NOTHING
    /// when the list is empty, nothing is selected, the table is missing or the contract
    /// is not in it — the pane keeps what it last showed.
    fn contracts_update_buttons(&mut self) {
        let Some(i) = self.contracts_selected() else {
            return;
        };
        let Some(row) = self.contracts_ui.rows.get(i).cloned() else {
            return;
        };
        let Some(table) = self.contract_table() else {
            return;
        };
        let Some(c) = table.get(row.held.tracker.contract_id) else {
            return;
        };
        let now = self.now();
        let (contact, contact_cell) = ct::contact(&row.held, c);
        self.write_text_by_id(
            ids::DESCRIPTION,
            Some(ac_types::cp1252::decode(&c.description).into_owned()),
        );
        self.write_text_by_id(ids::CONTACT, Some(contact));
        if let Some(t) = ct::location_text(contact_cell) {
            self.write_text_by_id(ids::CONTACT_LOCATION, Some(t));
        }
        self.write_text_by_id(ids::STATUS, Some(ct::status_text(&row.held, c, now)));
        if let Some(t) = ct::location_text(c.location_quest_area.objcell_id) {
            self.write_text_by_id(ids::QUEST_LOCATION, Some(t));
        }
        self.write_text_by_id(ids::TIMED, Some(ct::timer_text(&row.held, c, now)));
    }

    /// `RefreshContractListbox` (§5.9): only when the row count equals the vector's —
    /// per row the name re-written and, for a contract in the DAT, the status recomputed,
    /// stored and written; then `UpdateButtons`. No re-sort.
    fn contracts_refresh(&mut self) {
        let Some(list) = self.ui.index_of(ids::LIST) else {
            return;
        };
        if self.ui.gameplay.list_items(list).len() != self.contracts_ui.rows.len() {
            return;
        }
        if let Some(table) = self.contract_table() {
            let now = self.now();
            for row in &mut self.contracts_ui.rows {
                if let Some(c) = table.get(row.held.tracker.contract_id) {
                    row.status = ct::status_text(&row.held, c, now);
                }
            }
        }
        self.contracts_write_rows();
        self.contracts_update_buttons();
    }

    /// `OnVisibilityChanged(1)` (§5.1): the show rebuild — with the `0x18` edges (item FT1).
    pub fn contracts_visibility_edge(&mut self) {
        let shown = self
            .ui
            .index_of(ids::PAGE)
            .is_some_and(|i| self.ui.gameplay.is_shown(i));
        if shown != self.contracts_ui.shown {
            self.contracts_ui.shown = shown;
            if shown {
                self.contracts_rebuild();
            }
        }
    }

    /// Global message 3 (§5.9): every 0.5 s of `cur_time` while the root's own visible bit is
    /// set, the refresh.
    pub fn contracts_tick(&mut self) {
        let own_visible = self
            .ui
            .index_of(ids::PAGE)
            .is_some_and(|i| self.ui.gameplay.elements[i].visible);
        let now = self.now();
        if own_visible && now >= self.contracts_ui.next_refresh {
            self.contracts_ui.next_refresh = now + 0.5;
            self.contracts_refresh();
        }
    }

    /// Element message 1 (§5.4 / §5.8): the two headers and Abandon, each followed by
    /// `UpdateButtons`. Answers whether `element` was one of them.
    pub fn contracts_button_press(&mut self, element: usize) -> bool {
        let header = [
            (ids::HEADER_NAME, SortBy::Name),
            (ids::HEADER_STATUS, SortBy::Status),
        ]
        .into_iter()
        .find(|(id, _)| self.contracts_hits(element, *id));
        if let Some((_, by)) = header {
            if self.contracts_ui.sort == by {
                self.contracts_ui.reverse = !self.contracts_ui.reverse;
            } else {
                self.contracts_ui.sort = by;
                self.contracts_ui.reverse = false;
            }
            self.contracts_sort();
            self.contracts_update_buttons();
            return true;
        }
        if !self.contracts_hits(element, ids::ABANDON) {
            return false;
        }
        let id = self
            .contracts_selected()
            .and_then(|i| self.contracts_ui.rows.get(i))
            .map(|r| r.held.tracker.contract_id);
        if let Some(contract_id) = id.filter(|&id| id != 0) {
            let step = self
                .session
                .send_action(&ActionPayload::AbandonContract { contract_id });
            let _ = self.emit(&step);
            self.log(&format!("-> AbandonContract {contract_id} (0x0316)"));
        }
        self.contracts_update_buttons();
        true
    }

    /// The list's row messages (§5.1 / §5.10), raised on the PRESS by the ListBox's own
    /// `SetSelectedItem` ([`App::listbox_press`], LISTSEL1): message 4 (a new row selected by
    /// the list) and `0x43` (the selected row again — `CheckForDoubleClick`, its result
    /// DISCARDED), each followed by `UpdateButtons`. Answers whether `p` is the contract list's.
    pub fn contracts_row_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) -> bool {
        if Some(p.list) != self.ui.index_of(ids::LIST) {
            return false;
        }
        if m == ListBoxMessage::Reselected {
            let index = p.index;
            let now = self.now();
            let hit = self
                .contracts_ui
                .last_click
                .is_some_and(|(i, t)| i == index && now <= t + 1.0);
            self.contracts_ui.last_click = if hit { None } else { Some((index, now)) };
        }
        self.contracts_update_buttons();
        true
    }
}

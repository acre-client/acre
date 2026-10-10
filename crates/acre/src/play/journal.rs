//! The Quest panel's Journal and Page List tabs — `gmJournalUI` / `gmPageListUI`
//! (`ui/journal.md` §4–§6, A·R328, item JN1). The pages and the file format are
//! [`crate::journal`]; this is the two panels over them.
//!
//! **When the file is touched** (§3.3): read ONCE, at the first login complete (global
//! 0xB) of the session; written on every show and every hide of the Journal page — never
//! per keystroke, never by New / Delete / the timer. The path is recomputed from the
//! current character at every save and load, so a character with no file inherits the
//! previous character's pages (the process-global vector, §4.1) — retail's behaviour,
//! kept.

use ac_ui::panels::journal as ids;
use ac_ui::tree::{ListBoxMessage, ListBoxPress};

use super::app::App;
use crate::journal::{self as jf, Loaded, Page, SortBy};

/// `gmJournalUI` / `gmPageListUI`'s own fields (§4.1, §5).
#[derive(Debug, Clone, Default)]
pub struct JournalUi {
    /// `m_Loaded` (`+0x630`): set by the first global 0xB; before it every button is inert
    /// and nothing is saved.
    pub loaded: bool,
    /// `m_CurrentPage` (`+0x634`), 1-based.
    pub current: i32,
    /// `m_Info` — the working copy of the current page.
    pub info: Page,
    /// The Journal / Page List pages' effective visibility last seen (the
    /// `OnVisibilityChanged` edges).
    pub journal_shown: bool,
    pub list_shown: bool,
    /// `m_timeNextUpdate` — the 0.5 s refresh (§4.5), the Journal's and the list's.
    pub next_update: f64,
    pub list_next_update: f64,
    /// `m_PageListPages` — the list's own copy, filtered and sorted.
    pub rows: Vec<Page>,
    pub sort: SortBy,
    pub reverse: bool,
    /// `CheckForDoubleClick`'s memory: the row index and `cur_time` of the last `0x43`.
    pub last_reclick: Option<(usize, f64)>,
}

impl App {
    fn journal_hits(&self, element: usize, id: u32) -> bool {
        self.ui
            .index_of(id)
            .is_some_and(|b| b == element || self.ui.gameplay.is_descendant(element, b))
    }

    fn journal_show(&mut self, id: u32, on: bool) {
        if let Some(i) = self.ui.index_of(id) {
            self.ui.gameplay.set_visible(i, on);
        }
    }

    fn journal_box(&self, id: u32) -> String {
        self.text_field_text(id).unwrap_or_default().to_string()
    }

    fn journal_set_box(&mut self, id: u32, text: String) {
        if let Some(e) = self.ui.index_of(id) {
            self.set_field_text(e, text);
        }
    }

    /// `CreateJournalPath("Journal")` under ADR 0005 D3 (§2): the user-file folder +
    /// `acre-Journal-<world>-<character>.txt`, from the player at this moment.
    fn journal_path(&self) -> Option<std::path::PathBuf> {
        let dir = &self.args.user_files.as_ref()?.dir;
        let world = self.session.world_name().unwrap_or_default().to_string();
        let character = self
            .session
            .player_id()
            .and_then(|p| self.name_parts(p.raw()))
            .map(|(n, ..)| n)?;
        Some(dir.join(jf::file_name(&world, &character)))
    }

    /// Global message 0xB — login complete (§4.1): the first one of the session loads the
    /// file; no pages → one empty page 1, else page 1 shown.
    pub fn journal_login_complete(&mut self) {
        if self.journal_ui.loaded {
            return;
        }
        self.journal_ui.loaded = true;
        if let Some(path) = self.journal_path() {
            match std::fs::read(&path) {
                // `fopen` failed: the vector is NOT cleared (§3.2 step 1).
                Err(_) => {}
                Ok(bytes) => match jf::load(&bytes) {
                    Loaded::Pages(p) => *jf::PAGES.lock().expect("journal pages") = p,
                    Loaded::NoFile => {}
                    Loaded::NoNewPage => {
                        jf::PAGES.lock().expect("journal pages").clear();
                        self.add_text_to_scroll(jf::NO_NEW_PAGE, 0x1A, 0);
                    }
                },
            }
            self.log(&format!("journal: loaded {}", path.display()));
        }
        let count = jf::PAGES.lock().expect("journal pages").len();
        if count == 0 {
            self.journal_new_page();
        } else {
            self.journal_ui.info = jf::PAGES.lock().expect("journal pages")[0].clone();
            self.journal_goto_page(1);
        }
        self.journal_ui.current = 1;
    }

    /// `NewPage` (§4.3): an empty page numbered count + 1. No page limit.
    fn journal_new_page(&mut self) {
        let mut pages = jf::PAGES.lock().expect("journal pages");
        let n = pages.len() as i32 + 1;
        pages.push(Page {
            number: n,
            ..Page::default()
        });
    }

    /// `SaveThisPage` (§4.3): the boxes into `m_Info`, then `m_Info` into the vector's page
    /// `m_CurrentPage` when it exists.
    fn journal_save_this_page(&mut self) {
        let (label, title, notes) = (
            self.journal_box(ids::LABEL),
            self.journal_box(ids::TITLE),
            self.journal_box(ids::NOTES),
        );
        let (days, hours, minutes) = (
            jf::wcstoul0(&self.journal_box(ids::DAYS)),
            jf::wcstoul0(&self.journal_box(ids::HOURS)),
            jf::wcstoul0(&self.journal_box(ids::MINUTES)),
        );
        let cur = self.journal_ui.current;
        let info = &mut self.journal_ui.info;
        info.label = label;
        info.title = title;
        info.notes = notes;
        info.number = cur;
        info.days = days;
        info.hours = hours;
        info.minutes = minutes;
        let mut pages = jf::PAGES.lock().expect("journal pages");
        if cur >= 1 && (cur as usize) <= pages.len() {
            pages[cur as usize - 1] = self.journal_ui.info.clone();
        }
    }

    /// `GotoPage(n)` (§4.3): only when n ≤ count — `m_Info` ← page n, the boxes written,
    /// then the timer, location, page number and timer mode.
    fn journal_goto_page(&mut self, n: i32) {
        let page = {
            let pages = jf::PAGES.lock().expect("journal pages");
            if n < 1 || n as usize > pages.len() {
                return;
            }
            pages[n as usize - 1].clone()
        };
        self.journal_ui.info = page.clone();
        self.journal_ui.current = n;
        self.journal_set_box(ids::LABEL, page.label);
        self.journal_set_box(ids::TITLE, page.title);
        self.journal_set_box(ids::NOTES, page.notes);
        self.journal_set_box(ids::DAYS, page.days.to_string());
        self.journal_set_box(ids::HOURS, page.hours.to_string());
        self.journal_set_box(ids::MINUTES, page.minutes.to_string());
        self.journal_update();
    }

    /// `Update` (the panel's own 0x18 on show) and `GotoPage`'s tail: the timer text, the
    /// location text, the page number, and the timer mode.
    fn journal_update(&mut self) {
        let info = self.journal_ui.info.clone();
        self.journal_set_box(
            ids::LOCATION,
            jf::location_text(info.location, info.x, info.y),
        );
        let n = if info.number <= 0 { 1 } else { info.number };
        self.write_text_by_id(ids::PAGE_NUMBER, Some(format!("~ {n} ~")));
        if info.timer_running {
            self.journal_running_view();
        } else {
            self.journal_editable_view();
        }
    }

    /// `ShowEditableTimer` (§4.5).
    fn journal_editable_view(&mut self) {
        for id in [
            ids::DAYS,
            ids::DAYS_LABEL,
            ids::HOURS,
            ids::HOURS_LABEL,
            ids::MINUTES,
            ids::MINUTES_LABEL,
        ] {
            self.journal_show(id, true);
        }
        self.journal_show(ids::TIMER_TEXT, false);
        self.write_text_by_id(ids::TIMER_TEXT, Some(String::new()));
        self.write_text_by_id(ids::START, Some("Start".into()));
        self.journal_ui.info.timer_running = false;
    }

    /// `ShowRunningTimer` (§4.5).
    fn journal_running_view(&mut self) {
        for id in [
            ids::DAYS,
            ids::DAYS_LABEL,
            ids::HOURS,
            ids::HOURS_LABEL,
            ids::MINUTES,
            ids::MINUTES_LABEL,
        ] {
            self.journal_show(id, false);
        }
        self.journal_show(ids::TIMER_TEXT, true);
        self.write_text_by_id(ids::START, Some("Reset".into()));
        self.journal_ui.info.timer_running = true;
        self.journal_timer_text();
    }

    /// `UpdateRunningTimer` — the text only.
    fn journal_timer_text(&mut self) {
        let t = jf::timer_text(
            self.journal_ui.info.timer_running,
            self.journal_ui.info.expiry,
            self.now(),
        );
        self.write_text_by_id(ids::TIMER_TEXT, Some(t));
    }

    /// `SavePages` (§3.1): only once loaded; the file truncated and rewritten whole; a
    /// failed open writes nothing and says nothing.
    fn journal_save_pages(&mut self) {
        if !self.journal_ui.loaded {
            return;
        }
        let Some(path) = self.journal_path() else {
            return;
        };
        let bytes = jf::save(&jf::PAGES.lock().expect("journal pages"));
        match std::fs::write(&path, &bytes) {
            Ok(()) => self.log(&format!(
                "journal: saved {} ({} bytes)",
                path.display(),
                bytes.len()
            )),
            Err(e) => self.log(&format!("journal: {} not written: {e}", path.display())),
        }
    }

    /// `gmJournalUI::OnVisibilityChanged` (§3.3) for the Journal page's effective
    /// visibility edge, and `gmPageListUI`'s show rebuild. Run every client tick (and at
    /// the gameplay root's removal), so an edge from a toggle, a tab switch, the Quest
    /// panel's close or the logout hide is seen the frame it happens.
    pub fn journal_visibility_edges(&mut self) {
        let shown = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .is_some_and(|i| app.ui.gameplay.is_shown(i))
        };
        let journal = shown(self, ids::JOURNAL_PAGE);
        if journal != self.journal_ui.journal_shown {
            self.journal_ui.journal_shown = journal;
            if self.journal_ui.loaded {
                if journal {
                    jf::PAGES
                        .lock()
                        .expect("journal pages")
                        .sort_by_key(|p| p.number);
                }
                self.journal_save_this_page();
                self.journal_save_pages();
                if journal {
                    self.journal_update();
                }
            }
        }
        let list = shown(self, ids::PAGE_LIST_PAGE);
        if list != self.journal_ui.list_shown {
            self.journal_ui.list_shown = list;
            if list {
                let search = self.journal_box(ids::SEARCH_ENTRY);
                self.pagelist_rebuild(&search);
            }
        }
    }

    /// Global message 3 (§4.5 / §5): every 0.5 s of `cur_time`, the running timer text,
    /// and the Page List's timer column when its row count still equals the copy's.
    pub fn journal_tick(&mut self) {
        let now = self.now();
        let own_visible = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .is_some_and(|i| app.ui.gameplay.elements[i].visible)
        };
        if own_visible(self, ids::JOURNAL_PAGE) && now >= self.journal_ui.next_update {
            self.journal_ui.next_update = now + 0.5;
            if self.journal_ui.info.timer_running {
                self.journal_timer_text();
            }
        }
        if own_visible(self, ids::PAGE_LIST_PAGE) && now >= self.journal_ui.list_next_update {
            self.journal_ui.list_next_update = now + 0.5;
            self.pagelist_write_rows();
        }
    }

    /// `ResetLocation` (§4.4): `InqPlayerCoords` — the radar's source (§6.9.1: the landcell
    /// map coordinate, false in any indoor EnvCell) — recorded, or cleared indoors.
    fn journal_record(&mut self) {
        // Item LF5 — `ui/frontend.md` §3.6.5.3 item 6: before the player's create
        // `InqPlayerCoords` finds no physics object and answers false, both coordinates 0.0 —
        // `m_LocationSet` := 0, the text *None*.
        let coords = self
            .body_position()
            .and_then(|p| ac_types::position::gid_to_lcoord(p.objcell.raw()))
            .map(|(lx, ly)| {
                (
                    (f64::from(lx) - 1024.0) * 0.1 + 0.5,
                    (f64::from(ly) - 1024.0) * 0.1 + 0.5,
                )
            });
        let info = &mut self.journal_ui.info;
        info.x = 0.0;
        info.y = 0.0;
        info.location = coords.is_some();
        if let Some((x, y)) = coords {
            info.x = x;
            info.y = y;
        }
        let text = jf::location_text(info.location, info.x, info.y);
        self.journal_set_box(ids::LOCATION, text);
    }

    /// The Journal's message 1 (§4.3). Answers whether `element` was one of its buttons.
    pub fn journal_button_press(&mut self, element: usize) -> bool {
        let buttons = [
            ids::PREV,
            ids::NEXT,
            ids::NEW,
            ids::FIRST,
            ids::LAST,
            ids::RECORD,
            ids::START,
        ];
        let Some(b) = buttons.into_iter().find(|&b| self.journal_hits(element, b)) else {
            return false;
        };
        if !self.journal_ui.loaded {
            return true;
        }
        let count = jf::PAGES.lock().expect("journal pages").len() as i32;
        let cur = self.journal_ui.current;
        match b {
            ids::PREV => {
                self.journal_save_this_page();
                if cur != 1 {
                    self.journal_goto_page(cur - 1);
                }
            }
            ids::NEXT => {
                self.journal_save_this_page();
                if cur < count {
                    self.journal_goto_page(cur + 1);
                }
            }
            ids::NEW => {
                self.journal_save_this_page();
                self.journal_new_page();
                let count = jf::PAGES.lock().expect("journal pages").len() as i32;
                self.journal_goto_page(count);
            }
            ids::FIRST => {
                self.journal_save_this_page();
                self.journal_goto_page(1);
            }
            ids::LAST => {
                self.journal_save_this_page();
                self.journal_goto_page(count);
            }
            ids::RECORD => self.journal_record(),
            _ => {
                // Start / Reset (§4.5).
                if self.journal_ui.info.timer_running {
                    self.journal_ui.info.expiry = 0.0;
                    self.journal_editable_view();
                } else {
                    let d = jf::wcstoul0(&self.journal_box(ids::DAYS));
                    let h = jf::wcstoul0(&self.journal_box(ids::HOURS));
                    let m = jf::wcstoul0(&self.journal_box(ids::MINUTES));
                    let now = self.now();
                    let info = &mut self.journal_ui.info;
                    info.days = d;
                    info.hours = h;
                    info.minutes = m;
                    info.expiry =
                        f64::from(h) * 3600.0 + f64::from(m) * 60.0 + f64::from(d) * 86400.0 + now;
                    self.journal_running_view();
                }
            }
        }
        true
    }

    /// `DeletePage(n)` (§5): the last page is CLEARED, not removed; else the page erased,
    /// every page renumbered, the Journal to page 1 — without saving its edits first.
    fn journal_delete_page(&mut self, n: i32) {
        let count = jf::PAGES.lock().expect("journal pages").len();
        if count <= 1 {
            // `ClearCurrentPage`: the page and `m_Info` emptied, the boxes reset.
            let cur = self.journal_ui.current.max(1);
            {
                let mut pages = jf::PAGES.lock().expect("journal pages");
                if let Some(p) = pages.get_mut(cur as usize - 1) {
                    *p = Page {
                        number: cur,
                        ..Page::default()
                    };
                }
            }
            self.journal_goto_page(cur);
            return;
        }
        {
            let mut pages = jf::PAGES.lock().expect("journal pages");
            if n < 1 || n as usize > pages.len() {
                return;
            }
            pages.remove(n as usize - 1);
            for (i, p) in pages.iter_mut().enumerate() {
                p.number = i as i32 + 1;
            }
        }
        self.journal_goto_page(1);
    }

    /// The Page List's rows rebuilt from the vector (§5): filtered by `search` (all when
    /// empty), sorted by the criterion, one cloned row each.
    fn pagelist_rebuild(&mut self, search: &str) {
        let mut rows = jf::search(&jf::PAGES.lock().expect("journal pages"), search);
        jf::sort(&mut rows, self.journal_ui.sort, self.journal_ui.reverse);
        self.journal_ui.rows = rows;
        let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(ids::LIST)) else {
            return;
        };
        let n = self.journal_ui.rows.len();
        match self
            .ui
            .gameplay
            .listbox_set_items(&self.ui.set, &wp, list, n)
        {
            Ok(_) => {
                self.ui.list_counts.insert(ids::LIST, n);
            }
            Err(e) => self.log(&format!("page list did not build: {e}")),
        }
        self.pagelist_write_rows();
    }

    /// Each row's four texts: `%d`, the title, the timer text, the label.
    fn pagelist_write_rows(&mut self) {
        use crate::panels::held::{self, Held};
        let (Some(entry), Some(list)) = (
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.index_of(ids::LIST),
        ) else {
            return;
        };
        let now = self.now();
        let g = &self.ui.gameplay;
        let items = g.list_items(list);
        if items.len() != self.journal_ui.rows.len() {
            return;
        }
        let mut w = Vec::new();
        for (&r, p) in items.iter().zip(&self.journal_ui.rows) {
            let t = jf::timer_text(p.timer_running, p.expiry, now);
            held::each(
                g,
                r,
                ids::ROW_NUMBER,
                Held::Text(Some(p.number.to_string())),
                &mut w,
            );
            held::each(
                g,
                r,
                ids::ROW_TITLE,
                Held::Text(Some(p.title.clone())),
                &mut w,
            );
            held::each(g, r, ids::ROW_TIMER, Held::Text(Some(t)), &mut w);
            held::each(
                g,
                r,
                ids::ROW_LABEL,
                Held::Text(Some(p.label.clone())),
                &mut w,
            );
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }

    fn pagelist_selected(&self) -> Option<usize> {
        let list = self.ui.index_of(ids::LIST)?;
        let row = self.ui.gameplay.listbox_selected(list)?;
        self.ui
            .gameplay
            .list_items(list)
            .iter()
            .position(|&r| r == row)
    }

    /// The Page List's message 1 (§5): the headers, Delete, Search, Reset. Answers whether
    /// `element` was one of them.
    pub fn pagelist_button_press(&mut self, element: usize) -> bool {
        let headers = [
            (ids::HEADER_NUMBER, SortBy::Number),
            (ids::HEADER_TITLE, SortBy::Title),
            (ids::HEADER_TIMER, SortBy::Timer),
            (ids::HEADER_LABEL, SortBy::Label),
        ];
        if let Some(&(_, by)) = headers
            .iter()
            .find(|(id, _)| self.journal_hits(element, *id))
        {
            if self.journal_ui.sort == by {
                self.journal_ui.reverse = !self.journal_ui.reverse;
            } else {
                self.journal_ui.sort = by;
                self.journal_ui.reverse = false;
            }
            jf::sort(
                &mut self.journal_ui.rows,
                self.journal_ui.sort,
                self.journal_ui.reverse,
            );
            let n = self.journal_ui.rows.len();
            if let (Some(wp), Some(list)) = (self.ui.wprops, self.ui.index_of(ids::LIST)) {
                let _ = self
                    .ui
                    .gameplay
                    .listbox_set_items(&self.ui.set, &wp, list, n);
            }
            self.pagelist_write_rows();
            return true;
        }
        if self.journal_hits(element, ids::DELETE) {
            let page = self
                .pagelist_selected()
                .and_then(|i| self.journal_ui.rows.get(i))
                .map(|p| p.number);
            if let Some(n) = page {
                self.journal_delete_page(n);
                self.pagelist_rebuild("");
            }
            return true;
        }
        if self.journal_hits(element, ids::SEARCH) {
            let text = self.journal_box(ids::SEARCH_ENTRY);
            self.pagelist_rebuild(&text);
            return true;
        }
        if self.journal_hits(element, ids::RESET) {
            // Clear the search, rebuild all, sort — the fall-through into Delete then finds
            // no selection (the rebuild cleared it) and deletes nothing.
            self.journal_set_box(ids::SEARCH_ENTRY, String::new());
            self.pagelist_rebuild("");
            return true;
        }
        false
    }

    /// The Page List's row messages (§5), raised on the PRESS by the ListBox's own
    /// `SetSelectedItem` ([`App::listbox_press`], LISTSEL1 — a double-click's second press
    /// now reaches it): message 4 (a new row) falls to the default — the list already
    /// selected; message `0x43` (the already-selected row again) runs `CheckForDoubleClick` —
    /// the same row within 1.0 s of the last `0x43` opens that page on the Journal tab.
    /// Answers whether `p` is the Page List's.
    pub fn pagelist_row_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) -> bool {
        if Some(p.list) != self.ui.index_of(ids::LIST) {
            return false;
        }
        if m != ListBoxMessage::Reselected {
            return true;
        }
        let index = p.index;
        let now = self.now();
        let hit = self
            .journal_ui
            .last_reclick
            .is_some_and(|(i, t)| i == index && now <= t + 1.0);
        if hit {
            self.journal_ui.last_reclick = None;
            let n = self.journal_ui.rows.get(index).map(|p| p.number);
            if let Some(n) = n {
                self.journal_goto_page(n);
                let journal_shown = self
                    .ui
                    .index_of(ids::JOURNAL_PAGE)
                    .is_some_and(|i| self.ui.gameplay.is_shown(i));
                if !journal_shown {
                    self.toggle_action(ids::TOGGLE_JOURNAL);
                }
            }
        } else {
            self.journal_ui.last_reclick = Some((index, now));
        }
        true
    }
}

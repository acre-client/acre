//! The book panel, end to end — `gmBookUI` over `classic_book` `0x21000019` (root
//! `0x1000010D`, the side-panel tab PanelID 2), `ui/book.md` (A·R402; item BK1).
//!
//! The panel opens on the server's `0x00B4 BookDataResponse` and on nothing the client
//! decides (§3: the reader's gesture is the ordinary `0x0036` Use). It keeps `{book,
//! maxNumPages, pages, cur, pending}`, fetches page text with `0x00AE` as the reader pages,
//! adds a page with `0x00AC` when the reader pages one past the last, saves the page it leaves
//! with `0x00AB` (deletes it with `0x00AD` if it is the reader's own blank page), ignores
//! `0x00B5` (never decoded) and `0x00B7` (an empty handler), and closes — saving the page —
//! when the reader walks out of an unowned book's `_useRadius` (§6).

use ac_dat::uilayout::PropValue;
use ac_proto::book::{BookEvent, PageData, PageDataList};
use ac_proto::outbound::ActionPayload;
use ac_proto::wire::PString;
use ac_ui::tree::{ListBoxMessage, ListBoxPress, STATE_GHOSTED, STATE_NORMAL};

use super::app::App;
use crate::rangecheck::RangeHandler;

/// `classic_book`'s elements (§2).
pub mod ids {
    pub const ROOT: u32 = 0x1000_010D;
    pub const TITLE: u32 = 0x1000_010F;
    pub const CLOSE_BUTTON: u32 = 0x1000_010E;
    pub const PAGE_TEXT: u32 = 0x1000_0111;
    pub const PREVIOUS: u32 = 0x1000_0114;
    pub const NEXT: u32 = 0x1000_0115;
    pub const MENU: u32 = 0x1000_0470;
    /// The Menu's selection-number Text (§4.1).
    pub const MENU_SELECTION: u32 = 0x1000_047B;
    /// A Menu row's number Text (§4.1).
    pub const ROW_NUMBER: u32 = 0x1000_0479;
}

/// `ui/panels.md` §3's side-panel tab for `classic_book`.
pub const BOOK_PANEL_ID: u32 = 2;
/// `CHECK_GROUND_OBJECT_INTERVAL` (`ui/panels.md` §6.21.5.1) — the book's watch interval (§3 step 6).
const CHECK_INTERVAL: f64 = 1.0;
/// `widgets.md` §4.9's Menu property ids.
const MENU_LISTBOX: u32 = 0x2;
const MENU_POPUP: u32 = 0x6;
const MENU_POPUP_LAYOUT: u32 = 0x7;
const MENU_TEXT_ITEM: u32 = 0x9;
const MENU_TEXT_ITEM_LAYOUT: u32 = 0xA;
const LISTBOX_MAX_COLUMNS: u32 = 0x5F;

/// `gmBookUI`'s members (§3 / §5): the book, its page count and list, the current page, the
/// pending flag, the inscription and scribe; the page Menu's popup.
#[derive(Debug, Clone)]
pub struct BookPanel {
    pub book: u32,
    pub max_num_pages: i32,
    pub pages: Vec<PageData>,
    /// −1 with no page shown.
    pub cur: i32,
    pub pending: bool,
    pub inscription: String,
    pub scribe_id: u32,
    pub scribe_name: String,
    pub menu_popup: Option<usize>,
    pub menu_list: Option<usize>,
    pub menu_rows: Vec<usize>,
    pub menu_open: bool,
    /// The panel's visibility as the last edge poll saw it.
    pub shown_seen: bool,
}

impl Default for BookPanel {
    fn default() -> Self {
        BookPanel {
            book: 0,
            max_num_pages: 0,
            pages: Vec::new(),
            cur: -1,
            pending: false,
            inscription: String::new(),
            scribe_id: 0,
            scribe_name: String::new(),
            menu_popup: None,
            menu_list: None,
            menu_rows: Vec::new(),
            menu_open: false,
            shown_seen: false,
        }
    }
}

/// `PageTextBlank` (§4.2 step 2): every character a space, a newline or NUL.
pub fn page_text_blank(text: &str) -> bool {
    text.chars().all(|c| c == ' ' || c == '\n' || c == '\0')
}

/// One Menu row's label (§4.1): `- <authorName>`, a PSR viewer's `- <authorName>
/// <<authorAccount>>`, an empty author name an empty label.
pub fn row_label(page: &PageData, psr: bool) -> String {
    let name = page.author_name.text();
    if name.is_empty() {
        return String::new();
    }
    if psr {
        format!("- {name} <{}>", page.author_account.text())
    } else {
        format!("- {name}")
    }
}

impl App {
    fn book_hits(&self, element: usize, id: u32) -> bool {
        self.ui
            .index_of(id)
            .is_some_and(|b| b == element || self.ui.gameplay.is_descendant(element, b))
    }

    fn book_me(&self) -> u32 {
        self.session.player_id().map_or(0, |p| p.0)
    }

    /// The panel's `SetVisible` → `gmPanelUI::RecvNotice_SetPanelVisibility` by its PanelID.
    fn book_panel_visible(&mut self, shown: bool) {
        let pid = self
            .ui
            .index_of(ids::ROOT)
            .and_then(|r| self.ui.input.panel_id_of(&self.ui.gameplay, r))
            .unwrap_or(BOOK_PANEL_ID);
        self.ui.set_panel_visible(pid, shown);
    }

    fn book_shown(&self) -> bool {
        self.ui
            .index_of(ids::ROOT)
            .is_some_and(|r| self.ui.gameplay.is_shown(r))
    }

    fn book_set_label(&mut self, id: u32, text: &str) {
        let (Some(e), Some(entry)) = (
            self.ui.index_of(id),
            self.ui.text_props().map(|tp| tp.entry),
        ) else {
            return;
        };
        self.ui.gameplay.set_text(e, entry, text);
    }

    /// The page Text's contents.
    fn book_page_text(&mut self) -> String {
        if let Some(e) = self.ui.index_of(ids::PAGE_TEXT) {
            self.ensure_text_field(e);
        }
        self.text_field_text(ids::PAGE_TEXT)
            .unwrap_or_default()
            .to_string()
    }

    /// Set the page Text and its `SetEditable` (Text attribute `0x16`).
    fn book_page_set(&mut self, text: &str, editable: bool) {
        let Some(e) = self.ui.index_of(ids::PAGE_TEXT) else {
            return;
        };
        if let Some(n) = self.ui.mp.name_id(b"UICore_Text_editable") {
            self.ui
                .gameplay
                .set_prop_marked(e, n, PropValue::Bool(editable));
        }
        if self.ensure_text_field(e) {
            if let Some(f) = self.text_fields.fields.get_mut(&e) {
                f.edit.editable = editable;
            }
        }
        self.set_field_text(e, text.to_string());
    }

    fn book_page_editable(&self) -> bool {
        self.ui
            .index_of(ids::PAGE_TEXT)
            .is_some_and(|e| self.text_bool(e, b"UICore_Text_editable"))
    }

    /// `DisplayPageData` (§4.2 step 4): the text; editable iff `authorID == player` or
    /// `ignoreAuthor`.
    fn book_display_page(&mut self, i: usize) {
        let Some(p) = self.book.pages.get(i) else {
            return;
        };
        let text = p.text.text().into_owned();
        let editable = p.author_id == self.book_me() || p.ignore_author;
        self.book_page_set(&text, editable);
    }

    // ---- §3 opening -------------------------------------------------------------------

    /// One routed book answer (§1, §3, §4.4).
    pub fn recv_book_event(&mut self, ev: &BookEvent) {
        match ev {
            BookEvent::Data {
                book,
                max_num_pages,
                list,
                inscription,
                scribe_id,
                scribe_name,
            } => self.book_open(
                *book,
                *max_num_pages,
                list,
                &inscription.text(),
                *scribe_id,
                &scribe_name.text(),
            ),
            BookEvent::AddPageResponse {
                book,
                page,
                success,
            } => self.book_add_page_response(*book, *page, *success),
            // §4.4: `gmBookUI`'s handler slot is the shared empty notice body.
            BookEvent::DeletePageResponse { .. } => {}
            BookEvent::PageDataResponse { book, page, data } => {
                self.book_page_data_response(*book, *page, data)
            }
        }
    }

    /// `OpenBook(book, maxNumPages, list, inscription, scribeID, scribeName)` (§3, its six
    /// steps in order).
    fn book_open(
        &mut self,
        book: u32,
        max_num_pages: i32,
        list: &PageDataList,
        inscription: &str,
        scribe_id: u32,
        scribe_name: &str,
    ) {
        self.log(&format!(
            "<- 0x00B4 BookDataResponse {} ({book:#010x}): {} of {max_num_pages} page(s) — the book panel opens (book.md §3)",
            self.object_name(book),
            list.pages.len()
        ));
        // 1. `SetVisible(true)`.
        self.book_panel_visible(true);
        // 2. The page to show: the current one if this is the book already open, else 0;
        //    an open book is closed first.
        let start = if self.book.book != 0 && self.book.book == book {
            self.book.cur
        } else {
            0
        };
        if self.book.book != 0 {
            self.book_close_book();
        }
        // 3. Store the book, its page count and a copy of the list; `UpdateMenu`.
        self.book.book = book;
        self.book.max_num_pages = max_num_pages;
        self.book.pages = list.pages.clone();
        self.book_update_menu();
        // 4. `SetCurPage(max(0, min(start, count − 1)))` — an empty book asks for page 0.
        let count = self.book.pages.len() as i32;
        self.book_set_cur_page(0.max(start.min(count - 1)));
        // 5. The inscription and the scribe; the title.
        self.book.inscription = inscription.to_string();
        self.book.scribe_id = scribe_id;
        self.book.scribe_name = scribe_name.to_string();
        // `ClientObjMaintSystem::GetWeenieObject(book)` — a plain lookup among the HELD
        // weenies, `None` on a miss, no stub (`ui/book.md` §3 step 6, A·R420; item BK2).
        let held = self
            .session
            .objects()
            .find(|o| o.gid.0 == book)
            .map(|o| o.use_radius);
        // `GetObjectName(book)` for a gid with no weenie is the EMPTY string (§3 step 5, A·R420).
        let title = if scribe_id != 0 {
            inscription.to_string()
        } else if held.is_some() {
            self.object_name(book)
        } else {
            String::new()
        };
        self.book_set_label(ids::TITLE, &title);
        // 6. The range watch (§3 step 6, A·R420): no held weenie → nothing (no watch, no 0.0,
        // no default — the panel stays open until a hide); an owned book → nothing; otherwise
        // the weenie's `_useRadius` — 0.0 for one created without it (`PublicWeenieDesc::Reset`,
        // `ui/panels.md` §6.6.3, A·R266; no fallback radius).
        let Some(use_radius) = held else {
            self.log("book: an unheld book gid — no range watch (ui/book.md §3 step 6)");
            return;
        };
        if !self.owned_by_player(book) {
            let radius = use_radius.unwrap_or(0.0);
            let now = self.now();
            self.range_checks.register(
                RangeHandler::Book,
                book,
                f64::from(radius),
                true,
                false,
                CHECK_INTERVAL,
                0.0,
                now,
            );
            self.log(&format!(
                "book: watching {} at its _useRadius {radius} m every {CHECK_INTERVAL} s",
                self.object_name(book)
            ));
        }
    }

    // ---- §4 the pages -----------------------------------------------------------------

    /// `UpdateMenu` (§4.1): flush, one row per held page and one `(blank)` row for every
    /// `i` from `count` to `maxNumPages − 1`; each row's number Text `Page <i + 1>`.
    fn book_update_menu(&mut self) {
        let psr = self.player_is_psr();
        let mut labels: Vec<String> = self.book.pages.iter().map(|p| row_label(p, psr)).collect();
        let held = labels.len() as i32;
        for _ in held..self.book.max_num_pages {
            labels.push("(blank)".to_string());
        }
        self.book_menu_set_rows(&labels);
    }

    /// `SetCurPage(n)` (§4.2, its five steps).
    fn book_set_cur_page(&mut self, n: i32) {
        let b = &self.book;
        // 1. Nothing happens.
        if b.book == 0 || b.pending || n < 0 || n >= b.max_num_pages || n == b.cur {
            return;
        }
        let count = b.pages.len() as i32;
        let cur = b.cur;
        // 2. Refused: past the held pages, or past the reader's own blank last page.
        let own_blank_last = cur != -1
            && cur == count - 1
            && n > cur
            && b.pages
                .get(cur as usize)
                .is_some_and(|p| p.author_id == self.book_me())
            && {
                let t = self.book_page_text();
                page_text_blank(&t)
            };
        if n > count || own_blank_last {
            let line = format!(
                "The {} is already open to a blank page",
                self.object_name(self.book.book)
            );
            self.add_text_to_scroll(&line, 0x1A, 0);
            self.book_menu_reselect();
            return;
        }
        // 3. `CloseCurPage`; a deleted page moves a later target down one.
        let deleted = self.book_close_cur_page();
        let n = if deleted && cur < n { n - 1 } else { n };
        // 4. Show it, fetch its text, or add it.
        self.book.cur = n;
        let book = self.book.book;
        let held = self.book.pages.get(n as usize).map(|p| p.text_included);
        match held {
            Some(true) => self.book_display_page(n as usize),
            Some(false) => {
                self.book_page_set("", false);
                self.send_payload(&ActionPayload::BookPageData { book, page: n });
                self.book.pending = true;
                self.log(&format!("-> 0x00AE BookPageData {book:#010x} page {n}"));
            }
            None => {
                self.book_page_set("", false);
                self.send_payload(&ActionPayload::BookAddPage { book });
                self.book.pending = true;
                self.log(&format!("-> 0x00AC BookAddPage {book:#010x} (page {n})"));
            }
        }
        // 5. The Menu's row, Previous / Next.
        self.book_menu_reselect();
        self.book_update_buttons();
    }

    /// Previous ghosted when `cur < 1`, Next ghosted when `cur ≥ maxNumPages − 1` (§4.2 step 5).
    fn book_update_buttons(&mut self) {
        let (cur, max) = (self.book.cur, self.book.max_num_pages);
        for (id, ghost) in [(ids::PREVIOUS, cur < 1), (ids::NEXT, cur >= max - 1)] {
            if let Some(e) = self.ui.index_of(id) {
                self.ui
                    .gameplay
                    .set_button_state(e, if ghost { STATE_GHOSTED } else { STATE_NORMAL });
            }
        }
    }

    /// `CloseCurPage` (§4.3) — answers whether the page was DELETED.
    fn book_close_cur_page(&mut self) -> bool {
        let b = &self.book;
        if b.book == 0 || b.pending || b.cur < 0 || b.cur as usize >= b.pages.len() {
            return false;
        }
        let i = b.cur as usize;
        let me = self.book_me();
        let (author, ignore) = (b.pages[i].author_id, b.pages[i].ignore_author);
        if author != me && !ignore {
            return false;
        }
        let book = b.book;
        let text = self.book_page_text();
        if page_text_blank(&text) && author == me {
            self.send_payload(&ActionPayload::BookDeletePage {
                book,
                page: i as i32,
            });
            self.log(&format!("-> 0x00AD BookDeletePage {book:#010x} page {i}"));
            self.book.pages.remove(i);
            self.book_update_menu();
            return true;
        }
        let pstr = PString::new(&text);
        self.book.pages[i].text = pstr.clone();
        self.send_payload(&ActionPayload::BookModifyPage {
            book,
            page: i as i32,
            text: pstr,
        });
        self.log(&format!("-> 0x00AB BookModifyPage {book:#010x} page {i}"));
        false
    }

    /// The `0x00B8` answer (§4.4): replace page `n`, show it if it is the current one, clear
    /// pending.
    fn book_page_data_response(&mut self, book: u32, page: i32, data: &PageData) {
        if book != self.book.book || book == 0 {
            return;
        }
        if let Some(slot) = usize::try_from(page)
            .ok()
            .and_then(|n| self.book.pages.get_mut(n))
        {
            *slot = data.clone();
        }
        if page == self.book.cur {
            self.book_display_page(page as usize);
        }
        self.book.pending = false;
    }

    /// The `0x00B6` answer (§4.4).
    fn book_add_page_response(&mut self, book: u32, page: i32, success: bool) {
        if book != self.book.book || book == 0 {
            return;
        }
        if success && page == self.book.cur {
            let me = self.book_me();
            let name = self
                .session
                .player_properties()
                .and_then(|p| p.strings.get(&1))
                .map(|s| s.text().into_owned())
                .unwrap_or_default();
            let at = (page.max(0) as usize).min(self.book.pages.len());
            self.book.pages.insert(
                at,
                PageData {
                    author_id: me,
                    author_name: PString::new(&name),
                    author_account: PString(Vec::new()),
                    text_included: true,
                    ignore_author: false,
                    text: PString(Vec::new()),
                },
            );
            // The new row is labelled `- <name>` (`UpdateMenu` over the list writes the
            // same label for it and leaves every other row as it was).
            self.book_update_menu();
            self.book_display_page(at);
            self.book_menu_reselect();
            self.book.pending = false;
        } else if success {
            self.book.cur = page;
            self.send_payload(&ActionPayload::BookData { book });
            self.log(&format!("-> 0x00AA BookData {book:#010x}"));
        } else {
            // The pending flag stays set until that `0x00B4` re-opens the book.
            self.send_payload(&ActionPayload::BookData { book });
            self.log(&format!(
                "-> 0x00AA BookData {book:#010x} (the add-page answer failed)"
            ));
        }
    }

    // ---- §5 closing -------------------------------------------------------------------

    /// `CloseBook` (§5): `CloseCurPage`, then forget the book. Nothing tells the server.
    fn book_close_book(&mut self) {
        self.book_close_cur_page();
        let b = &mut self.book;
        b.book = 0;
        b.max_num_pages = 0;
        b.pages.clear();
        b.cur = -1;
        b.inscription.clear();
        b.scribe_id = 0;
        b.scribe_name.clear();
        b.pending = false;
    }

    /// `OnVisibilityChanged(false)` (§5) — any hide: `UnregisterAllObjectRangeHandlers` and
    /// `CloseBook`. Polled once a tick, the side panels' visibility edge.
    /// [DERIVED — `ui/book.md` §5 runs `CloseBook` inside the hide's `OnVisibilityChanged`;
    /// this client's docked panels report the flip at the next tick's poll (the journal's
    /// pattern), so `CloseBook` — and the page's `0x00AB` / `0x00AD` — runs up to one tick
    /// after the hide. Wrong → an answer arriving inside that tick is applied to a book retail
    /// had already forgotten (item BK1).]
    pub fn book_visibility_edges(&mut self) {
        let shown = self.book_shown();
        if shown == self.book.shown_seen {
            return;
        }
        self.book.shown_seen = shown;
        if !shown {
            self.range_checks.unregister_all(RangeHandler::Book);
            if self.book.book != 0 {
                self.log("book: the panel hidden — CloseBook (the page saved, nothing else sent)");
                self.book_close_book();
            }
            self.book_menu_close();
        }
    }

    /// `OnObjectRangeExit(id)` (§5): the open book → `SetVisible(false)`.
    pub fn book_range_exit(&mut self, id: u32) {
        if id == 0 || id != self.book.book {
            return;
        }
        self.log(&format!(
            "book: {} out of reach — the panel closes",
            self.object_name(id)
        ));
        self.book_panel_visible(false);
    }

    // ---- the clicks (§4.2 Previous / Next, §4.5, §5's close button, the Menu) ----------

    /// Message 1 on Previous / Next / the close button / the Menu, and the click (message
    /// `0x19`) on a page Text that is not editable (§4.5). Answers whether `element` was ours.
    pub fn book_button_press(&mut self, element: usize) -> bool {
        if self.book_hits(element, ids::CLOSE_BUTTON) {
            self.book_panel_visible(false);
            return true;
        }
        if self.book_hits(element, ids::PREVIOUS) {
            self.book_set_cur_page(self.book.cur - 1);
            return true;
        }
        if self.book_hits(element, ids::NEXT) {
            self.book_set_cur_page(self.book.cur + 1);
            return true;
        }
        if self.book_hits(element, ids::MENU) {
            if self.book.menu_open {
                self.book_menu_close();
            } else {
                self.book_menu_open();
            }
            return true;
        }
        if self.book_hits(element, ids::PAGE_TEXT) && !self.book_page_editable() {
            let Some(p) = usize::try_from(self.book.cur)
                .ok()
                .and_then(|i| self.book.pages.get(i))
                .cloned()
            else {
                return false;
            };
            if p.ignore_author {
                let text = self.book_page_text();
                self.book_page_set(&text, true);
            } else {
                let name = p.author_name.text().into_owned();
                let line = if !name.is_empty() && name != " " {
                    format!("Only {name} can change this page")
                } else {
                    "You cannot change this page".to_string()
                };
                self.add_text_to_scroll(&line, 0x1A, 0);
            }
            return true;
        }
        false
    }

    // ---- the page Menu (`widgets.md` §4.9) -------------------------------------------

    fn book_menu_word(&self, prop: u32) -> Option<u32> {
        let m = self.ui.index_of(ids::MENU)?;
        match self.ui.gameplay.elements[m].inq_property(prop)? {
            PropValue::Integer(v)
            | PropValue::Enum(v)
            | PropValue::DataFile(v)
            | PropValue::InstanceId(v) => Some(*v),
            _ => None,
        }
    }

    /// `MakePopup` (once): root `popup` of `popup_layout`, hidden, the ListBox kept.
    fn book_menu_popup(&mut self) -> Option<(usize, usize)> {
        if let (Some(p), Some(l)) = (self.book.menu_popup, self.book.menu_list) {
            return Some((p, l));
        }
        let (popup_id, layout, list_id) = (
            self.book_menu_word(MENU_POPUP)?,
            self.book_menu_word(MENU_POPUP_LAYOUT)?,
            self.book_menu_word(MENU_LISTBOX)?,
        );
        let desc = self.ui.set.access_element(layout, popup_id).ok()?.clone();
        let root = self.ui.gameplay_root;
        let popup = self
            .ui
            .gameplay
            .create_child_in(&self.ui.set, root, &desc, layout)
            .ok()?;
        // A root of its own in retail (`widgets.md` §4.9: `CreateRootElement`, its own
        // surface), composited over every panel — the vendor menu's placement.
        self.ui.gameplay.set_z_level(popup, -1_000_000);
        self.ui.gameplay.elements[popup].owns_surface = true;
        self.ui.gameplay.set_visible(popup, false);
        let list = self.ui.gameplay.find_in_subtree(popup, list_id)?;
        self.book.menu_popup = Some(popup);
        self.book.menu_list = Some(list);
        Some((popup, list))
    }

    /// The Menu flushed, then `ReplaceTextItem(label, i)` per row with its number Text
    /// `Page <i + 1>` (§4.1); the popup autosized (`RecalculatePopupSize`).
    fn book_menu_set_rows(&mut self, labels: &[String]) {
        self.book.menu_rows.clear();
        let Some((popup, list)) = self.book_menu_popup() else {
            return;
        };
        let (Some(item_id), Some(item_layout), Some(wp), Some(entry)) = (
            self.book_menu_word(MENU_TEXT_ITEM),
            self.book_menu_word(MENU_TEXT_ITEM_LAYOUT),
            self.ui.wprops,
            self.ui.text_props().map(|tp| tp.entry),
        ) else {
            return;
        };
        let Ok(item_desc) = self.ui.set.access_element(item_layout, item_id).cloned() else {
            return;
        };
        let columns = match self.ui.gameplay.elements[list].inq_property(LISTBOX_MAX_COLUMNS) {
            Some(PropValue::Integer(v)) => *v as i32,
            _ => 1,
        };
        let (pr, lr) = (
            self.ui.gameplay.elements[popup].rect,
            self.ui.gameplay.elements[list].rect,
        );
        let border = (pr.w - lr.w, pr.h - lr.h);
        let Ok(rows) = self.ui.gameplay.listbox_set_items_explicit(
            &self.ui.set,
            &wp,
            list,
            &item_desc,
            labels.len(),
            columns,
        ) else {
            return;
        };
        for (i, (&row, label)) in rows.iter().zip(labels).enumerate() {
            let el = &mut self.ui.gameplay.elements[row];
            el.mouse_visible_req = true;
            el.instance_props
                .push((entry, PropValue::String(ac_types::cp1252::encode(label))));
            if let Some(num) = self.ui.gameplay.find_in_subtree(row, ids::ROW_NUMBER) {
                self.ui.gameplay.set_prop_marked(
                    num,
                    entry,
                    PropValue::String(ac_types::cp1252::encode(&format!("Page {}", i + 1))),
                );
            }
        }
        let paper = rows.iter().fold((0, 0), |(w, h), &r| {
            let b = self.ui.gameplay.elements[r].rect;
            (w.max(b.x + b.w), h.max(b.y + b.h))
        });
        let edges = self.ui.gameplay.elements[list].desc.edges;
        let w = if edges[0] == 1 && edges[2] == 1 {
            paper.0 + border.0
        } else {
            pr.w
        };
        let h = if edges[1] == 1 && edges[3] == 1 {
            paper.1 + border.1
        } else {
            pr.h
        };
        self.ui
            .gameplay
            .resize_to(popup, w, h, self.ui.input.bounds);
        self.book.menu_rows = rows;
    }

    /// Re-select row `cur` (§4.2 step 5): the ListBox's state 6 on it, 1 on the rest, and the
    /// selection Text `Page <cur + 1>`.
    fn book_menu_reselect(&mut self) {
        let cur = self.book.cur;
        let rows = self.book.menu_rows.clone();
        // The ListBox's `SetSelectedItem` — its selected row is the one a press re-selects
        // (message 4 vs 0x43, [`App::listbox_press`]) — then the rows' states.
        let sel = usize::try_from(cur).ok().and_then(|c| rows.get(c).copied());
        if let (Some(&first), Some(wp)) = (rows.first(), self.ui.wprops) {
            if let Some(list) = self.ui.gameplay.listbox_of(first) {
                self.ui.gameplay.listbox_select(&wp, list, sel);
            }
        }
        for (i, r) in rows.into_iter().enumerate() {
            self.ui
                .gameplay
                .set_state(r, if i as i32 == cur { 6 } else { STATE_NORMAL });
        }
        let text = if cur >= 0 {
            format!("Page {}", cur + 1)
        } else {
            String::new()
        };
        let (Some(menu), Some(entry)) = (
            self.ui.index_of(ids::MENU),
            self.ui.text_props().map(|tp| tp.entry),
        ) else {
            return;
        };
        if let Some(sel) = self.ui.gameplay.find_in_subtree(menu, ids::MENU_SELECTION) {
            self.ui.gameplay.set_prop_marked(
                sel,
                entry,
                PropValue::String(ac_types::cp1252::encode(&text)),
            );
        }
    }

    fn book_menu_open(&mut self) {
        let (Some(popup), Some(menu)) = (self.book.menu_popup, self.ui.index_of(ids::MENU)) else {
            return;
        };
        let r = self.ui.gameplay.abs_rect(menu);
        let p = self.ui.gameplay.elements[popup].rect;
        let (x, y) = self.ui.gameplay.menu_popup_origin(menu, r, p.w, p.h);
        self.ui.gameplay.move_to(popup, x, y);
        self.ui.gameplay.set_visible(popup, true);
        // `highlighted` ← true (`widgets.md` §4.9 `Open`; item TIP1): a hover's `UpdateState_`
        // re-derives 6 from it.
        self.ui.gameplay.set_highlighted(menu, true);
        self.book.menu_open = true;
    }

    fn book_menu_close(&mut self) {
        if let Some(popup) = self.book.menu_popup {
            self.ui.gameplay.set_visible(popup, false);
        }
        if self.book.menu_open {
            if let Some(menu) = self.ui.index_of(ids::MENU) {
                self.ui.gameplay.set_highlighted(menu, false);
            }
        }
        self.book.menu_open = false;
    }

    /// The popup list's row messages (`widgets.md` §4.9.1 — a choice commits on the PRESS),
    /// raised by the ListBox's own `SetSelectedItem` on a left press ([`App::listbox_press`],
    /// LISTSEL1; a right press selects nothing and the popup stays open): a new row → message
    /// 4 → `NewSelection` + Menu message 7 → `SetCurPage(row)` (§4.1), then `Close`; the
    /// selected row again → `Close` only (0x43). Answers whether `p` is this popup's list's.
    pub fn book_menu_row_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) -> bool {
        if !self.book.menu_open {
            return false;
        }
        let Some(i) = self.book.menu_rows.iter().position(|&r| r == p.row) else {
            return false;
        };
        self.book_menu_close();
        if m == ListBoxMessage::SelectionChanged && i as i32 != self.book.cur {
            self.book_set_cur_page(i as i32);
            // A refused or ignored choice leaves the Menu on `cur`.
            self.book_menu_reselect();
        }
        true
    }

    /// A press anywhere but the popup and its menu while the popup is open → the popup's
    /// deactivation closes it (§4.9.2 item 2).
    pub fn book_menu_press_elsewhere(&mut self, element: usize) {
        if !self.book.menu_open {
            return;
        }
        let inside = self
            .book
            .menu_popup
            .is_some_and(|p| element == p || self.ui.gameplay.is_descendant(element, p));
        let on_menu = self
            .ui
            .index_of(ids::MENU)
            .is_some_and(|m| element == m || self.ui.gameplay.is_descendant(element, m));
        if !inside && !on_menu {
            self.book_menu_close();
        }
    }
}

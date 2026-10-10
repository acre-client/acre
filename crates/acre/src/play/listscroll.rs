//! Bringing an ItemList row into view — `UIElement_ListBox::ScrollToShow` (top-anchored) and
//! `ScrollToView` (minimal), `ui/widgets.md` §4.3.1 (A·R257), item SP2.
//!
//! The bodies are `ac_ui`'s ([`ac_ui::tree::UiManager::scroll_to_show_at`] /
//! [`ac_ui::tree::UiManager::scroll_to_view_at`], over `SetScrollableXY`); this is the
//! ItemList's half of §4.3.1 item 1 — the cell origin from the list's own cell geometry
//! ([`ac_ui::draw::item_cell_origin`]) — for a list addressed by element id with `bound` cells.

use super::app::App;

/// A list's tree index, a cell's origin in the paper, and the cell's size.
type ListCell = (usize, (i32, i32), (i32, i32));

impl App {
    /// §4.3.1 item 1: the list's tree index, cell `i`'s origin in the paper and its size —
    /// **after the list lays itself out**: for an index inside the list both bodies run
    /// `UpdateLayout` first, whose
    /// `ResizeScrollableArea` (§4.3.2 items 1–2) publishes the paper `bound` cells make, so the
    /// clamp that follows reads the current paper. Without it a select in the same frame as the
    /// adds clamped against last frame's paper (item SR1: `@addallspells`' 900 selects each
    /// pinned at the 4-row paper, and the view never left row 0).
    fn item_list_cell(&mut self, list_id: u32, bound: usize, i: usize) -> Option<ListCell> {
        let list = self.ui.index_of(list_id)?;
        let chrome = *self.ui.cell_chrome.get(&list_id)?;
        let el = &self.ui.gameplay.elements[list];
        // An index outside the list does nothing — before the layout (§4.3.1 item 1).
        let (origin, size) = ac_ui::draw::item_cell_origin(el, el.rect, chrome, bound, i)?;
        self.ui.sync_item_scrollable_at(list, list_id, bound);
        Some((list, origin, size))
    }

    /// `ScrollToShow(i)` on an ItemList: the row to the view's top edge (clamped). Answers
    /// whether the offset moved.
    pub fn item_list_scroll_to_show(&mut self, list_id: u32, bound: usize, i: usize) -> bool {
        let (Some(wp), Some((list, origin, _))) =
            (self.ui.wprops, self.item_list_cell(list_id, bound, i))
        else {
            return false;
        };
        self.ui.gameplay.scroll_to_show_at(&wp, list, origin)
    }

    /// `ScrollToView(i)` on an ItemList: the smallest scroll that shows the row, or nothing.
    pub fn item_list_scroll_to_view(&mut self, list_id: u32, bound: usize, i: usize) -> bool {
        let (Some(wp), Some((list, origin, size))) =
            (self.ui.wprops, self.item_list_cell(list_id, bound, i))
        else {
            return false;
        };
        self.ui.gameplay.scroll_to_view_at(&wp, list, origin, size)
    }
}

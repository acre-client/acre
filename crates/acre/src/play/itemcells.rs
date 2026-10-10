//! The item cells written through (`ui/widgets.md` §4.2.1, A·R296; item DD1 stage 3).
//!
//! Every host of cells is a `UIElement_ItemList`, and `UIElement_UIItem::UIItem_Update` has four
//! callers and nothing periodic: `ItemList_AddItem` / `ItemList_AddSpellShortcut` (a host fills a
//! cell — a refresh flushes and re-adds), `ItemAttributesChanged` (notice `0x186AB`, every cell
//! whose `itemID` matches) and the vendor's `UpdateQuantityOverlay`. A filled cell's run re-sets
//! its icon Graphic, so its whole 32 × 32 box is marked every run; `SetSelectedState` and
//! `SetDragAcceptState` mark on a change. Here each list's cells are what its binder answers,
//! written into the list element ([`ac_ui::binding::ItemCells`]) and each cell's box marked as
//! those writers mark it.

use crate::play::app::App;
use ac_ui::binding::{Bindings, GridCell, ItemCells};
use ac_ui::draw::Rect;
use ac_ui::panels;

impl App {
    /// `ECM_Item::SendNotice_ItemAttributesChanged(object)` (§4.2.1 (b)): queued for the next
    /// frame's cell writes, which run `UIItem_Update` on every cell showing `object`.
    pub fn notice_item_attributes(&mut self, object: u32) {
        if object != 0 {
            self.item_notices.insert(object);
            self.item_notice();
        }
    }

    /// What every SHOWN item list's cells should show now, off `router` (the item binders),
    /// for [`App::item_cells_write`] (item DV1: a hidden list is written at its show). The
    /// eight spell-bar bank lists share one id: only the open bank's is answered.
    pub fn item_cells_desired(&self, router: &dyn Bindings) -> Vec<(usize, ItemCells)> {
        let g = &self.ui.gameplay;
        let open_bank = self.spellbar_open_list();
        let mut out = Vec::new();
        for idx in 0..g.elements.len() {
            if !g.is_shown(idx) {
                continue;
            }
            let el = &g.elements[idx];
            let id = el.desc.element_id;
            if id == crate::play::spellbar::BANK_LIST && Some(idx) != open_bank {
                continue;
            }
            let has_chrome = self.ui.cell_chrome.contains_key(&id);
            let grid = router.grid(id);
            let single = ac_ui::draw::is_single_cell(el, grid.len());
            if !has_chrome && grid.is_empty() {
                continue;
            }
            let want = if single {
                let (capacity, structure) = router.cell_bars(id);
                ItemCells {
                    cells: vec![GridCell {
                        icon: router.icon(id),
                        layers: router.icon_layers(id),
                        highlight: router.selected(id),
                        open: router.open_container(id),
                        shortcut: router.shortcut(id),
                        shortcut_ghosted: router.shortcut_ghosted(id),
                        capacity,
                        structure,
                        // §6.20.8: the object's waiting flag (item GS3).
                        waiting: router
                            .cell_ident(id, 0)
                            .is_some_and(|o| self.waiting.contains(&o)),
                        ..GridCell::default()
                    }],
                    texts: vec![router.cell_text(id, 0)],
                    accept: vec![router.drag_accept(id, 0)],
                    idents: vec![router.cell_ident(id, 0)],
                }
            } else {
                let n = grid.len();
                // `SetDragAcceptState` is a state of EVERY UIItem the list holds, the padded
                // empties included (`panels.md` §6.20.2: "the hovered cell"): a strip padded
                // to its width (trade, the vendor's lists) or a pack's trailing empty is a
                // drop target too. So the accept states cover every laid-out cell, not just
                // the bound ones (item UF2 — the empty slot a drag hovered wore no frame).
                let slots = self.item_cell_boxes(idx, n).len().max(n);
                let idents: Vec<Option<u32>> = (0..n).map(|i| router.cell_ident(id, i)).collect();
                // §6.20.8: every cell showing a waiting object ghosts (item GS3).
                let mut cells = grid;
                for (c, o) in cells.iter_mut().zip(&idents) {
                    c.waiting = o.is_some_and(|o| self.waiting.contains(&o));
                }
                ItemCells {
                    texts: (0..n).map(|i| router.cell_text(id, i)).collect(),
                    accept: (0..slots).map(|i| router.drag_accept(id, i)).collect(),
                    idents,
                    cells,
                }
            };
            out.push((idx, want));
        }
        out
    }

    /// Write each list's cells and mark them as their writers do (§4.2.1 (a) / (e)):
    /// - a list first written, or whose cells stand for other objects than it last showed
    ///   (a host's flush and re-add): every cell's box;
    /// - a cell whose object had an `ItemAttributesChanged` this frame: its box, changed or
    ///   not (the icon is re-set on every run);
    /// - any other cell whose displayed state changed (the selection frame, the drag-accept
    ///   frame, or an attribute one of the notice's raisers wrote): its box.
    ///
    /// [DERIVED — §4.2.1 (a) names the four callers and (b) the notice's raisers; this raises
    /// the notice for every object an inbound item event names, and takes a displayed change
    /// as the raiser having run (the raisers are exactly the setters of what a cell shows)]
    pub fn item_cells_write(&mut self, desired: Vec<(usize, ItemCells)>) {
        let notices = std::mem::take(&mut self.item_notices);
        for (idx, want) in desired {
            let rects = self.item_cell_boxes(idx, want.cells.len());
            let held = self.ui.gameplay.elements[idx]
                .item_cells
                .as_deref()
                .cloned();
            let marks: Vec<Rect> = match &held {
                Some(h) if h.idents == want.idents && h.cells.len() == want.cells.len() => (0
                    ..want.cells.len().max(want.accept.len()).max(h.accept.len()))
                    .filter(|&i| {
                        let noticed = want
                            .idents
                            .get(i)
                            .copied()
                            .flatten()
                            .is_some_and(|o| notices.contains(&o));
                        noticed
                            || h.cells.get(i) != want.cells.get(i)
                            || h.texts.get(i) != want.texts.get(i)
                            || h.accept.get(i) != want.accept.get(i)
                    })
                    .filter_map(|i| rects.get(i).copied().flatten())
                    .collect(),
                _ => rects.iter().copied().flatten().collect(),
            };
            // A re-fill that changes how many cells the list holds adds or deletes cells —
            // `UpdateEmptySlots` trims the trailing empties a flush left, or `ItemList_AddItem`
            // appends (`widgets.md` §4.2) — and an ItemList IS a ListBox (§4.2 "ItemList
            // extends ListBox"), whose `AddItem` / `RemoveItem` mark its whole box (§3.1.2's
            // ListBox row). Without it a list that shrank kept the vanished rows' pixels
            // (item DD2: un-ticking a spellbook filter left the old spells on screen).
            // [DERIVED — §4.2 names the cell deletion and append, not the ListBox body each
            // runs; the whole box is the §3.1.2 ListBox row's mark]
            let grew_or_shrank = held
                .as_ref()
                .is_some_and(|h| self.item_cell_boxes(idx, h.cells.len()).len() != rects.len());
            if held.as_ref() != Some(&want) {
                let id = self.ui.gameplay.elements[idx].desc.element_id;
                let chrome = self.ui.cell_chrome.get(&id).copied();
                self.ui.gameplay.set_item_cells(idx, want, chrome.as_ref());
            }
            if grew_or_shrank {
                self.ui.gameplay.make_root_dirty_here(idx);
            }
            for r in marks {
                self.ui.gameplay.add_dirty_rect_screen(idx, r);
            }
        }
    }

    /// Each of a list's `n` cells' boxes in screen pixels (`None` for one scrolled wholly out
    /// of view); a single slot is its one cell's own geometry (`widgets.md` §4.2, item FW2); a
    /// list with no ItemSlot chrome is marked whole.
    fn item_cell_boxes(&self, idx: usize, n: usize) -> Vec<Option<Rect>> {
        let g = &self.ui.gameplay;
        let el = &g.elements[idx];
        let abs = g.abs_rect(idx);
        let Some(chrome) = self.ui.cell_chrome.get(&el.desc.element_id).copied() else {
            return vec![Some(abs); n.max(1)];
        };
        if ac_ui::draw::is_single_cell(el, 0) {
            return vec![Some(ac_ui::draw::single_cell_rect(el, abs, chrome))];
        }
        let mut out = vec![None; ac_ui::draw::cell_count(el, chrome, n).max(n)];
        for (i, r) in ac_ui::draw::item_cell_rects(el, abs, chrome, n) {
            if let Some(slot) = out.get_mut(i) {
                *slot = Some(r);
            }
        }
        out
    }
}

impl App {
    /// **The UIItem cells this client shows** — `(element id, slot, object)`: every item list's
    /// cells in cell order (the lists the draw binds, `cell_objects`) and every single-cell item
    /// element (the two top-container cells, the hotbar wells, the paperdoll slots). Hidden
    /// panels' cells are cells too (`widgets.md` §4.2.1 (c): the broadcast does no visibility
    /// test).
    pub fn item_cells(&self) -> Vec<(u32, usize, u32)> {
        let mut out = Vec::new();
        for list in ITEM_LISTS {
            for (slot, gid) in self.cell_objects(list).into_iter().enumerate() {
                out.push((list, slot, gid));
            }
        }
        let singles = [
            panels::backpack::TOP_CONTAINER,
            panels::external::TOP_CONTAINER,
        ]
        .into_iter()
        .chain(panels::toolbar::SHORTCUT_SLOTS)
        .chain(
            crate::panels::drop::PAPERDOLL_SLOTS
                .iter()
                .map(|s| s.element),
        );
        for el in singles {
            if let Some(gid) = self.single_cell_object(el) {
                out.push((el, 0, gid));
            }
        }
        out
    }

    /// **Item LK1 — `UIElement_UIItem`'s heartbeat** (`ui/widgets.md` §4.2.1 (c)–(d)), item
    /// FT1: id 3's `ItemCells` listener — one call per cell, each on its own clock. On the
    /// UI tick, once `cur_time ≥ m_lastHeartbeat + 1.0` (a new cell's seed is 0), `m_lastHeartbeat
    /// := cur_time` and `UpdateCooldownDisplay`: no weenie or `_cooldown_id ≤ 0` → off; else
    /// `OnCooldown(_cooldown_id + 0x8000, &remaining)` (an expired entry is removed), and with
    /// `_cooldown_duration > 0` the bucket = `trunc(remaining / duration × 100 × 0.1 + 1)`.
    /// A cell whose object changed since its pie was computed runs `UpdateCooldownDisplay` at
    /// once (`UIItem_Update` row 9, §4.2.1) without touching its heartbeat. Hidden panels'
    /// cells tick too (no visibility test). Before FT1 the walk was every KNOWN OBJECT, keyed
    /// by object (frame-loop audit E2).
    pub fn tick_cooldown_heartbeat(&mut self) {
        let now = self.now();
        let cells = self.item_cells();
        // The cells that left take their state with them (the deleting destructor).
        let live: std::collections::HashSet<(u32, usize)> =
            cells.iter().map(|&(e, s, _)| (e, s)).collect();
        self.cooldown_beats.retain(|k, _| live.contains(k));
        self.cooldown_buckets.retain(|k, _| live.contains(k));
        for (el, slot, gid) in cells {
            let key = (el, slot);
            let last = self.cooldown_beats.get(&key).copied().unwrap_or(0.0);
            let object_changed = self
                .cooldown_buckets
                .get(&key)
                .is_some_and(|(g, _)| *g != gid);
            if now < last + 1.0 && !object_changed {
                continue;
            }
            if now >= last + 1.0 {
                self.cooldown_beats.insert(key, now);
            }
            let bucket = self.update_cooldown_display(gid, now);
            self.cooldown_buckets.insert(key, (gid, bucket));
        }
    }

    /// `UpdateCooldownDisplay`'s bucket law (§4.2.1 (d)) for the object a cell shows.
    fn update_cooldown_display(&mut self, gid: u32, now: f64) -> u8 {
        let Some((cid, dur)) = self
            .session
            .object(gid)
            .map(|o| (o.cooldown_id, o.cooldown_duration))
        else {
            return 0;
        };
        match cid.filter(|&c| c > 0) {
            None => 0,
            Some(c) => match self.session.on_cooldown(c, now) {
                Some(remaining) => match dur.filter(|&d| d > 0.0) {
                    // [DERIVED — item FX7: the bucket is cast through a 0–255 clamp
                    // (invisible under the pie's cap of 10).]
                    Some(d) => (remaining / d * 100.0 * 0.1 + 1.0)
                        .trunc()
                        .clamp(0.0, 255.0) as u8,
                    None => 0,
                },
                None => 0,
            },
        }
    }

    /// The pie bucket a cell draws (`GridCell::cooldown`): as its last heartbeat left it.
    pub fn cooldown_bucket_of(&self, element: u32, slot: usize) -> u8 {
        self.cooldown_buckets
            .get(&(element, slot))
            .map_or(0, |(_, b)| *b)
    }
}

/// The item-list elements whose cells are UIItems (the lists `cell_objects` binds).
const ITEM_LISTS: [u32; 12] = [
    panels::inventory::CONTENTS_LIST,
    panels::backpack::CONTAINER_LIST,
    panels::external::CONTAINER_LIST,
    panels::external::ITEM_LIST,
    panels::securetrade::SELF_ITEMS_LIST,
    panels::securetrade::OTHER_ITEMS_LIST,
    panels::vendor::SHOP_LIST,
    panels::vendor::BUY_LIST,
    panels::vendor::SELL_LIST,
    panels::salvage::LIST,
    panels::slumlord::BUY_LIST,
    panels::slumlord::RENT_LIST,
];

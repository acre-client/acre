//! The vendor window's baskets and gestures — `ui/panels.md` §6.6.5 / §6.6.6 / §6.6.3 item 2,
//! item VW2 (the window itself is [`crate::play::vendor`], VW1).
//!
//! The two baskets are `{amount, iid}` rows in panel order; their lists' cells are
//! `AdoptAsContents`' output (one cell for a stackable row, *k* cells otherwise), rebuilt
//! only where retail re-adopts; the pages' first lines are written by
//! `UpdateTransactionValue` at the same points. The gestures: Add to List (the split-strip
//! quantity, the 5000 cap, `RemoveFromShop`), the double-click removal in either basket,
//! Clear Item / Clear List, the Selling list's drop (`DragItemAcceptable`, the
//! split-before-sell, a pack's contents), the drag out of the Selling list, the drag-over
//! tab flip, and the leave dialog. The quick buy is a gesture here and a send in item VW3:
//! [`App::vendor_buy_single_item`] is the hook VW3 fills.

use ac_inventory::NameType;
use ac_types::ObjectId;
use ac_ui::dialog::{DialogRequest, DialogResult};
use ac_ui::panels::vendor as ids;
use ac_world_interact::vendor::{self as law, StockRow};

use super::app::App;
use super::inventory::ItemDrag;

/// `gmVendorUI::HandleButtonClicks`' close-shop dialog text (§6.6.3 item 2).
pub const LEAVE_TEXT: &str =
    "You have not completed all transactions. Are you sure you want to leave this vendor?";

/// The facts the laws read off one object: the M6 node's for a player item, the
/// materialised stock object's otherwise.
#[derive(Debug, Clone, Copy, Default)]
pub struct ObjFacts {
    pub item_type: u32,
    pub bitfield: u32,
    pub value: u32,
    pub stack: u32,
    pub max_stack: u32,
    pub wcid: u32,
}

impl App {
    /// [`ObjFacts`] for `id`.
    pub fn vendor_facts(&self, id: u32) -> ObjFacts {
        let o = self.session.objects().find(|o| o.gid.0 == id);
        let (item_type, wcid) = o.map_or((0, 0), |o| (o.object_type, o.wcid));
        match self.session.inventory().get(id) {
            Some(n) => ObjFacts {
                item_type,
                wcid,
                bitfield: self.session.object_bitfield(id),
                value: n.weenie.value,
                stack: n.weenie.stack_size,
                max_stack: n.weenie.max_stack_size,
            },
            None => ObjFacts {
                item_type,
                wcid,
                bitfield: o.map_or(0, |o| self.session.object_bitfield(o.gid.0)),
                value: o.and_then(|o| o.value).unwrap_or(0),
                stack: o.and_then(|o| o.stack_size).map_or(0, u32::from),
                max_stack: o.and_then(|o| o.max_stack_size).map_or(0, u32::from),
            },
        }
    }

    /// `GetObjectName(id, kind)` over the same facts (a stock object is not in the M6 tree,
    /// so the directory's name and stack are asked).
    pub fn vendor_name(&self, id: u32, kind: NameType) -> String {
        let Some(o) = self.session.objects().find(|o| o.gid.0 == id) else {
            return format!("{id:#010x}");
        };
        let f = self.vendor_facts(id);
        let name = o.name.text().to_string();
        let plural = o.plural_name.as_ref().map(|p| p.text());
        ac_inventory::object_name(
            &ac_inventory::NameParts {
                name: &name,
                plural: plural.as_deref(),
                stack_size: f.stack,
                bitfield: f.bitfield,
                material_type: o.material_type,
                material: self.material_name(o.material_type),
            },
            kind,
        )
    }

    /// A pack holding something (`GetNumContainedItems` > 0).
    fn vendor_pack_contents(&self, id: u32) -> Vec<u32> {
        crate::items::pack_items(self.session.inventory(), ObjectId(id))
    }

    /// `ItemHolder::GetObjectSplitSize` as §6.6.6 item 2 applies it: the split size when
    /// the object's `_stackSize` ≥ 2, else 1.
    pub fn vendor_split_amount(&self, id: u32) -> i32 {
        if self.vendor_facts(id).stack >= 2 {
            self.split.split_size.max(1) as i32
        } else {
            1
        }
    }

    /// `BuySingleItem(object)` — the quick buy (a stock double-click, "Buy"): §6.6.7 item
    /// 1's preflights and `0x005F`, [`App::vendor_buy_single`] (item VW3).
    pub fn vendor_buy_single_item(&mut self, object: u32) {
        self.vendor_buy_single(object);
    }

    /// `VendorItemsUI::AddToBuyList(object, n)` (§6.6.6 item 2): an existing row has `n`
    /// added — refused when the sum exceeds 5000; a new row is appended; then
    /// `RemoveFromShop`. The Buying page is not refreshed until it is opened.
    pub fn vendor_add_to_buy_list(&mut self, object: u32, n: i32) {
        if let Some(row) = self.vendor.buy.iter_mut().find(|r| r.iid == object) {
            if row.amount + n > law::BUY_ROW_CAP {
                self.add_text_to_scroll(
                    "I can't possibly sell you that much! Please be a little more reasonable.",
                    0x1A,
                    0,
                );
                return;
            }
            row.amount += n;
        } else {
            self.vendor.buy.push(StockRow {
                amount: n,
                iid: object,
            });
        }
        self.vendor_remove_from_shop(object);
        self.vendor_update_buttons();
        self.log(&format!(
            "vendor: {n} {} added to the buy list",
            self.vendor_name(object, NameType::Appropriate)
        ));
    }

    /// `RemoveFromShop(object, amount)` (§6.6.6 item 2): a LIMITED row's displayed stack
    /// drops to min(`amount` − basket, `_maxStackSize`); below 1 the cell is deleted and the
    /// selection cleared.
    fn vendor_remove_from_shop(&mut self, object: u32) {
        let Some(row) = self
            .session
            .vendor_model()
            .stock()
            .iter()
            .find(|r| r.iid == object)
            .copied()
        else {
            return;
        };
        if row.amount == -1 {
            return;
        }
        let basket: i32 = self
            .vendor
            .buy
            .iter()
            .filter(|b| b.iid == object)
            .map(|b| b.amount)
            .sum();
        let f = self.vendor_facts(object);
        let shown = (row.amount - basket).min(f.max_stack as i32);
        if shown < 1 {
            self.vendor.listed.retain(|&id| id != object);
            self.item_notice();
            self.vendor.badges.remove(&object);
            self.item_notice();
            let n = self.vendor.listed.len();
            self.ui.sync_item_scrollable(ids::SHOP_LIST, n);
            self.set_selected(None);
        } else if shown as u32 != f.stack {
            let v = law::rescaled_value(f.value, f.stack, shown as u32);
            self.session.rewrite_stock_stack(object, shown as u16, v);
        }
    }

    /// `AdoptAsContents(buy list, m_buyList, true)` (§6.6.6 item 4): a stackable row is ONE
    /// cell whose object's `_stackSize` is the row's amount (`_value` rescaled); a
    /// non-stackable row of *k* is *k* cells; a pack with contents gets none.
    pub fn vendor_adopt_buy(&mut self) {
        let rows = self.vendor.buy.clone();
        let mut cells = Vec::new();
        for r in rows {
            if !self.vendor_pack_contents(r.iid).is_empty() {
                continue;
            }
            let f = self.vendor_facts(r.iid);
            let k = law::basket_cells(r.amount, f.max_stack, true);
            if f.max_stack > 1 && r.amount as u32 != f.stack {
                let v = law::rescaled_value(f.value, f.stack, r.amount as u32);
                self.session.rewrite_stock_stack(r.iid, r.amount as u16, v);
            }
            cells.extend(std::iter::repeat(r.iid).take(k));
        }
        self.vendor.buy_cells = cells;
        self.item_notice();
        let n = self.vendor.buy_cells.len();
        self.ui.sync_item_scrollable(ids::BUY_LIST, n);
    }

    /// `VendorSellUI`'s adopt: `stacks` = 1 from its `Update` (a stackable row one cell),
    /// 0 from its `OpenVendor` (§6.6.6 item 9 — a stack of *k* drawn as *k* cells until the
    /// Selling tab is next opened). A pack with contents gets none.
    pub fn vendor_adopt_sell(&mut self, stacks: bool) {
        let rows = self.vendor.sell.clone();
        let mut cells = Vec::new();
        for r in rows {
            if !self.vendor_pack_contents(r.iid).is_empty() {
                continue;
            }
            let f = self.vendor_facts(r.iid);
            let k = law::basket_cells(r.amount, f.max_stack, stacks);
            cells.extend(std::iter::repeat(r.iid).take(k));
        }
        self.vendor.sell_cells = cells;
        self.item_notice();
        let n = self.vendor.sell_cells.len();
        self.ui.sync_item_scrollable(ids::SELL_LIST, n);
    }

    /// The two pages' `UpdateTransactionValue` (§6.6.5): *N* = Σ each cell's `_stackSize`
    /// (0 counts 1); Buying's value Σ `VendorSellPrice(object, its _stackSize)`, Selling's
    /// Σ `VendorBuyPrice(object)` (0 for an item the vendor refuses); thousands commas;
    /// Buying's alternate-currency form.
    pub fn vendor_update_transaction_values(&mut self) {
        let Some(profile) = self.session.vendor_model().profile().cloned() else {
            return;
        };
        let items = |n: i64| if n == 1 { "item" } else { "items" };
        let (mut bn, mut bv) = (0i64, 0i64);
        for &id in &self.vendor.buy_cells {
            let f = self.vendor_facts(id);
            bn += i64::from(f.stack.max(1));
            let unit = law::unit_value(f.value, f.stack);
            bv += law::sell_price(unit, f.item_type, profile.sell_price, i64::from(f.stack));
        }
        let (mut sn, mut sv) = (0i64, 0i64);
        for &id in &self.vendor.sell_cells {
            let f = self.vendor_facts(id);
            sn += i64::from(f.stack.max(1));
            let code = law::inq_acceptability(&profile, f.item_type, f.bitfield, f.value, f.stack);
            if code == 0 {
                let unit = law::unit_value(f.value, f.stack);
                let n = if f.stack == 0 { 1 } else { i64::from(f.stack) };
                sv += law::buy_price(unit, f.item_type, profile.buy_price, n);
            }
        }
        let fmt = &self.ui.number_format;
        self.vendor.buy_line = if profile.trade_id != 0 {
            let name = profile.trade_name.text();
            format!("Buying {bn} {} worth {bv} {name}.", items(bn))
        } else {
            format!("Buying {bn} {} worth {}p", items(bn), fmt.int(bv))
        };
        self.vendor.sell_line = format!("Selling {sn} {} worth {}p", items(sn), fmt.int(sv));
    }

    /// A Buying basket change: re-adopt, the texts, the ghosting.
    pub fn vendor_buy_changed(&mut self) {
        self.vendor_adopt_buy();
        self.vendor_update_transaction_values();
        // `VendorBuyUI::Update`'s two lines (§6.6.5).
        self.vendor_write(&crate::play::vendor::VENDOR_BUY_TEXTS);
        self.vendor_update_buttons();
    }

    /// A Selling basket change: re-adopt (stacks = 1), the texts, the ghosting.
    pub fn vendor_sell_changed(&mut self) {
        self.vendor_adopt_sell(true);
        self.vendor_update_transaction_values();
        // `VendorSellUI::Update` / `AddItemToSell`'s two lines (§6.6.5).
        self.vendor_write(&crate::play::vendor::VENDOR_SELL_TEXTS);
        self.vendor_update_buttons();
    }

    /// `Removing %s from shopping list` (`0x1A`, the name at type 2 — §6.6.6 items 4 / 7).
    pub fn vendor_removing_line(&mut self, object: u32) {
        let name = self.vendor_name(object, NameType::Appropriate);
        self.add_text_to_scroll(&format!("Removing {name} from shopping list"), 0x1A, 0);
    }

    /// A Buying row loses one unit (the double-click; "Clear Item" on a non-stackable row)
    /// or goes whole ("Clear Item" on a stackable row); a row left at 0 goes (§6.6.6 item 4).
    pub fn vendor_buy_remove(&mut self, object: u32, double_click: bool) {
        let stackable = self.vendor_facts(object).max_stack > 1;
        let Some(i) = self.vendor.buy.iter().position(|r| r.iid == object) else {
            return;
        };
        if !double_click && stackable {
            self.vendor.buy.remove(i);
        } else {
            self.vendor.buy[i].amount -= 1;
            if self.vendor.buy[i].amount < 1 {
                self.vendor.buy.remove(i);
            }
        }
        self.vendor_buy_changed();
    }

    /// A Selling row removed whole, its sell state cleared (§6.6.6 item 7).
    pub fn vendor_sell_remove(&mut self, object: u32) {
        let Some(i) = self.vendor.sell.iter().position(|r| r.iid == object) else {
            return;
        };
        self.vendor.sell.remove(i);
        if !self.vendor.sell.iter().any(|r| r.iid == object) {
            self.vendor.sell_state.remove(&object);
            self.item_notice();
        }
        self.vendor_sell_changed();
    }

    /// `VendorSellUI::DragItemAcceptable(item, quiet)` (`panels.md` §6.20.6): not the
    /// player's → *"You can only sell items you are carrying"*; a non-empty container is
    /// acceptable without the call; else `InqAcceptability` ≠ 0 → its line. The lines print
    /// only when not quiet (the drop, never the hover).
    pub fn vendor_sell_drag_acceptable(&mut self, item: u32, quiet: bool) -> bool {
        if !self.owned_by_player(item) {
            if !quiet {
                self.add_text_to_scroll("You can only sell items you are carrying", 0x1A, 0);
            }
            return false;
        }
        if !self.vendor_pack_contents(item).is_empty() {
            return true;
        }
        let Some(profile) = self.session.vendor_model().profile().cloned() else {
            return false;
        };
        let f = self.vendor_facts(item);
        let code = law::inq_acceptability(&profile, f.item_type, f.bitfield, f.value, f.stack);
        if code != 0 && !quiet {
            self.add_text_to_scroll(law::refusal_line(code), 0x1A, 0);
        }
        code == 0
    }

    /// A drop on the Selling list (§6.6.6 item 5, `VendorSellUI::AcceptDragObject`):
    /// acceptable → a whole stack goes straight in; a SPLIT stack is split first
    /// (`AttemptToPlaceInContainer(item, player, its own container, 0, 0)`: refused →
    /// *"Cannot split the stack to sell it"*, nothing added; sent → *"Splitting the %s
    /// before selling them"* and the new cell remembered) — then `AddItemToSell(item)`.
    pub fn vendor_sell_drop(&mut self, drag: &ItemDrag) {
        let item = drag.object;
        if item == 0 || !self.vendor_sell_drag_acceptable(item, false) {
            return;
        }
        let selected = self.selected.as_ref().map(|(g, _)| *g) == Some(item);
        let partial =
            selected && self.split.shown && self.split.split_size < self.split.max_split_size;
        if partial {
            let player = self.session.player_id().map_or(0, |p| p.0);
            let own = self
                .session
                .inventory()
                .get(item)
                .map_or(0, |n| n.weenie.container_id);
            let sent = self.run_drop_plan(
                move |ctx| {
                    ac_inventory::place::attempt_to_place_in_container(
                        ctx, item, player, own, false, 0,
                    )
                },
                drag,
            );
            if sent.is_none() {
                self.add_text_to_scroll("Cannot split the stack to sell it", 0x1A, 0);
                return;
            }
            let name = self.vendor_name(item, NameType::Appropriate);
            self.add_text_to_scroll(
                &format!("Splitting the {name} before selling them"),
                0x1A,
                0,
            );
            let f = self.vendor_facts(item);
            self.vendor.pending_split =
                Some((self.vendor.sell_cells.len(), f.wcid, self.split.split_size));
        }
        self.vendor_add_to_sell(item);
    }

    /// Item EXT16: `amount` of a stack onto the Selling list through [`App::vendor_sell_drop`]
    /// — the selection and the split strip set as the player sets them, then the same drop,
    /// so the split-before-sell, its refusal line and the arriving pile are the list's own.
    pub fn vendor_sell_amount(&mut self, item: u32, amount: u32) -> bool {
        if self.vendor.shop_vendor == 0 || !self.owned_by_player(item) {
            return false;
        }
        self.set_selected(Some(item));
        if self.split.shown && amount >= 1 && amount < self.split.max_split_size {
            self.split.split_size = amount;
            self.set_split_draft(amount.to_string());
        }
        self.vendor_sell_drop(&super::inventory::ItemDrag::synthetic(item));
        true
    }

    /// `gmVendorUI::AddItemToSell(item)` (§6.6.6 item 5 — also a 3-D drop on the open
    /// vendor, which asks no acceptability question): `OpenTab(Selling)`,
    /// `SetSelectedObject(item)`, its cell — a pack with contents: *"Selling contents of
    /// %s"* and one cell per DIRECTLY contained item the vendor accepts — the basket
    /// re-recorded from the cells, re-adopted, the texts; `m_last_sale` = 0.
    pub fn vendor_add_to_sell(&mut self, item: u32) {
        if self.vendor.shop_vendor == 0 {
            return;
        }
        self.vendor_open_tab(ids::SELLING_TAB);
        self.set_selected(Some(item));
        let contents = self.vendor_pack_contents(item);
        let mut added = Vec::new();
        if contents.is_empty() {
            added.push(item);
        } else {
            let name = self.vendor_name(item, NameType::Appropriate);
            self.add_text_to_scroll(&format!("Selling contents of {name}"), 0x1A, 0);
            let profile = self.session.vendor_model().profile().cloned();
            for c in contents {
                let f = self.vendor_facts(c);
                let ok = profile.as_ref().is_some_and(|p| {
                    law::inq_acceptability(p, f.item_type, f.bitfield, f.value, f.stack) == 0
                });
                if ok {
                    added.push(c);
                }
            }
        }
        for &id in &added {
            self.vendor.sell_cells.push(id);
            self.item_notice();
            self.vendor.sell_state.insert(id, 1);
            self.item_notice();
        }
        self.vendor_record_sell_from_cells();
        self.vendor.last_sale = 0;
        self.vendor_sell_changed();
        self.log(&format!(
            "vendor: {} added to the sell list ({} row(s))",
            self.vendor_name(item, NameType::Appropriate),
            self.vendor.sell.len()
        ));
    }

    /// `RecordContents(sell cells, 0, stack sizes)` — the basket re-recorded from the
    /// cells in panel order, one row per cell at the object's stack size (0 counts 1).
    fn vendor_record_sell_from_cells(&mut self) {
        let cells = self.vendor.sell_cells.clone();
        self.vendor.sell = cells
            .into_iter()
            .map(|id| StockRow {
                amount: self.vendor_facts(id).stack.max(1) as i32,
                iid: id,
            })
            .collect();
    }

    /// §6.6.6 item 5's last clause, heard on every inbound datagram: the pile a
    /// split-before-sell asked for — an object of the remembered WCID and split size, owned
    /// by the player and not already a Selling cell — takes the remembered cell's place and
    /// the basket is re-recorded.
    pub fn vendor_split_pile_arrived(&mut self) {
        let Some((cell, wcid, size)) = self.vendor.pending_split else {
            return;
        };
        let me = self.session.player_id().map_or(0, |p| p.0);
        let pile = self
            .session
            .inventory()
            .objects()
            .filter(|n| n.id != me && n.weenie.stack_size == size)
            .map(|n| n.id)
            .find(|&id| {
                !self.vendor.sell_cells.contains(&id)
                    && self.owned_by_player(id)
                    && self.vendor_facts(id).wcid == wcid
            });
        let Some(pile) = pile else {
            return;
        };
        self.vendor.pending_split = None;
        if let Some(old) = self.vendor.sell_cells.get(cell).copied() {
            self.vendor.sell_cells[cell] = pile;
            if !self.vendor.sell_cells.contains(&old) {
                self.vendor.sell_state.remove(&old);
                self.item_notice();
            }
            self.vendor.sell_state.insert(pile, 1);
            self.item_notice();
            self.vendor_record_sell_from_cells();
            self.vendor_sell_changed();
            self.log(&format!(
                "vendor: the split's pile {pile:#010x} takes the sell cell {cell}"
            ));
        }
    }

    /// `RecvNotice_ItemListBeginDrag` from the Selling list (§6.6.6 item 7): the cell's
    /// sell state cleared, the row removed, the page refreshed; a split strip →
    /// *"You cannot split items from this panel"* and the split reset to the whole stack.
    pub fn vendor_sell_drag_out(&mut self, object: u32) {
        if self.split.shown && self.split.split_size < self.split.max_split_size {
            self.add_text_to_scroll("You cannot split items from this panel", 0x1A, 0);
            self.split.split_size = self.split.max_split_size;
            self.item_notice();
            self.set_split_draft(self.split.split_size.to_string());
            let has = self.selected.is_some();
            self.ui.set_stack_strip(&self.split, has, true);
        }
        self.vendor_sell_remove(object);
    }

    /// Global message 3 (§6.6.6 item 6): while the window is shown, a drag is in progress,
    /// the cursor strictly inside the window's screen box and the open page is not Selling
    /// → `OpenTab(Selling)`.
    pub fn vendor_drag_over_tick(&mut self) {
        if !self.drag.is_some_and(|d| d.active) {
            return;
        }
        let Some((root, _)) = self.vendor_panel() else {
            return;
        };
        if !self.ui.gameplay.is_shown(root) {
            return;
        }
        let r = self.ui.gameplay.abs_rect(root);
        let (x, y) = (self.cursor.0 as i32, self.cursor.1 as i32);
        if !(x > r.x && y > r.y && x < r.x + r.w && y < r.y + r.h) {
            return;
        }
        let (Some(wp), Some(host)) = (self.ui.wprops, self.ui.index_of(ids::TAB_HOST)) else {
            return;
        };
        if self.ui.gameplay.panel_open_page(&wp, host) != Some(ids::SELLING_PAGE) {
            self.vendor_open_tab(ids::SELLING_TAB);
        }
    }

    /// §6.6.3 item 2: a type-1 callback dialog with the literal, default Yes / No;
    /// `m_curDialogContext` latches.
    pub fn vendor_make_leave_dialog(&mut self) {
        let req = DialogRequest::confirmation(LEAVE_TEXT);
        match self.make_dialog(req) {
            Ok(ctx) => {
                self.ui.fit_dialog(&mut self.dialogs, ctx);
                self.vendor.leave_dialog_ctx = Some(ctx);
            }
            Err(e) => self.log(&format!("vendor: the leave dialog: {e:?}")),
        }
    }

    /// `CloseVendorDialogCallback`: the latched context; Yes (`0x92` true) →
    /// `SendNotice_CloseVendor(false)` → `SetVisible(false)`; No → nothing. Answers whether
    /// the context was the vendor's.
    pub fn vendor_close_dialog(&mut self, context: u32, result: DialogResult) -> bool {
        if self.vendor.leave_dialog_ctx != Some(context) {
            return false;
        }
        self.vendor.leave_dialog_ctx = None;
        if result == DialogResult::Yes {
            self.vendor_panel_visible(false);
        }
        true
    }
}

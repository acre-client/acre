//! The vendor window in play — `gmVendorUI` (`ui/panels.md` §6.6) over the M11 shop state,
//! item VW1: the open, the close, the layout and the stock.
//!
//! The wire and `ClientUISystem`'s fields are `ac_world_interact::vendor::VendorModel`
//! (applied by the session, which also materialises and releases the stock objects); this
//! module is the PANEL: `OpenVendor` on every `0x0062` (§6.6.2 — the range watch on the
//! vendor's `_useRadius`, the tab the mode names, the category menu, the stock cells, the
//! env band's show), the five closes and the hide arm (§6.6.3), the Items page's two info
//! lines and the purse lines (§6.6.5), and the button ghosting (§6.6.4). The baskets are
//! kept here (`{amount, iid}` rows, emptied or kept exactly as §6.6.3 item 5 says), but
//! nothing in VW1 fills them — the gestures, the basket cells and texts and the sends are
//! items VW2 / VW3, and each of their entry points below says so and does nothing.

use std::collections::HashMap;

use ac_dat::uilayout::PropValue;
use ac_proto::vendor::VendorInfo;
use ac_types::ObjectId;
use ac_ui::panels::vendor as ids;
use ac_ui::tree::{ListBoxMessage, ListBoxPress, STATE_GHOSTED, STATE_NORMAL};
use ac_world_interact::vendor::{self as law, vocab, OpenOutcome, StockCell, StockRow};

use super::app::App;
use super::trade::ENV_WINDOW;
use crate::rangecheck::RangeHandler;

/// `CHECK_GROUND_OBJECT_INTERVAL` — the vendor watch's interval (§6.6.2 item 3.4).
pub const CHECK_GROUND_OBJECT_INTERVAL: f64 = 1.0;
/// `0x0DC41CB0` — §6.18's split-default-to-one mask for stock rows (§6.6.6 item 1).
pub const SPLIT_DEFAULT_ONE_TYPES: u32 = 0x0DC4_1CB0;

/// `UIElement_Menu`'s MASTER_PROPERTY ids (`widgets.md` §4.9): the popup root, its
/// ListBox, the row template, the two layouts, the value plate.
const MENU_LISTBOX: u32 = 0x2;
const MENU_POPUP: u32 = 0x6;
const MENU_POPUP_LAYOUT: u32 = 0x7;
const MENU_SELECTION_DISPLAY: u32 = 0x8;
const MENU_TEXT_ITEM: u32 = 0x9;
const MENU_TEXT_ITEM_LAYOUT: u32 = 0xA;
/// `UICore_ListBox_max_columns` (0x5F, `widgets.md` §4.3).
const LISTBOX_MAX_COLUMNS: u32 = 0x5F;

/// `m_itemTypeMenu`'s code-built rows (`VendorItemsUI::OpenVendor`, §6.6.4) and its popup.
#[derive(Debug, Default)]
pub struct VendorMenu {
    pub popup: Option<usize>,
    pub list: Option<usize>,
    /// The rows' tree indices, their labels and their `UI_Vendor_ShopFilters` masks.
    pub rows: Vec<usize>,
    pub labels: Vec<&'static str>,
    pub masks: Vec<u32>,
    /// The ListBox's selected row.
    pub selected: Option<usize>,
    pub open: bool,
}

/// `gmVendorUI`'s panel state (§6.6.10's list, the part VW1 owns).
#[derive(Debug, Default)]
pub struct VendorPanel {
    /// `shopVendorID` — the vendor the window is open on; 0 when none.
    pub shop_vendor: u32,
    /// The two baskets, `{amount, iid}` rows in panel order (§6.6.10).
    pub buy: Vec<StockRow>,
    pub sell: Vec<StockRow>,
    /// The two basket lists' cells, object ids in panel order — `AdoptAsContents`'
    /// output (§6.6.6 items 4 / 9), re-built only where retail re-adopts.
    pub buy_cells: Vec<u32>,
    pub sell_cells: Vec<u32>,
    /// The two basket pages' first lines, written by `UpdateTransactionValue` where retail
    /// runs it (§6.6.5) — not read-through: the cells' objects are shared with the stock
    /// list, whose law rewrites their `_stackSize`.
    pub buy_line: String,
    pub sell_line: String,
    /// `ACCWeenieObject::sellState` per object — client-local, 0 absent (§6.7.4 item 4's
    /// sell half; the cell's `0x10000437` mark).
    pub sell_state: HashMap<u32, u32>,
    /// §6.6.6 item 5's split-before-sell: the remembered cell's index, the WCID and the
    /// split size the new pile will arrive with.
    pub pending_split: Option<(usize, u32, u32)>,
    /// The leave dialog's context (§6.6.3 item 2, `m_curDialogContext`).
    pub leave_dialog_ctx: Option<u32>,
    /// `m_last_sale` (§6.6.5).
    pub last_sale: i64,
    /// `m_shopList`'s cells, object ids in listed order (§6.6.4 `UpdateItemsList`).
    pub listed: Vec<u32>,
    /// `UIElement_UIItem::m_quantity` per listed cell — sticky until the list is
    /// emptied (`widgets.md` §4.2's show rule; `UpdateQuantityOverlay` its one writer).
    pub badges: HashMap<u32, u32>,
    pub menu: VendorMenu,
}

/// The Items page's two lines (`VendorItemsUI::UpdateItemsUI`, §6.6.5).
pub const VENDOR_ITEMS_TEXTS: [u32; 2] = [ids::ITEM_NAME_TEXT, ids::ITEM_COST_TEXT];
/// The Buying page's two lines (`UpdateTransactionValue`, `UpdateTotalValue`).
pub const VENDOR_BUY_TEXTS: [u32; 2] = [ids::BUY_LIST_TEXT, ids::BUY_PURSE_TEXT];
/// The Selling page's two lines.
pub const VENDOR_SELL_TEXTS: [u32; 2] = [ids::SELL_LIST_TEXT, ids::SELL_PURSE_TEXT];

impl App {
    /// The vendor panel's root in this tree — the env window's child holding the tab host
    /// (the base-referenced root takes its referencing element's id, `0x10000062`) — and
    /// its `PanelID`.
    pub fn vendor_panel(&self) -> Option<(usize, u32)> {
        let mgr = &self.ui.gameplay;
        let shell = mgr.get_element(ENV_WINDOW)?;
        let mut n = mgr.get_element(ids::TAB_HOST)?;
        while mgr.elements[n].parent != Some(shell) {
            n = mgr.elements[n].parent?;
        }
        Some((n, self.ui.input.panel_id_of(mgr, n)?))
    }

    /// Is the vendor window shown?
    pub fn vendor_shown(&self) -> bool {
        self.vendor_panel()
            .is_some_and(|(root, _)| self.ui.gameplay.is_shown(root))
    }

    /// `SetVisible` on the vendor panel → element `0x18` → `gmEnvPanelUI`'s law
    /// (`panels.md` §5.4.3, §6.6.2 item 4): a different shown child is hidden first, then
    /// `ResizeTo(env width, the child's height)`, then the env window is shown. A hide of
    /// the shown child hides the env window. Every env child whose effective visibility
    /// dropped runs its own hide arm (the trade panel's §6.7.1 item 4, this one's §6.6.3
    /// item 4).
    pub fn vendor_panel_visible(&mut self, shown: bool) {
        let Some((root, pid)) = self.vendor_panel() else {
            self.log("vendor: the classic_vendor panel is not in the gameplay tree");
            return;
        };
        self.env_panel_visible(root, pid, shown);
    }

    /// `ClientUISystem::Handle_VendorInfo` → `gmVendorUI::OpenVendor` (§6.6.2 items 2–3),
    /// on one applied `0x0062`. The session has already stored `vendorID`, cleared the
    /// shop gate under §3.15.6's two-part test, released another vendor's stock and
    /// materialised this one's.
    pub fn vendor_notice(&mut self, info: &VendorInfo, outcome: &OpenOutcome) {
        let vendor = info.vendor;
        // Handle_VendorInfo step 1, `SetGroundObject(0, 1)` (item LT1).
        self.set_ground_object(0, true);
        // 3.1 `UpdateTotalValue` — the texts are re-composed below from PropertyInt 20.
        // 3.3 `CloseVendor(same)` when a vendor is open.
        let same = self.vendor.shop_vendor == vendor;
        if self.vendor.shop_vendor != 0 {
            if same {
                // `ResetShopState(true)`: only the profile and stock list are freed (the
                // model replaced them) — the baskets and the sub-UIs are left alone.
            } else {
                // The three sub-UIs' `CloseVendor`, the range handler unregistered,
                // `ResetShopState(false)` — the baskets are lost (the session released
                // the old stock already).
                self.vendor_sub_uis_close();
                self.range_checks.unregister_all(RangeHandler::Vendor);
                self.vendor_reset_baskets();
            }
        }
        // 3.4 `shopVendorID` = vendor; its weenie known → the range handler on its
        // `_useRadius`, radii on, full 3-D, every 1.0 s, no timeout.
        self.vendor.shop_vendor = vendor;
        self.item_notice();
        self.vendor_register_range(vendor);
        // 3.6 not same: mode 2 → the Items tab, 3 → Selling; `m_last_sale` = 0. Same: no
        // tab change; every buy-basket row whose object is no longer stocked is removed.
        if same {
            let stock = self.session.vendor_model().stock().to_vec();
            self.vendor
                .buy
                .retain(|r| stock.iter().any(|s| s.iid == r.iid));
        } else {
            let tab = if outcome.mode == vocab::SHOP_MODE_SELL {
                ids::SELLING_TAB
            } else {
                ids::ITEMS_TAB
            };
            self.vendor_open_tab(tab);
        }
        // 3.7 the sub-UIs' `OpenVendor(same)`: Items rebuilds the category menu (and,
        // through the menu's selection, the stock cells); Buying re-adopts its basket when
        // same, else only empties its cells; Selling re-adopts with stacks = 0 (§6.6.6
        // item 9).
        self.vendor_build_category_menu();
        if same {
            self.vendor_adopt_buy();
        } else {
            self.vendor.buy_cells.clear();
            self.item_notice();
        }
        self.vendor_adopt_sell(false);
        self.vendor_update_transaction_values();
        // Step 1's `UpdateTotalValue`; step 7's `VendorBuyUI::OpenVendor(same)` writes the
        // Buying lines only when the vendor is the same (`VendorSellUI::OpenVendor` no text).
        self.vendor_update_total_value();
        if same {
            self.vendor_write(&VENDOR_BUY_TEXTS);
        }
        // 3.9 `SetVisible(true)` → the env law.
        self.vendor_panel_visible(true);
        self.vendor_update_buttons();
        self.log(&format!(
            "vendor: {} open (0x0062 mode {}, {} stock rows{}) — {} tab",
            self.object_name(vendor),
            outcome.mode,
            info.stock.len(),
            if same { ", the same vendor" } else { "" },
            if same {
                "kept the"
            } else if outcome.mode == vocab::SHOP_MODE_SELL {
                "the Selling"
            } else {
                "the Items"
            }
        ));
        // Handle_VendorInfo step 4: a drag-to-sell's item → `AddItemToSell`.
        if let Some(item) = outcome.add_to_sell {
            self.vendor_add_item_to_sell(item);
        }
    }

    /// §6.6.2 item 3.4: `RegisterObjectRangeHandler(vendor, _useRadius, useRadii 1,
    /// ignoreZ 0, 1.0, 0)` — only when the vendor's weenie is known.
    fn vendor_register_range(&mut self, vendor: u32) {
        // A create with no `_useRadius` (header bit `0x20` clear) leaves `Reset`'s 0.0, and
        // `OpenVendor` registers with no test of the value (§6.6.3 item 1, A·R266): range
        // 0.0, radii on — the window closes on the first 1-s test unless the cylinders
        // touch. No fallback radius (item VW4).
        let radius = self
            .session
            .objects()
            .find(|o| o.gid.0 == vendor)
            .map(|o| o.use_radius.unwrap_or(0.0));
        match radius {
            Some(r) => {
                let now = self.now();
                self.range_checks.register(
                    RangeHandler::Vendor,
                    vendor,
                    f64::from(r),
                    true,
                    false,
                    CHECK_GROUND_OBJECT_INTERVAL,
                    0.0,
                    now,
                );
                self.log(&format!(
                    "vendor: watching {} at its _useRadius {r} m every {CHECK_GROUND_OBJECT_INTERVAL} s",
                    self.object_name(vendor)
                ));
            }
            None => self.log("vendor: the vendor's weenie is not known — no range watch"),
        }
    }

    /// `gmVendorUI::OpenTab(tab)`: the tab host opens the page, `m_last_sale` = 0, and the
    /// page's element message `0x2C` refreshes it (§6.6.6's listener).
    pub fn vendor_open_tab(&mut self, tab: u32) {
        let (Some(wp), Some(host)) = (self.ui.wprops, self.ui.index_of(ids::TAB_HOST)) else {
            return;
        };
        let _ = ac_ui::panel::open_tab(&mut self.ui.gameplay, &wp, host, tab);
        self.vendor.last_sale = 0;
        // The tab host's `Update` raised `0x2C` → `gmVendorUI`'s listener (item WG1).
        self.deliver_element_messages();
    }

    /// Element message `0x2C` from the tab host (§6.6.6): the newly open page refreshes —
    /// Items → `UpdateItemsList(0, 0)`; Buying / Selling → `Update` (item VW2's basket
    /// re-adopt; nothing to do while their cells bind nothing).
    pub fn vendor_page_opened(&mut self) {
        let (Some(wp), Some(host)) = (self.ui.wprops, self.ui.index_of(ids::TAB_HOST)) else {
            return;
        };
        match self.ui.gameplay.panel_open_page(&wp, host) {
            Some(ids::ITEMS_PAGE) => self.vendor_update_items_list(0, false),
            // `VendorBuyUI::Update` / `VendorSellUI::Update`: re-adopt (Selling with
            // stacks = 1), the texts, the buttons.
            Some(ids::BUYING_PAGE) => {
                self.vendor_adopt_buy();
                self.vendor_update_transaction_values();
                self.vendor_write(&VENDOR_BUY_TEXTS);
            }
            Some(ids::SELLING_PAGE) => {
                self.vendor_adopt_sell(true);
                self.vendor_update_transaction_values();
                self.vendor_write(&VENDOR_SELL_TEXTS);
            }
            _ => {}
        }
        self.vendor_update_buttons();
    }

    /// A tab click the generic tab row just handled: when its host is the vendor's, the
    /// `0x2C` refresh (§6.6.6).
    /// `VendorItemsUI::OpenVendor`'s menu (§6.6.4): emptied, then one text row per
    /// category some stock object's `ITEM_TYPE` shares a bit with, in the fixed order,
    /// each carrying its mask in `UI_Vendor_ShopFilters`; the previous index clamped
    /// (min(previous, rows − 1), 0 when negative) is selected with the broadcast —
    /// message 4 → the menu's message 7 → `UpdateItemsList(0, 1)`.
    pub fn vendor_build_category_menu(&mut self) {
        let types: Vec<u32> = self
            .session
            .vendor_model()
            .stock()
            .iter()
            .filter_map(|r| {
                self.session
                    .objects()
                    .find(|o| o.gid.0 == r.iid)
                    .map(|o| o.object_type)
            })
            .collect();
        let cats: Vec<(&'static str, u32)> = law::CATEGORIES
            .iter()
            .copied()
            .filter(|(_, mask)| types.iter().any(|t| t & mask != 0))
            .collect();
        // U96 (A·R266) step 1 — BEFORE anything is emptied: the stock list's horizontal
        // scroll offset and the menu's selected index (−1 after a close → row 0).
        let list = self.ui.index_of(ids::SHOP_LIST);
        let saved = list.map(|l| self.ui.gameplay.elements[l].scroll_offset);
        let previous = self.vendor.menu.selected.unwrap_or(0);
        // Step 2: the menu emptied, the categories appended.
        self.vendor_menu_set_rows(&cats);
        let row = previous.min(cats.len().saturating_sub(1));
        // Step 3: the row selected with the broadcast → `UpdateItemsList(0, 1)` (refill,
        // the first listed object selected, `ScrollToShow(0)`).
        if cats.is_empty() {
            self.vendor.menu.selected = None;
            self.vendor_menu_set_plate("");
            // No row: the stock list is emptied under an empty filter.
            self.vendor_update_items_list(0, true);
        } else {
            self.vendor_menu_select(row);
        }
        // Step 4, last: `ScrollToX(saved)` — `SetScrollableXY(saved, current y)` through
        // `widgets.md` §4.3.1's clamp; so a re-send of the open vendor keeps the category
        // and the offset, even with the first object now scrolled out of view.
        if let (Some(l), Some((sx, _)), Some(wp)) = (list, saved, self.ui.wprops) {
            let y = self.ui.gameplay.elements[l].scroll_offset.1;
            if self.ui.gameplay.set_scrollable_xy(&wp, l, sx, y) {}
        }
    }

    /// The menu's selected row → the value plate (`NewSelection`, `widgets.md` §4.9) and
    /// message 7 → `UpdateItemsList(0, 1)` (§6.6.6).
    fn vendor_menu_select(&mut self, row: usize) {
        self.vendor.menu.selected = Some(row);
        let label = self.vendor.menu.labels.get(row).copied().unwrap_or("");
        self.vendor_menu_set_plate(label);
        // The ListBox's `SetSelectedItem` — its selected row is the one a press re-selects
        // (message 4 vs 0x43, [`App::listbox_press`]) — then its state 6 on the selected row,
        // 1 on the rest (§4.9).
        let rows = self.vendor.menu.rows.clone();
        if let (Some(&r), Some(wp)) = (rows.get(row), self.ui.wprops) {
            if let Some(list) = self.ui.gameplay.listbox_of(r) {
                self.ui.gameplay.listbox_select(&wp, list, Some(r));
            }
        }
        for (i, r) in rows.into_iter().enumerate() {
            self.ui
                .gameplay
                .set_state(r, if i == row { 6 } else { STATE_NORMAL });
        }
        self.vendor_update_items_list(0, true);
    }

    /// `VendorItemsUI::UpdateItemsList(filter, select_first)` (§6.6.4): the list emptied;
    /// *filter* = the argument or the selected row's mask; the stock walked in wire order,
    /// a row listed when its type shares a bit with *filter*, the display stack written
    /// back; a pack with contents never listed; *select_first* → the first listed object
    /// selected; `ScrollToShow(0)`.
    pub fn vendor_update_items_list(&mut self, filter: u32, select_first: bool) {
        let filter = if filter != 0 {
            filter
        } else {
            self.vendor
                .menu
                .selected
                .and_then(|r| self.vendor.menu.masks.get(r).copied())
                .unwrap_or(0)
        };
        // Emptying the list destroys its cells, and with them their sticky quantities.
        self.vendor.listed.clear();
        self.item_notice();
        self.vendor.badges.clear();
        self.item_notice();
        let stock = self.session.vendor_model().stock().to_vec();
        let mut listed = Vec::new();
        for row in stock {
            let Some(o) = self.session.objects().find(|o| o.gid.0 == row.iid) else {
                continue;
            };
            if o.object_type & filter == 0 {
                continue;
            }
            let (stack, value, max_stack) = (
                u32::from(o.stack_size.unwrap_or(0)),
                o.value.unwrap_or(0),
                u32::from(o.max_stack_size.unwrap_or(0)),
            );
            let basket: i32 = self
                .vendor
                .buy
                .iter()
                .filter(|b| b.iid == row.iid)
                .map(|b| b.amount)
                .sum();
            match law::stock_cell(row.amount, basket, max_stack) {
                StockCell::Hidden => continue,
                StockCell::Listed(Some(new)) if new != stack => {
                    let v = law::rescaled_value(value, stack, new);
                    self.session.rewrite_stock_stack(row.iid, new as u16, v);
                }
                StockCell::Listed(_) => {}
            }
            // Item 4: a pack with contents is never listed.
            let contents = crate::items::pack_items(self.session.inventory(), ObjectId(row.iid));
            if !contents.is_empty() {
                continue;
            }
            listed.push(row.iid);
        }
        let first = listed.first().copied();
        self.vendor.listed = listed;
        self.item_notice();
        let n = self.vendor.listed.len();
        self.ui.sync_item_scrollable(ids::SHOP_LIST, n);
        if select_first {
            if let Some(first) = first {
                self.set_selected(Some(first));
            }
        }
        self.item_list_scroll_to_show(ids::SHOP_LIST, n, 0);
        self.vendor_selection_refresh();
    }

    /// `gmVendorUI::RecvNotice_SetSelectedItem` → the sub-UIs' `HandleSetSelectedItem`:
    /// `UpdateQuantityOverlay` (the selected listed cell's `m_quantity` ← its stock row's
    /// `amount`, < 1 → hidden, sticky on the cell), the info lines and the ghosting.
    pub fn vendor_selection_changed(&mut self) {
        if self.vendor.shop_vendor == 0 {
            return;
        }
        self.vendor_selection_refresh();
    }

    fn vendor_selection_refresh(&mut self) {
        let sel = self.selected.as_ref().map(|(g, _)| *g);
        if let Some(id) = sel.filter(|id| self.vendor.listed.contains(id)) {
            let amount = self
                .session
                .vendor_model()
                .stock()
                .iter()
                .find(|r| r.iid == id)
                .map_or(-1, |r| r.amount);
            if amount < 1 {
                self.vendor.badges.remove(&id);
                self.item_notice();
            } else {
                self.vendor.badges.insert(id, amount as u32);
                self.item_notice();
            }
        }
        // `UpdateItemsUI` on the selection change (§6.6.5).
        self.vendor_write(&VENDOR_ITEMS_TEXTS);
        self.vendor_update_buttons();
    }

    /// §6.6.4's ghosting, over the three pages' buttons: state 1 or `0xD`.
    pub fn vendor_update_buttons(&mut self) {
        let sel = self.selected.as_ref().map(|(g, _)| *g);
        let listed = sel.is_some_and(|id| self.vendor.listed.contains(&id));
        let in_buy = sel.is_some_and(|id| self.vendor.buy.iter().any(|r| r.iid == id));
        let in_sell = sel.is_some_and(|id| self.vendor.sell.iter().any(|r| r.iid == id));
        // "while the page's list holds at least one cell" (§6.6.4).
        let (any_buy, any_sell) = (
            !self.vendor.buy_cells.is_empty(),
            !self.vendor.sell_cells.is_empty(),
        );
        let state = |on: bool| if on { STATE_NORMAL } else { STATE_GHOSTED };
        for (id, on) in [
            (ids::BUY_BUTTON_ITEMS, listed),
            (ids::ADD_BUTTON, listed),
            (ids::BUY_ALL_BUTTON, any_buy),
            (ids::BUY_CLEAR_LIST, any_buy),
            (ids::BUY_BUTTON, in_buy),
            (ids::BUY_CLEAR_ITEM, in_buy),
            (ids::SELL_ALL_BUTTON, any_sell),
            (ids::SELL_CLEAR_LIST, any_sell),
            (ids::SELL_BUTTON, in_sell),
            (ids::SELL_CLEAR_ITEM, in_sell),
        ] {
            if let Some(e) = self.ui.index_of(id) {
                self.ui.gameplay.set_button_state(e, state(on));
            }
        }
    }

    /// The six texts (§6.6.5): the Items page's two lines (`UpdateItemsUI` — cleared when
    /// the selection is not a listed stock cell) and the two basket pages' lines
    /// (`UpdateTotalValue`). `m_totalValue` is PropertyInt 20, 0 with no player
    /// description. Composed read-through at every UI build: retail re-runs these writers
    /// on the selection, coin (quality `0x14`) and split-slider (`0x4DD264`) notices, and
    /// composing from the same inputs on every build is what those refreshes produce.
    pub fn vendor_texts(&self) -> Vec<(u32, String)> {
        let fmt = &self.ui.number_format;
        let coin = self.coin_value().unwrap_or(0);
        let Some(profile) = self.session.vendor_model().profile() else {
            return Vec::new();
        };
        let alt = profile.trade_id != 0;
        let trade_name = profile.trade_name.text().to_string();
        let trade_left = i64::from(profile.trade_num) - self.vendor.last_sale;
        let mut texts = Vec::new();
        // The Items page.
        let sel = self.selected.as_ref().map(|(g, _)| *g);
        let (name_line, cost_line) = match sel.filter(|id| self.vendor.listed.contains(id)) {
            Some(id) => {
                let split = i64::from(self.split.split_size.max(1));
                let o = self.session.objects().find(|o| o.gid.0 == id);
                let (singular, plural, unit, item_type) = match o {
                    Some(o) => {
                        let name = o.name.text().to_string();
                        let plural = o.plural_name.as_ref().map(|p| p.text());
                        let parts = ac_inventory::NameParts {
                            name: &name,
                            plural: plural.as_deref(),
                            stack_size: u32::from(o.stack_size.unwrap_or(0)),
                            bitfield: self.session.object_bitfield(o.gid.0),
                            material_type: o.material_type,
                            material: self.material_name(o.material_type),
                        };
                        (
                            ac_inventory::object_name(&parts, ac_inventory::NameType::Singular),
                            ac_inventory::object_name(&parts, ac_inventory::NameType::Plural),
                            law::unit_value(
                                o.value.unwrap_or(0),
                                u32::from(o.stack_size.unwrap_or(0)),
                            ),
                            o.object_type,
                        )
                    }
                    None => (String::new(), String::new(), 0, 0),
                };
                let name_line = if split < 2 {
                    singular
                } else {
                    format!("{split} {plural}")
                };
                let price = law::sell_price(unit, item_type, profile.sell_price, split);
                let cost_line = if alt {
                    format!(
                        "This item costs {price} {trade_name}. You have {trade_left} {trade_name}."
                    )
                } else {
                    format!(
                        "{} {}p (you have {}p)",
                        if split <= 1 { "costs" } else { "cost" },
                        fmt.int(price),
                        fmt.int(coin)
                    )
                };
                (name_line, cost_line)
            }
            None => (String::new(), String::new()),
        };
        texts.push((ids::ITEM_NAME_TEXT, name_line));
        texts.push((ids::ITEM_COST_TEXT, cost_line));
        // The basket pages: the first lines as `UpdateTransactionValue` last wrote them;
        // the purse lines (`UpdateTotalValue`, every coin change) read through.
        texts.push((ids::BUY_LIST_TEXT, self.vendor.buy_line.clone()));
        if alt {
            texts.push((
                ids::BUY_PURSE_TEXT,
                format!("You have {trade_left} {trade_name}."),
            ));
        } else {
            texts.push((ids::BUY_PURSE_TEXT, format!("You have {}p", fmt.int(coin))));
        }
        // The Selling page — no alternate-currency form.
        texts.push((ids::SELL_LIST_TEXT, self.vendor.sell_line.clone()));
        texts.push((ids::SELL_PURSE_TEXT, format!("You have {}p", fmt.int(coin))));
        texts
    }

    /// `ResetShopState`'s basket half: every sell-basket object's sell state → 0, both
    /// baskets emptied.
    /// `SetText` on the vendor texts named (§6.6.5, A·R296; item DD1 stage 3): each an
    /// uncompared `ClearAllText` + `AppendStringInfo`, so every call marks its Text's box.
    /// The Items page's two lines are `UpdateItemsUI`'s ([`VENDOR_ITEMS_TEXTS`]); the
    /// Buying and Selling pairs are each page's `UpdateTransactionValue` and
    /// `UpdateTotalValue`.
    pub fn vendor_write(&mut self, which: &[u32]) {
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let texts = self.vendor_texts();
        let w = texts
            .into_iter()
            .filter(|(id, _)| which.contains(id))
            .flat_map(|(id, t)| {
                self.ui
                    .gameplay
                    .find_all(id)
                    .into_iter()
                    .map(move |i| (i, crate::panels::held::Held::Text(Some(t.clone()))))
            })
            .collect();
        crate::panels::held::apply(&mut self.ui.gameplay, entry, w);
    }

    /// `RecvNotice_StackSliderChanged` (`0x4DD264`, registered only while a vendor is open,
    /// §6.6.6 item 3): the Items page's lines re-run.
    pub fn vendor_split_changed(&mut self) {
        if self.vendor.shop_vendor != 0 {
            self.vendor_write(&VENDOR_ITEMS_TEXTS);
        }
    }

    /// `gmVendorUI::UpdateTotalValue` (§6.6.5): `m_totalValue` ← PropertyInt 20, then
    /// `UpdateItemsUI`, Buying line 2, Selling line 2 — on the coins' quality change and at
    /// `OpenVendor` step 1.
    pub fn vendor_update_total_value(&mut self) {
        self.vendor_write(&[
            ids::ITEM_NAME_TEXT,
            ids::ITEM_COST_TEXT,
            ids::BUY_PURSE_TEXT,
            ids::SELL_PURSE_TEXT,
        ]);
    }

    fn vendor_reset_baskets(&mut self) {
        self.vendor.sell_state.clear();
        self.item_notice();
        self.vendor.buy.clear();
        self.vendor.sell.clear();
        self.vendor.pending_split = None;
    }

    /// The three sub-UIs' `CloseVendor` (§6.6.3 item 4.1): Items empties the stock cells,
    /// `ScrollToShow(0)`, empties the category menu; Buying and Selling empty their cells.
    fn vendor_sub_uis_close(&mut self) {
        let filled = !self.vendor.listed.is_empty();
        self.vendor.listed.clear();
        self.item_notice();
        self.vendor.badges.clear();
        self.item_notice();
        // `ItemList_Flush` clears the cells' contents, not the rows, so after any fill the
        // row count is non-zero and `ScrollToShow(0)` runs — the offset back to 0 (U96).
        // `ScrollToShow(0)` is `SetScrollableXY(0, 0)` — both axes (§4.3.1 item 2, item WG1).
        if let (true, Some(l), Some(wp)) =
            (filled, self.ui.index_of(ids::SHOP_LIST), self.ui.wprops)
        {
            self.ui.gameplay.scroll_to_show_at(&wp, l, (0, 0));
        }
        self.ui.sync_item_scrollable(ids::SHOP_LIST, 0);
        self.vendor_menu_close();
        self.vendor_menu_set_rows(&[]);
        self.vendor_menu_set_plate("");
        self.vendor.menu.selected = None;
        self.vendor.buy_cells.clear();
        self.item_notice();
        self.vendor.sell_cells.clear();
        self.item_notice();
    }

    /// `gmVendorUI::OnVisibilityChanged(false)` (§6.6.3 item 4), in order: the sub-UIs'
    /// `CloseVendor`; the range handler unregistered; `ResetShopState(false)` and
    /// `ClientUISystem::CloseVendor(false)` (the session releases the stock and clears
    /// `vendorID` — nothing is sent); the split notice unregistered (read-through here);
    /// the leave dialog closed.
    pub fn vendor_on_hidden(&mut self) {
        if self.vendor.shop_vendor == 0 {
            return;
        }
        let vendor = self.vendor.shop_vendor;
        self.vendor_sub_uis_close();
        self.range_checks.unregister_all(RangeHandler::Vendor);
        self.vendor_reset_baskets();
        self.vendor.shop_vendor = 0;
        self.item_notice();
        self.vendor.last_sale = 0;
        for ev in self.session.close_vendor() {
            if let Err(e) = self.on_event(&ev) {
                self.log(&format!("vendor: {e}"));
            }
        }
        // 6. the leave dialog closed, if one is up. One still WAITING behind another queue-2 box
        // is `panels.md` §6.19.1 (g) row 3 (retail faults in `CloseVendorDialogCallback`): the
        // shared body's waiting arm drops it with no notice; the latch is taken above (POP11).
        if let Some(ctx) = self.vendor.leave_dialog_ctx.take() {
            self.close_dialog(ctx, ac_ui::dialog::DialogResult::No);
        }
        self.log(&format!(
            "vendor: {} closed — nothing sent (§3.15.5)",
            self.object_name(vendor)
        ));
    }

    /// `ClientUISystem::CleanUpGameUI` — its one caller `OnEndCharacterSession`, the
    /// character leaving the world (§6.6.3 item 3, A·R266), in order:
    /// `CM_Trade::SendNotice_CloseTrade(0x451)` → the trade panel's `RecvNotice_CloseTrade`
    /// (`panels.md` §6.7.7 — item TR3); with `vendorID` ≠ 0, `vendorID` = 0 and `SendNotice_CloseVendor(false)`
    /// → the hide arm; `SetGroundObject(0, 1)` — this client opens no ground object;
    /// `SetSelectedObject(0, 0)`. Nothing about the vendor is sent.
    pub fn clean_up_game_ui(&mut self) {
        // First: `CM_Trade::SendNotice_CloseTrade(0x451)` → the trade panel's `Reset` + the
        // partner name blanked (`panels.md` §6.7.7, item TR3).
        self.trade_recv_close_trade(0x451, &[]);
        if self.session.vendor_model().vendor().is_some() || self.vendor.shop_vendor != 0 {
            self.log("vendor: the character session ends — CleanUpGameUI closes the window");
            self.vendor_panel_visible(false);
        }
        // The gameplay root's `SetVisible(0)` reaches a shown ground window first — its
        // `CloseCurrentContainer` Use (`panels.md` §6.26.6 item 4, a composed row) — then
        // `SetGroundObject(0, 1)` (items LT1 / LT2).
        self.ground_panel_hide();
        self.set_ground_object(0, true);
        // `CleanUpGameUI` sets `targetWillinglyLost` before its deselect (§6.11.6.4).
        self.target_willingly_lost = true;
        self.set_selected(None);
    }

    /// `gmVendorUI::OnObjectRangeExit(id)` (§6.6.3 item 1): the open vendor →
    /// `SetVisible(false)`.
    pub fn vendor_range_exit(&mut self, id: u32) {
        if id == 0 || id != self.vendor.shop_vendor {
            return;
        }
        self.log(&format!(
            "vendor: {} left the use radius — the window closes",
            self.object_name(id)
        ));
        self.vendor_panel_visible(false);
    }

    /// `gmVendorUI::HandleButtonClicks` (element message 1). The close button (§6.6.3
    /// item 2): both baskets empty → hidden at once; otherwise the leave dialog (item VW2).
    /// The eight transaction buttons are VW2 / VW3 and do nothing yet. Answers whether
    /// `element` was one of the window's buttons.
    pub fn vendor_button_press(&mut self, element: usize) -> bool {
        if !self.vendor_shown() {
            return false;
        }
        let owner = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .is_some_and(|b| b == element || app.ui.gameplay.is_descendant(element, b))
        };
        if owner(self, ids::CLOSE_BUTTON) {
            if self.vendor.buy.is_empty() && self.vendor.sell.is_empty() {
                self.vendor_panel_visible(false);
            } else if self.vendor.leave_dialog_ctx.is_none() {
                self.vendor_make_leave_dialog();
            }
            return true;
        }
        let sel = self.selected.as_ref().map(|(g, _)| *g);
        let hit = [
            ids::BUY_BUTTON_ITEMS,
            ids::ADD_BUTTON,
            ids::BUY_BUTTON,
            ids::BUY_ALL_BUTTON,
            ids::BUY_CLEAR_ITEM,
            ids::BUY_CLEAR_LIST,
            ids::SELL_BUTTON,
            ids::SELL_ALL_BUTTON,
            ids::SELL_CLEAR_ITEM,
            ids::SELL_CLEAR_LIST,
        ]
        .into_iter()
        .find(|&id| owner(self, id));
        let Some(id) = hit else {
            return self.vendor_menu_press(element);
        };
        // A ghosted button (`0xD`) answers nothing (`widgets.md` §4.4.3).
        if self
            .ui
            .index_of(id)
            .is_some_and(|b| self.ui.gameplay.elements[b].cur_state == STATE_GHOSTED)
        {
            return true;
        }
        match id {
            ids::BUY_BUTTON_ITEMS => {
                if let Some(o) = sel {
                    self.vendor_buy_single_item(o);
                }
            }
            // "Buy Item" — the quick buy, and on a send the row shrinks (item VW3).
            ids::BUY_BUTTON => {
                if let Some(o) = sel {
                    self.vendor_buy_item(o);
                }
            }
            ids::BUY_ALL_BUTTON => self.vendor_buy_all(),
            ids::SELL_BUTTON => {
                if let Some(o) = sel {
                    self.vendor_sell_item(o);
                }
            }
            ids::SELL_ALL_BUTTON => self.vendor_sell_all(),
            ids::ADD_BUTTON => {
                if let Some(o) = sel {
                    let n = self.vendor_split_amount(o);
                    self.vendor_add_to_buy_list(o, n);
                }
            }
            ids::BUY_CLEAR_ITEM => {
                if let Some(o) = sel {
                    self.vendor_buy_remove(o, false);
                }
            }
            ids::BUY_CLEAR_LIST => {
                self.vendor.buy.clear();
                self.vendor_buy_changed();
            }
            ids::SELL_CLEAR_ITEM => {
                if let Some(o) = sel {
                    self.vendor_sell_remove(o);
                }
            }
            ids::SELL_CLEAR_LIST => {
                let rows = std::mem::take(&mut self.vendor.sell);
                for r in rows {
                    self.vendor.sell_state.remove(&r.iid);
                    self.item_notice();
                }
                self.vendor_sell_changed();
            }
            _ => {}
        }
        true
    }

    /// A double-click on one of the window's lists (§6.6.6 items 1, 4, 7): the ItemList
    /// refuses action `0x0A` on a vendor list, and the panel's own handler buys / removes —
    /// item VW2. Answers whether `list` was the window's.
    pub fn vendor_double_click(&mut self, list: u32, object: u32) -> bool {
        match list {
            // Item 1: the quick buy — `BuySingleItem(object)`.
            ids::SHOP_LIST => self.vendor_buy_single_item(object),
            // Item 4: `Removing %s from shopping list` and ONE unit off the row.
            ids::BUY_LIST => {
                self.vendor_removing_line(object);
                self.vendor_buy_remove(object, true);
            }
            // Item 7: the line and the whole row removed.
            ids::SELL_LIST => {
                self.vendor_removing_line(object);
                self.vendor_sell_remove(object);
            }
            _ => return false,
        }
        true
    }

    /// `ClientUISystem::AttemptSellToVendor(vendor, item)` — a carried item dropped on a
    /// vendor in 3-D (§6.6.2 item 1): the same vendor already open → the add-to-sell notice
    /// only; otherwise `UseObject(vendor)` with the `attemptOpenVendorID` /
    /// `attemptSaleObjectID` latch, so the answer opens on Selling.
    pub fn vendor_attempt_sell(&mut self, vendor: u32, item: u32) {
        if self.session.vendor_model().vendor() == Some(vendor) {
            self.vendor_add_item_to_sell(item);
            return;
        }
        let _ = self
            .session
            .vendor_model_mut()
            .attempt_sell_to_vendor(ObjectId(vendor), ObjectId(item));
        self.send_use(vendor);
    }

    /// `CM_Vendor::SendNotice_AddItemToSell(item)` → `gmVendorUI::AddItemToSell`
    /// (`play::vendorbasket`, item VW2).
    fn vendor_add_item_to_sell(&mut self, item: u32) {
        self.vendor_add_to_sell(item);
    }

    // --- the category menu (`UIElement_Menu`, `widgets.md` §4.9) -----------------------

    /// A word property of the menu element (`widgets.md` §4.9's ids 1–0xA).
    fn vendor_menu_word(&self, prop: u32) -> Option<u32> {
        let m = self.ui.index_of(ids::ITEM_TYPE_MENU)?;
        match self.ui.gameplay.elements[m].inq_property(prop)? {
            PropValue::Integer(v)
            | PropValue::Enum(v)
            | PropValue::DataFile(v)
            | PropValue::InstanceId(v) => Some(*v),
            _ => None,
        }
    }

    /// `MakePopup` (once): root `popup` of `popup_layout`, hidden, the ListBox kept.
    fn vendor_menu_popup(&mut self) -> Option<(usize, usize)> {
        if let (Some(p), Some(l)) = (self.vendor.menu.popup, self.vendor.menu.list) {
            return Some((p, l));
        }
        let (Some(popup_id), Some(layout), Some(list_id)) = (
            self.vendor_menu_word(MENU_POPUP),
            self.vendor_menu_word(MENU_POPUP_LAYOUT),
            self.vendor_menu_word(MENU_LISTBOX),
        ) else {
            self.log("vendor: the category menu authors no popup / popup_layout / listbox");
            return None;
        };
        let desc = self.ui.set.access_element(layout, popup_id).ok()?.clone();
        let root = self.ui.gameplay_root;
        let popup = self
            .ui
            .gameplay
            .create_child_in(&self.ui.set, root, &desc, layout)
            .ok()?;
        // A root of its own in retail, composited over every panel; here the topmost
        // child of the gameplay root (the talk-focus popup's placement).
        self.ui.gameplay.set_z_level(popup, -1_000_000);
        // `CreateRootElement` → `SetShouldOwnObject(true)` (`widgets.md` §3.1.1 item 1, §4.9):
        // its own surface, linked after every window's — "the open list draws over every
        // panel" (item UI1; before it the list painted into the gameplay root's surface,
        // under the env window's).
        self.ui.gameplay.elements[popup].owns_surface = true;
        self.ui.gameplay.set_visible(popup, false);
        let list = self.ui.gameplay.find_in_subtree(popup, list_id)?;
        self.vendor.menu.popup = Some(popup);
        self.vendor.menu.list = Some(list);
        Some((popup, list))
    }

    /// The menu emptied, then `InsertTextItem` per category: the row's text and its
    /// `UI_Vendor_ShopFilters` mask; the popup autosized (`RecalculatePopupSize`).
    fn vendor_menu_set_rows(&mut self, cats: &[(&'static str, u32)]) {
        self.vendor.menu.labels = cats.iter().map(|(l, _)| *l).collect();
        self.vendor.menu.masks = cats.iter().map(|(_, m)| *m).collect();
        self.vendor.menu.rows.clear();
        let Some((popup, list)) = self.vendor_menu_popup() else {
            return;
        };
        let (Some(item_id), Some(item_layout), Some(wp), Some(entry)) = (
            self.vendor_menu_word(MENU_TEXT_ITEM),
            self.vendor_menu_word(MENU_TEXT_ITEM_LAYOUT),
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
            cats.len(),
            columns,
        ) else {
            return;
        };
        for (&row, (label, mask)) in rows.iter().zip(cats) {
            let el = &mut self.ui.gameplay.elements[row];
            el.mouse_visible_req = true;
            el.instance_props
                .push((entry, PropValue::String(ac_types::cp1252::encode(label))));
            el.instance_props
                .push((ids::SHOP_FILTERS_PROP, PropValue::Integer(*mask)));
        }
        // `RecalculatePopupSize`: along each axis whose list edges are both mode 1.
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
        self.vendor.menu.rows = rows;
    }

    /// `NewSelection`: the selected row's text into the value plate.
    fn vendor_menu_set_plate(&mut self, text: &str) {
        let (Some(plate_id), Some(entry), Some(menu)) = (
            self.vendor_menu_word(MENU_SELECTION_DISPLAY),
            self.ui.text_props().map(|tp| tp.entry),
            self.ui.index_of(ids::ITEM_TYPE_MENU),
        ) else {
            return;
        };
        let Some(plate) = self.ui.gameplay.find_in_subtree(menu, plate_id) else {
            return;
        };
        self.ui.gameplay.set_prop_marked(
            plate,
            entry,
            PropValue::String(ac_types::cp1252::encode(text)),
        );
    }

    /// The menu's own message 1 (§4.9.1): `Close` if open else `Open`.
    fn vendor_menu_press(&mut self, element: usize) -> bool {
        let Some(menu) = self.ui.index_of(ids::ITEM_TYPE_MENU) else {
            return false;
        };
        if element != menu && !self.ui.gameplay.is_descendant(element, menu) {
            return false;
        }
        if self.vendor.menu.open {
            self.vendor_menu_close();
        } else {
            self.vendor_menu_open(menu);
        }
        true
    }

    /// `Open` (§4.9): placed by `menu_popup_origin` (item TALKUP1), shown, `highlighted` ← true.
    fn vendor_menu_open(&mut self, menu: usize) {
        let Some(popup) = self.vendor.menu.popup else {
            return;
        };
        let r = self.ui.gameplay.abs_rect(menu);
        let p = self.ui.gameplay.elements[popup].rect;
        let (x, y) = self.ui.gameplay.menu_popup_origin(menu, r, p.w, p.h);
        self.ui.gameplay.move_to(popup, x, y);
        self.ui.gameplay.set_visible(popup, true);
        // `highlighted` ← true: the Button's checked state 6, `pass_to_children` — the arrow
        // child's ▲ (`widgets.md` §4.9; item UI1 — the element-only write left the arrow ▼).
        // The attribute itself (item TIP1): a hover's `UpdateState_` re-derives 6 from it.
        self.ui.gameplay.set_highlighted(menu, true);
        self.vendor.menu.open = true;
    }

    /// `Close`: hidden, `highlighted` ← false.
    fn vendor_menu_close(&mut self) {
        if let Some(popup) = self.vendor.menu.popup {
            self.ui.gameplay.set_visible(popup, false);
        }
        if let Some(menu) = self.ui.index_of(ids::ITEM_TYPE_MENU) {
            if self.vendor.menu.open {
                self.ui.gameplay.set_highlighted(menu, false);
            }
        }
        self.vendor.menu.open = false;
    }

    /// The popup list's row messages (§4.9.1 — a choice commits on the PRESS), raised by the
    /// ListBox's own `SetSelectedItem` on a left press ([`App::listbox_press`], LISTSEL1; a
    /// right press selects nothing and the popup stays open): a new row → message 4 →
    /// `NewSelection` + message 7 → `UpdateItemsList(0, 1)`, then `Close`; the selected row
    /// again → `Close` only (0x43). Answers whether `p` is this popup's list's.
    pub fn vendor_menu_row_message(&mut self, p: &ListBoxPress, m: ListBoxMessage) -> bool {
        if !self.vendor.menu.open {
            return false;
        }
        let Some(i) = self.vendor.menu.rows.iter().position(|&r| r == p.row) else {
            return false;
        };
        if m == ListBoxMessage::SelectionChanged {
            self.vendor_menu_select(i);
        }
        self.vendor_menu_close();
        true
    }

    /// A press anywhere but the popup and its menu while the popup is open → the popup's
    /// deactivation closes it (§4.9.2 item 2).
    pub fn vendor_menu_press_elsewhere(&mut self, element: usize) {
        if !self.vendor.menu.open {
            return;
        }
        let inside = self
            .vendor
            .menu
            .popup
            .is_some_and(|p| self.ui.gameplay.is_descendant(element, p) || element == p);
        let menu = self.ui.index_of(ids::ITEM_TYPE_MENU);
        let on_menu =
            menu.is_some_and(|m| element == m || self.ui.gameplay.is_descendant(element, m));
        if !inside && !on_menu {
            self.vendor_menu_close();
        }
    }
}

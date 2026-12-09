//! The vendor window's transaction and `@fillcomps` — `ui/panels.md` §6.6.7 / §6.6.8 / §6.6.3
//! item 6 and §6.4.3.3, item VW3 (the window is [`crate::play::vendor`], VW1; the baskets
//! [`crate::play::vendorbasket`], VW2).
//!
//! Four senders: `BuySingleItem` (the stock double-click, "Buy", "Buy Item"), "Buy All",
//! `SellSingleItem` ("Sell Item") and "Sell All" — each with its local preflights and
//! their lines, then `0x005F` / `0x0060` through [`crate::Session::send_vendor_action`]
//! (which arms §3.8.10's gate with `IR_SHOP_EVENT` and counts one busy — §3.15.6). The
//! baskets empty at the send, not on the answer. The answer is ordinary traffic: the coin
//! re-runs the purse lines (read-through), a sold item that leaves the player is dropped
//! from the Selling basket, the same-vendor `0x0062` takes VW1's path, `0x01C7` releases
//! the busy count in the session.

use ac_inventory::NameType;
use ac_proto::vendor::{ItemProfile, VendorAction};
use ac_types::ObjectId;
use ac_ui::panels::vendor as ids;
use ac_world_interact::vendor::{self as law, Staged, StockRow};

use super::app::App;
use crate::play::components::CATEGORY_UNDEF;

/// `BF_REQUIRES_PACKSLOT` — an object that needs a container slot (§6.6.7 item 1).
pub const BF_REQUIRES_PACKSLOT: u32 = 0x0080_0000;
/// `TYPE_SPELL_COMPONENTS` — `@fillcomps`' re-listing filter (§6.4.3.3 step 1).
pub const TYPE_SPELL_COMPONENTS: u32 = 0x1000;
/// `EncumbranceVal` — the quality §6.6.3 item 6's odd close listens to.
pub const ENCUMBRANCE_VAL: u32 = 5;

const NO_MONEY: &str = "You don't have enough money";
const NO_SLOTS: &str = "You must empty some slots in your backpack first";

impl App {
    /// `m_totalValue` — PropertyInt 20, 0 with no player description (§6.6.2 item 3.1).
    fn vendor_total_value(&self) -> i64 {
        self.coin_value().unwrap_or(0)
    }

    /// The money the window may spend: the coin total, or `trade_num − m_last_sale` for an
    /// alternate currency (§6.6.7 items 1–2).
    fn vendor_purse(&self) -> i64 {
        match self.session.vendor_model().profile() {
            Some(p) if p.trade_id != 0 => i64::from(p.trade_num) - self.vendor.last_sale,
            _ => self.vendor_total_value(),
        }
    }

    /// Does `object` need a CONTAINER slot (`BF_REQUIRES_PACKSLOT`, or a non-zero items /
    /// containers capacity), else an ITEM slot (§6.6.7 item 1)?
    fn vendor_needs_container_slot(&self, object: u32) -> bool {
        let o = self.session.objects().find(|o| o.gid.0 == object);
        let f = self.vendor_facts(object);
        let cap = |c: Option<u8>| c.unwrap_or(0) != 0;
        f.bitfield & BF_REQUIRES_PACKSLOT != 0
            || o.is_some_and(|o| cap(o.items_capacity) || cap(o.containers_capacity))
    }

    /// The player's own pack's free item and container slots: capacity − contained count.
    fn vendor_free_slots(&self) -> (i64, i64) {
        let Some(me) = self.session.player_id() else {
            return (0, 0);
        };
        let model = self.session.inventory();
        let (ic, cc) = model.get(me.0).map_or((0, 0), |n| {
            (
                i64::from(n.weenie.items_capacity),
                i64::from(n.weenie.containers_capacity),
            )
        });
        let items = crate::items::pack_items(model, me).len() as i64;
        let packs = crate::items::pack_containers(model, me).len() as i64;
        (ic - items, cc - packs)
    }

    /// One shop event out: the send, `RecordRequest(vendor, IR_SHOP_EVENT)`, one busy count.
    pub(crate) fn vendor_send(&mut self, action: VendorAction, what: &str) -> bool {
        match self.session.send_vendor_action(&action) {
            Ok(step) => {
                let _ = self.emit(&step);
                self.log(&format!("-> {what}"));
                true
            }
            Err(e) => {
                self.log(&format!("vendor: {what} not sent: {e:?}"));
                false
            }
        }
    }

    /// `BuySingleItem(object)` — the quick buy (the stock double-click, "Buy", "Buy Item";
    /// §6.6.7 item 1): *n* = the split size when `_stackSize` ≥ 2, else 1; *p* =
    /// `VendorSellPrice(object, n)`; the money line; the backpack line for the slot kind;
    /// else `0x005F {vendor, [(n, object)], trade_id}` and, for an alternate currency,
    /// `m_last_sale` = *p*. Answers whether it sent.
    pub fn vendor_buy_single(&mut self, object: u32) -> bool {
        let n = self.vendor_split_amount(object);
        self.vendor_buy_n(object, n)
    }

    /// Item EXT13: the quick buy with an EXPLICIT amount, for a host — the split strip's size
    /// is the panel's, and a host that buys "one note" must not inherit it (the owner's sale
    /// bought two notes per buy, 2026-12-03). The same preflights and `0x005F`.
    pub fn vendor_buy_n(&mut self, object: u32, n: i32) -> bool {
        let (Some(profile), vendor) = (
            self.session.vendor_model().profile().cloned(),
            self.vendor.shop_vendor,
        ) else {
            return false;
        };
        if vendor == 0 {
            return false;
        }
        let n = n.max(1);
        let f = self.vendor_facts(object);
        let p = law::sell_price(
            law::unit_value(f.value, f.stack),
            f.item_type,
            profile.sell_price,
            i64::from(n),
        );
        if self.vendor_purse() < p {
            self.add_text_to_scroll(NO_MONEY, 0x1A, 0);
            return false;
        }
        let (free_items, free_packs) = self.vendor_free_slots();
        let full = if self.vendor_needs_container_slot(object) {
            free_packs < 1
        } else {
            free_items < 1
        };
        if full {
            self.add_text_to_scroll(NO_SLOTS, 0x1A, 0);
            return false;
        }
        let action = VendorAction::Buy {
            vendor: ObjectId(vendor),
            items: vec![ItemProfile::row(object, n)],
            currency: profile.trade_id,
        };
        let name = self.vendor_name(object, NameType::Appropriate);
        if !self.vendor_send(
            action,
            &format!("Buy {n} {name} ({p} by the price law) (0x005F)"),
        ) {
            return false;
        }
        if profile.trade_id != 0 {
            self.vendor.last_sale = p;
        }
        true
    }

    /// "Buy All" (§6.6.7 item 2): the basket total against the purse → the money line;
    /// `RecordContents(buy cells, coalesce, stack sizes)` in panel order (Buy sends even when
    /// it coalesced); the slots — a non-stackable row *amount* of its kind, a stackable row
    /// one — against the pack's free slots → the backpack line; else `0x005F` with the whole
    /// list, the basket emptied at once and the page refreshed.
    pub fn vendor_buy_all(&mut self) {
        let Some(profile) = self.session.vendor_model().profile().cloned() else {
            return;
        };
        let vendor = self.vendor.shop_vendor;
        let cells = self.vendor.buy_cells.clone();
        let total: i64 = cells
            .iter()
            .map(|&id| {
                let f = self.vendor_facts(id);
                law::sell_price(
                    law::unit_value(f.value, f.stack),
                    f.item_type,
                    profile.sell_price,
                    i64::from(f.stack),
                )
            })
            .sum();
        if self.vendor_purse() < total {
            self.add_text_to_scroll(NO_MONEY, 0x1A, 0);
            return;
        }
        let staged: Vec<Staged> = cells
            .iter()
            .map(|&id| Staged {
                iid: id,
                amount: self.vendor_facts(id).stack.max(1) as i32,
            })
            .collect();
        let (rows, _) = law::record_contents(&staged);
        let (mut need_items, mut need_packs) = (0i64, 0i64);
        for r in &rows {
            let n = if self.vendor_facts(r.iid).max_stack > 1 {
                1
            } else {
                i64::from(r.amount)
            };
            if self.vendor_needs_container_slot(r.iid) {
                need_packs += n;
            } else {
                need_items += n;
            }
        }
        let (free_items, free_packs) = self.vendor_free_slots();
        if need_items > free_items || need_packs > free_packs {
            self.add_text_to_scroll(NO_SLOTS, 0x1A, 0);
            return;
        }
        let Some(action) = law::buy_button(
            ObjectId(vendor),
            &rows
                .iter()
                .map(|p| Staged {
                    iid: p.iid,
                    amount: p.amount,
                })
                .collect::<Vec<_>>(),
            profile.trade_id,
        ) else {
            return;
        };
        let n = rows.len();
        if !self.vendor_send(
            action,
            &format!("Buy All: {n} row(s), {total} by the price law (0x005F)"),
        ) {
            return;
        }
        if profile.trade_id != 0 {
            self.vendor.last_sale = total;
        }
        self.vendor.buy.clear();
        self.vendor_buy_changed();
    }

    /// "Buy Item" — `BuySingleItem(selected)`; on a send the row loses one unit
    /// (non-stackable) or goes whole (stackable) (§6.6.6 item 4).
    pub fn vendor_buy_item(&mut self, object: u32) {
        if self.vendor_buy_single(object) {
            self.vendor_buy_remove(object, false);
        }
    }

    /// `SellSingleItem(object)` ("Sell Item", §6.6.7 item 3): a pack with contents →
    /// *"Cannot sell container that isn't empty"*; a stack while the strip is split →
    /// *"Cannot sell part of a stack"*; else `0x0060 {vendor, [(1, object)]}` — amount 1
    /// even for a whole stack — `m_last_sale` = 0 and the row removed.
    pub fn vendor_sell_item(&mut self, object: u32) {
        let vendor = self.vendor.shop_vendor;
        if !crate::items::pack_items(self.session.inventory(), ObjectId(object)).is_empty() {
            self.add_text_to_scroll("Cannot sell container that isn't empty", 0x1A, 0);
            return;
        }
        let selected = self.selected.as_ref().map(|(g, _)| *g) == Some(object);
        if selected
            && self.split.shown
            && self.split.split_size < self.split.max_split_size
            && self.vendor_facts(object).stack >= 2
        {
            self.add_text_to_scroll("Cannot sell part of a stack", 0x1A, 0);
            return;
        }
        let action = law::sell_single(ObjectId(vendor), object);
        let name = self.vendor_name(object, NameType::Appropriate);
        if self.vendor_send(action, &format!("Sell Item {name} amount 1 (0x0060)")) {
            self.vendor.last_sale = 0;
            self.vendor_sell_remove(object);
        }
    }

    /// "Sell All" (§6.6.7 item 4): `RecordContents(sell cells, coalesce, stack sizes)`; a
    /// coalesced duplicate → nothing at all; else `m_last_sale` = 0 and `0x0060` with every
    /// row at its stack size; every basket object's sell state cleared and the basket
    /// emptied at once.
    pub fn vendor_sell_all(&mut self) {
        let vendor = self.vendor.shop_vendor;
        let staged: Vec<Staged> = self
            .vendor
            .sell_cells
            .iter()
            .map(|&id| Staged {
                iid: id,
                amount: self.vendor_facts(id).stack.max(1) as i32,
            })
            .collect();
        let Some(action) = law::sell_button(ObjectId(vendor), &staged) else {
            self.log("vendor: Sell All coalesced a duplicate — nothing sent (§6.6.7 item 4)");
            return;
        };
        self.vendor.last_sale = 0;
        let n = staged.len();
        if !self.vendor_send(action, &format!("Sell All: {n} row(s) (0x0060)")) {
            return;
        }
        self.vendor.sell_state.clear();
        self.item_notice();
        self.vendor.sell.clear();
        self.vendor_sell_changed();
    }

    /// The answer's basket half, heard on every inbound datagram (§6.6.7 *What the
    /// client does with the answer*): a Selling cell whose object is no longer the
    /// player's leaves the basket (`RecvNotice_ServerSaysMoveItem` with −1).
    /// [DERIVED — item SD1: an ownership compare per datagram stands in for the notice;
    /// an object that leaves and returns within one datagram stays in the basket.]
    pub fn vendor_answer_tick(&mut self) {
        if self.vendor.shop_vendor == 0 {
            return;
        }
        let gone: Vec<u32> = self
            .vendor
            .sell
            .iter()
            .map(|r| r.iid)
            .filter(|&id| !self.owned_by_player(id))
            .collect();
        for id in gone {
            self.log(&format!(
                "vendor: {id:#010x} left the player — out of the Selling basket"
            ));
            self.vendor_sell_remove(id);
        }
    }

    /// §6.6.3 item 6: `OnQualityChanged` for PropertyInt 5 (EncumbranceVal) with an
    /// alternate-currency vendor open hides the window when the SELECTED object's WCID
    /// equals the vendor's `trade_id`. `CallChangeHandler` fires for **every** accepted
    /// update message (`types/updates.md` §3.5.3), so this runs on each PropertyInt 5
    /// update of the player, a same-value one included (item SD1: it was a value-compare
    /// poll per datagram, which a same-value update never tripped).
    pub fn vendor_burden_quality_changed(&mut self) {
        if self.vendor.shop_vendor == 0 {
            return;
        }
        let trade_id = self
            .session
            .vendor_model()
            .profile()
            .map_or(0, |p| p.trade_id);
        if trade_id == 0 {
            return;
        }
        let sel_wcid = self
            .selected
            .as_ref()
            .map(|(g, _)| *g)
            .map_or(0, |id| self.vendor_facts(id).wcid);
        if sel_wcid != 0 && sel_wcid == trade_id {
            self.log("vendor: EncumbranceVal changed with the currency selected — closed (§6.6.3 item 6)");
            self.vendor_panel_visible(false);
        }
    }

    /// `ComponentTracker::GetNumComponent(wcid)`: the count of the tracker entry in that
    /// WCID's category list whose WCID matches (the first such), or 0.
    fn vendor_num_component(&self, wcid: u32) -> i64 {
        self.component_rows()
            .into_iter()
            .find_map(|r| match r {
                crate::play::components::ComponentRow::Entry(e) if e.wcid == wcid => {
                    Some(i64::from(e.count))
                }
                _ => None,
            })
            .unwrap_or(0)
    }

    /// The desired table in `PackableHashTable` iteration order (§6.4.3.3 step 2): buckets
    /// ascending (`wcid mod table_size`, 256 when the client made the table), inside a
    /// bucket the entry added LAST first.
    fn vendor_desired_in_order(&self) -> Vec<(u32, i64)> {
        let Some(d) = self.session.player_description() else {
            return Vec::new();
        };
        let m = &d.module;
        let size = if m.desired_components_table_size == 0 {
            256
        } else {
            m.desired_components_table_size
        };
        let mut order: Vec<u32> = m
            .desired_components_order
            .iter()
            .copied()
            .filter(|w| m.desired_components.contains_key(w))
            .collect();
        for &w in m.desired_components.keys() {
            if !order.contains(&w) {
                order.push(w);
            }
        }
        let mut out = Vec::new();
        for b in 0..size {
            for &w in order.iter().rev() {
                if w % size == b {
                    out.push((w, i64::from(m.desired_components[&w])));
                }
            }
        }
        out
    }

    /// `gmVendorUI::FillComponentList(category, cap)` (§6.4.3.3 steps 1–10, §6.6.8). Nothing
    /// is sent: the player reads `Buying N items worth Xp` and presses "Buy All".
    pub fn vendor_fill_component_list(&mut self, category: u32, cap: i32) {
        // 1.
        self.vendor_update_items_list(TYPE_SPELL_COMPONENTS, false);
        let Some(profile) = self.session.vendor_model().profile().cloned() else {
            return;
        };
        let mut total = 0i64;
        let mut missing = String::new();
        let add_missing = |missing: &mut String, name: String| {
            if missing.is_empty() {
                missing.push_str("There was not enough: ");
            } else {
                missing.push_str(", ");
            }
            missing.push_str(&name);
        };
        // 2.
        for (wcid, desired) in self.vendor_desired_in_order() {
            // 3. at the head of each entry.
            if cap != 0 && total >= i64::from(cap) {
                self.vendor.buy.pop();
                self.add_text_to_scroll("Buying aborted; max price reached.\n", 0, 0);
                break;
            }
            // 4.
            let owned = self.vendor_num_component(wcid);
            let cat = self.component_category(wcid);
            let in_cat = category == CATEGORY_UNDEF || cat == Some(category);
            if !in_cat || owned >= desired {
                continue;
            }
            // 5. `ShopHasItem`.
            let n = desired - owned;
            let mut s = n;
            let stock = self.session.vendor_model().stock().to_vec();
            let hit = stock.iter().find(|r| {
                self.session
                    .objects()
                    .any(|o| o.gid.0 == r.iid && o.wcid == wcid)
            });
            let name = self
                .component_scid(wcid)
                .and_then(|scid| self.spell_table.component(scid))
                .map(|c| c.name.clone())
                .unwrap_or_default();
            // 6.
            let Some(StockRow { amount, iid }) = hit.copied() else {
                add_missing(&mut missing, name);
                continue;
            };
            if amount != -1 && i64::from(amount) < s {
                s = i64::from(amount);
            }
            // 7.
            let e = self
                .vendor
                .buy
                .iter()
                .find(|r| r.iid == iid)
                .map_or(0, |r| i64::from(r.amount));
            let mut a = n - e;
            if s < a {
                add_missing(&mut missing, name);
                a = s;
            }
            // 8.
            if self.session.objects().any(|o| o.gid.0 == iid) {
                self.vendor_add_to_buy_list(iid, a as i32);
                let f = self.vendor_facts(iid);
                total += law::sell_price(
                    law::unit_value(f.value, f.stack),
                    f.item_type,
                    profile.sell_price,
                    a,
                );
            }
        }
        // 9.
        if !missing.is_empty() {
            self.add_text_to_scroll(&missing, 0, 0);
            self.add_text_to_scroll("\n", 0, 0);
        }
        // 10.
        self.vendor_buy_changed();
        if self.ui.index_of(ids::TAB_HOST).is_some() {
            self.vendor.last_sale = 0;
            self.vendor_open_tab(ids::BUYING_TAB);
        }
        self.log(&format!(
            "vendor: @fillcomps (category {category}, cap {cap}) — {} buy row(s), {total} by the price law",
            self.vendor.buy.len()
        ));
    }
}

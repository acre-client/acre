//! The vendor layer — `messages-outbound.md` §3.15's gestures and interlock, and
//! `messages-inbound.md` §3.16.4's `Handle_VendorInfo` state, as one model.
//!
//! [`VendorModel`] is the union of the two client objects the specs read this band out
//! of: `ClientUISystem`'s three fields (`vendorID`, `attemptOpenVendorID`,
//! `attemptSaleObjectID`) and the panel state `gmVendorUI::OpenVendor` writes. It
//! **reflects the server**: nothing here mutates on send, and the only entry point
//! that changes shop state is [`VendorModel::apply`], driven by a decoded `0x0062`.
//!
//! ## Opening and closing (§3.15.5)
//!
//! The band has no open action and no close action. Opening is an **ordinary `0x0036
//! Use`** on the vendor — [`VendorModel::use_vendor`] returns exactly that
//! [`ItemAction`], to be sent through M6's own send path (and M6's gate: `Use` checks
//! it and moves the busy counter, §3.8.4 point 1). Closing sends **nothing** — the
//! server is never told the shop window closed, unlike §3.8.8's container notice.
//!
//! ## The interlock (§3.15.6)
//!
//! Every one of the four sending gestures does, in this order: send, then
//! `RecordRequest(vendor, IR_SHOP_EVENT)` — arming §3.8.10's serialiser — then
//! increment the UI busy counter. **None of them checks the gate** (zero
//! `IsPlayerReadyToMakeInventoryRequest` call sites in the whole vendor UI), so a shop
//! event goes out while an item move is outstanding, and then blocks the next *item*
//! action until the vendor answers. What clears it is `0x0062`, under a condition
//! tighter than the ordinary §3.8.4 one: **both** the pending kind must be
//! `IR_SHOP_EVENT` **and** the pending object must be the vendor in the message —
//! [`clears_shop_gate`]. The busy counter is released by `0x01C7 UseDone`, the same
//! message that balances `Use`; whether the server sends exactly one per shop event is
//! UNKNOWN until the live gate runs (§3.15.6).
//!
//! Verified over the corpus by `cargo xtask parity vendor-action`; the unit tests here
//! pin what a corpus replay cannot reach (the ownership branch, the button laws for
//! lists retail never sent).

use std::collections::BTreeSet;

use ac_inventory::InventoryModel;
use ac_proto::items::ItemAction;
use ac_proto::vendor::{ItemProfile, VendorAction, VendorInfo, VendorProfile};
use ac_types::ObjectId;

/// The band's vocabularies (§3.15.8) — all local, none ever on the wire.
pub mod vocab {
    /// `ShopEvent` — `SendShopEvent`'s selector, the smallest enum in the vocabulary.
    pub const SE_BUY: u32 = 0;
    pub const SE_SELL: u32 = 1;

    /// `ShopMode` — which tab the panel opens on, computed from `0x0062` as
    /// `SHOP_MODE_BUY + (vendor == attemptOpenVendorID)`; `UNDEF` and `NONE` are
    /// unreachable from the message.
    pub const SHOP_MODE_UNDEF: u32 = 0;
    pub const SHOP_MODE_NONE: u32 = 1;
    pub const SHOP_MODE_BUY: u32 = 2;
    pub const SHOP_MODE_SELL: u32 = 3;

    /// `InventoryRequest`'s **last** member — what all four vendor gestures arm
    /// §3.8.10's gate with (§3.15.6).
    pub const IR_SHOP_EVENT: u32 = 0x0A;
}

/// §3.15.6's two-part clear, evaluated by the owner of the gate slot when a `0x0062`
/// arrives: `gmVendorUI::OpenVendor` clears only when **both** the pending kind is
/// `IR_SHOP_EVENT` **and** the pending object id is the vendor in the message. Plain
/// `RecordResponse` already requires the id; this call site requires the kind too, so
/// an unsolicited `0x0062` — 6,008 of the 9,322 captured ones re-open a shop the
/// connection already had open — cannot cancel a pending pickup.
pub fn clears_shop_gate(pending_kind: u32, pending_object: u32, msg_vendor: u32) -> bool {
    pending_kind == vocab::IR_SHOP_EVENT && pending_object == msg_vendor
}

/// One staged panel row, in **panel order** — the caller's stand-in for the buy or
/// sell panel `RecordContents` walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Staged {
    pub iid: u32,
    /// The row's count: the item's own stack size for a stack, else 1
    /// (`use_stack_size`); the split-slider size for a quick buy.
    pub amount: i32,
}

/// `gmVendorUI::RecordContents(panel, out_list, 1, 1)` (§3.15.4): walk the panel from
/// row 0 upward, append with tail insertion — the first panel row is the first profile
/// on the wire — coalescing duplicate ids by summing their amounts, every profile
/// `{pwd = NULL, amount, iid}`. Returns the list and **whether anything coalesced**,
/// because the two buttons disagree about what that means.
pub fn record_contents(rows: &[Staged]) -> (Vec<ItemProfile>, bool) {
    let mut out: Vec<ItemProfile> = Vec::new();
    let mut coalesced = false;
    for row in rows {
        match out.iter_mut().find(|p| p.iid == row.iid) {
            Some(p) => {
                p.amount += row.amount;
                coalesced = true;
            }
            None => out.push(ItemProfile::row(row.iid, row.amount)),
        }
    }
    (out, coalesced)
}

/// The **Buy** button: `HandleButtonClicks` → `SendShopEvent(SE_BUY)`. It sends even
/// when `RecordContents` coalesced — the refusal-on-coalesce is the Sell button's law,
/// not this one's. `None` only for an empty panel: the corpus has no empty Buy in
/// 4,303 and the parity walk gates one as a failure, so this client never builds one.
/// `currency` echoes the profile's `trade_id` back verbatim (§3.15.2).
pub fn buy_button(vendor: ObjectId, rows: &[Staged], currency: u32) -> Option<VendorAction> {
    if rows.is_empty() {
        return None;
    }
    let (items, _) = record_contents(rows);
    Some(VendorAction::Buy {
        vendor,
        items,
        currency,
    })
}

/// The **Sell** button: calls `Event_Sell` directly, and **refuses to send at all
/// when `RecordContents` coalesced anything** (§3.15.4). An **empty** panel sends —
/// the caller only checks the coalesce return, so clicking Sell with nothing staged
/// sends an empty list (six in the corpus, all Sells). That asymmetry against Buy is
/// in the two callers, not in `RecordContents`.
pub fn sell_button(vendor: ObjectId, rows: &[Staged]) -> Option<VendorAction> {
    let (items, coalesced) = record_contents(rows);
    if coalesced {
        return None;
    }
    Some(VendorAction::Sell { vendor, items })
}

/// Quick buy — a stock row's DOUBLE-click (`ui/panels.md` §6.6.6 item 1; §3.15.4's
/// "right-click" is corrected there): one row, `amount` = 1 or the split size
/// (`ItemHolder::GetObjectSplitSize` when the stack is bigger than one).
pub fn buy_single(vendor: ObjectId, iid: u32, amount: i32, currency: u32) -> VendorAction {
    VendorAction::Buy {
        vendor,
        items: vec![ItemProfile::row(iid, amount)],
        currency,
    }
}

/// Quick sell — right-click a sell-panel row: one row, `amount` = 1 (§3.15.4).
pub fn sell_single(vendor: ObjectId, iid: u32) -> VendorAction {
    VendorAction::Sell {
        vendor,
        items: vec![ItemProfile::row(iid, 1)],
    }
}

/// `VendorItemsUI::OpenVendor`'s 18 categories (`ui/panels.md` §6.6.4), in menu order:
/// the code's literal label and the `ITEM_TYPE` mask the row carries in its
/// `UI_Vendor_ShopFilters` property. A row is appended only when some stock object's type
/// shares a bit with the mask.
pub const CATEGORIES: [(&str, u32); 18] = [
    ("Armor", 0x2),
    ("Books, Paper", 0x2000),
    ("Clothing", 0x4),
    ("Containers", 0x200),
    ("Food", 0x20),
    ("Gems", 0x800),
    ("Jewelry", 0x8),
    ("Keys, Tools", 0x2000_4000),
    ("Miscellaneous", 0x490),
    ("Services", 0x10_0000),
    ("Spell Components", 0x1000),
    ("Trade Notes", 0x4_0000),
    ("Weapons", 0x101),
    ("Mana Stones", 0x8_0000),
    ("Magic Items", 0x8000),
    ("Alchemical Items", 0x480_0000),
    ("Cooking Items", 0x40_0000),
    ("Fletching Items", 0x900_0000),
];

/// `TYPE_PROMISSORY_NOTE` — the one `_type` the price law overrides (§6.6.5: an
/// EQUALITY test).
pub const TYPE_PROMISSORY_NOTE: u32 = 0x4_0000;
/// The f32 `0x3F933333` — a note's sell multiplier.
pub const NOTE_SELL_MULT: f32 = 1.15;
/// The double ε of both rounding arms (§6.6.5).
pub const PRICE_EPSILON: f64 = 0.1;

/// §6.6.5's *unit*: `_value / _stackSize` (unsigned integer division), or `_value` when
/// `_stackSize` is 0.
pub fn unit_value(value: u32, stack_size: u32) -> u32 {
    value.checked_div(stack_size).unwrap_or(value)
}

/// Both arms' clamp: 0 → 1, negative → −1.
fn clamp_price(r: f64) -> i64 {
    let r = r as i64;
    match r {
        0 => 1,
        r if r < 0 => -1,
        r => r,
    }
}

/// `ShopSystem::SellPrice(unit, _type, sell_price, n)` — what the player PAYS
/// (`VendorSellPrice`, §6.6.5): *m* = 1.15 for a note (`_type == 0x40000`), else the
/// profile's `sell_price`; ceil(*m* · *unit* · *n* − 0.1), clamped.
/// [`UNKNOWN` — the x87 precision the product runs under (§6.6.5); computed here in f64.]
pub fn sell_price(unit: u32, item_type: u32, sell_mult: f32, n: i64) -> i64 {
    let m = if item_type == TYPE_PROMISSORY_NOTE {
        NOTE_SELL_MULT
    } else {
        sell_mult
    };
    clamp_price((f64::from(m) * f64::from(unit) * n as f64 - PRICE_EPSILON).ceil())
}

/// `ShopSystem::BuyPrice(unit, _type, buy_price, n)` — what the player is PAID
/// (`VendorBuyPrice`, §6.6.5): *m* = 1.0 for a note, else `buy_price`;
/// floor(*m* · *unit* · *n* + 0.1), clamped. (The `InqAcceptability` ≠ 0 → 0 arm is the
/// caller's.)
pub fn buy_price(unit: u32, item_type: u32, buy_mult: f32, n: i64) -> i64 {
    let m = if item_type == TYPE_PROMISSORY_NOTE {
        1.0
    } else {
        buy_mult
    };
    clamp_price((f64::from(m) * f64::from(unit) * n as f64 + PRICE_EPSILON).floor())
}

/// `BF_RETAINED` — `InqAcceptability`'s code-1 bitfield bit (`messages-inbound.md` §3.16.5).
pub const BF_RETAINED: u32 = 0x0100_0000;
/// `AddToBuyList`'s cap on an existing row's summed amount (`ui/panels.md` §6.6.6 item 2).
pub const BUY_ROW_CAP: i32 = 5000;

/// `VendorProfile::InqAcceptability(pwd)` (`messages-inbound.md` §3.16.5), in its order:
/// 1 — the type shares no bit with `item_types`, or `BF_RETAINED`; 2 — a unit value of 0;
/// 3 — below `min_value` (≠ −1); 4 — above `max_value` (≠ −1). A promissory note
/// (`_type` bit 18) is exempt from the three money rules. 0 = acceptable.
pub fn inq_acceptability(
    profile: &VendorProfile,
    item_type: u32,
    bitfield: u32,
    value: u32,
    stack_size: u32,
) -> u32 {
    if item_type & profile.item_types == 0 || bitfield & BF_RETAINED != 0 {
        return 1;
    }
    if item_type & TYPE_PROMISSORY_NOTE != 0 {
        return 0;
    }
    let unit = i64::from(unit_value(value, stack_size));
    if unit == 0 {
        return 2;
    }
    if profile.min_value != -1 && unit < i64::from(profile.min_value) {
        return 3;
    }
    if profile.max_value != -1 && unit > i64::from(profile.max_value) {
        return 4;
    }
    0
}

/// `VendorSellUI::DragItemAcceptable`'s line for a code (`ui/panels.md` §6.20.6).
pub fn refusal_line(code: u32) -> &'static str {
    match code {
        1 => "That item cannot be sold here",
        2 => "That item has no value and cannot be sold",
        3 => "That item is too cheap to sell here",
        4 => "That item is too valuable to sell here",
        _ => "You cannot sell that here",
    }
}

/// `AdoptAsContents(list, basket, stacks)` (`ui/panels.md` §6.6.6 items 4 / 9): the cells a
/// basket row draws as — ONE cell for a stackable object (`_maxStackSize` > 1) when
/// `stacks`, else `amount` cells of the same object. (A pack with contents gets none — the
/// caller's test.)
pub fn basket_cells(amount: i32, max_stack_size: u32, stacks: bool) -> usize {
    if stacks && max_stack_size > 1 {
        1
    } else {
        amount.max(0) as usize
    }
}

/// What `VendorItemsUI::UpdateItemsList` step 3 decides for one stock row (§6.6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StockCell {
    /// A limited row with *remaining* < 1 — not listed.
    Hidden,
    /// Listed; `Some(stack)` is the display stack to write into the object's
    /// `_stackSize` (with `_value` rescaled), `None` leaves the object as it is.
    Listed(Option<u32>),
}

/// §6.6.4 item 3: `amount` −1 (unlimited) → the object's `_maxStackSize` when that
/// exceeds 1; a limited row → *remaining* = `amount` − the buy basket's amount of that object,
/// hidden when < 1, else min(*remaining*, `_maxStackSize`) when `_maxStackSize` > 1.
pub fn stock_cell(amount: i32, basket_amount: i32, max_stack_size: u32) -> StockCell {
    if amount == -1 {
        return StockCell::Listed((max_stack_size > 1).then_some(max_stack_size));
    }
    let remaining = amount - basket_amount;
    if remaining < 1 {
        return StockCell::Hidden;
    }
    StockCell::Listed((max_stack_size > 1).then(|| (remaining as u32).min(max_stack_size)))
}

/// §6.6.4 item 3's rescale: `_value` = `_value` / old stack × new stack, integers — the
/// unit value unchanged. An old stack of 0 takes §6.6.5's unit (`_value` itself).
pub fn rescaled_value(value: u32, old_stack: u32, new_stack: u32) -> u32 {
    unit_value(value, old_stack).saturating_mul(new_stack)
}

/// One kept stock row — the `{amount, iid}` pair `gmVendorUI::OpenVendor` keeps after
/// clearing each profile's descriptor pointer (§3.16.4). `amount == -1` is unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockRow {
    pub amount: i32,
    pub iid: u32,
}

/// What [`VendorModel::apply`] decided for one stock descriptor (§3.16.4): create the
/// weenie object, overwrite the descriptor of one already held (cancelling a pending
/// destroy), or leave a player-owned object alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Materialise {
    Create,
    Overwrite,
    SkipPlayerOwned,
}

/// Everything one `0x0062` did — the caller's worklist. The model has already updated
/// itself; these are the effects that live outside it (the object cache, the ground
/// container, the gate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOutcome {
    /// Step 1, unconditional: `SetGroundObject(0, true)` — opening a shop and viewing
    /// a corpse are mutually exclusive.
    pub close_ground_container: bool,
    /// This answer re-opened the vendor the model already had open — the unsolicited
    /// re-send that follows every accepted buy and sell.
    pub reopened: bool,
    /// `SHOP_MODE_BUY + (vendor == attemptOpenVendorID)` — Buy (2) unless this shop
    /// was opened by dragging an item onto the vendor, then Sell (3).
    pub mode: u32,
    /// Step 4: the dragged item to land in the sell panel, when this was a
    /// drag-to-sell and `attemptSaleObjectID` was set.
    pub add_to_sell: Option<u32>,
    /// Per stock id, what to do to the object cache, in stock order.
    pub materialise: Vec<(u32, Materialise)>,
    /// The previous shop's materialised stock, released because this message opened a
    /// **different** vendor (the §3.16.4 teardown, run by the panel on switch).
    pub released: Vec<u32>,
}

/// The shop state — see the module doc. One per connection.
#[derive(Debug, Default)]
pub struct VendorModel {
    /// `ClientUISystem::vendorID` — which shop is open, if any. What makes a later
    /// drag-to-sell on the *same* vendor a direct add instead of a re-open (§3.15.5).
    vendor: Option<u32>,
    /// `attemptOpenVendorID` / `attemptSaleObjectID` — remembered by
    /// `AttemptSellToVendor`, consumed and cleared by the next `0x0062`.
    attempt_open_vendor: Option<u32>,
    attempt_sale_object: Option<u32>,
    /// The kept `{amount, iid}` rows (§3.16.4 — the descriptor pointers are cleared).
    stock: Vec<StockRow>,
    /// The vendor's own profile, kept for the panel. Nothing here computes with its
    /// two multipliers — no price math (see the crate doc).
    profile: Option<VendorProfile>,
    /// Which tab the open panel shows.
    mode: u32,
    /// The stock ids materialised for the open vendor — the teardown set.
    materialised: BTreeSet<u32>,
}

impl VendorModel {
    pub fn new() -> VendorModel {
        VendorModel::default()
    }

    pub fn vendor(&self) -> Option<u32> {
        self.vendor
    }
    pub fn stock(&self) -> &[StockRow] {
        &self.stock
    }
    pub fn profile(&self) -> Option<&VendorProfile> {
        self.profile.as_ref()
    }
    pub fn mode(&self) -> u32 {
        self.mode
    }

    /// Open a shop: the player clicks the NPC, the client **uses** it (§3.15.5) —
    /// an ordinary `0x0036` through M6's send path and M6's gate. The answer is the
    /// `0x0062` that [`VendorModel::apply`] consumes.
    pub fn use_vendor(&self, vendor: ObjectId) -> ItemAction {
        ItemAction::Use { object: vendor }
    }

    /// `ClientUISystem::AttemptSellToVendor` — the drag-an-item-onto-the-vendor
    /// gesture: the same `0x0036`, plus the two remembered ids that make the answer
    /// open on the Sell tab with the item already staged (§3.15.5 / §3.16.4).
    pub fn attempt_sell_to_vendor(&mut self, vendor: ObjectId, item: ObjectId) -> ItemAction {
        self.attempt_open_vendor = Some(vendor.raw());
        self.attempt_sale_object = Some(item.raw());
        ItemAction::Use { object: vendor }
    }

    /// `Handle_VendorInfo` + `gmVendorUI::OpenVendor` (§3.16.4), in their order.
    ///
    /// `tree` is M6's model, consulted for one question only: whether a stock id
    /// collides with an object **owned by the player** — the one case the descriptor
    /// overwrite must skip. The tree is never written here; the server's item and
    /// coin movement reaches it on the ordinary §3.8 answers, not through this band.
    pub fn apply(&mut self, msg: &VendorInfo, tree: &InventoryModel) -> OpenOutcome {
        let reopened = self.vendor == Some(msg.vendor);
        // Switching shops: the panel re-opens on the new vendor and the old stock —
        // every object whose container is the old vendor — is released (the §3.16.4
        // teardown). A re-open of the same vendor keeps its set and overwrites.
        let released: Vec<u32> = if !reopened && self.vendor.is_some() {
            std::mem::take(&mut self.materialised).into_iter().collect()
        } else {
            Vec::new()
        };

        // Steps 2–5 of Handle_VendorInfo.
        self.vendor = Some(msg.vendor);
        let mode = vocab::SHOP_MODE_BUY + u32::from(self.attempt_open_vendor == Some(msg.vendor));
        let add_to_sell = if mode == vocab::SHOP_MODE_SELL {
            self.attempt_sale_object
        } else {
            None
        };
        self.attempt_open_vendor = None;
        self.attempt_sale_object = None;
        self.mode = mode;
        self.profile = Some(msg.profile.clone());

        // gmVendorUI::OpenVendor: materialise the stock, then keep {amount, iid}.
        let mut materialise = Vec::with_capacity(msg.stock.len());
        self.stock.clear();
        for p in &msg.stock {
            self.stock.push(StockRow {
                amount: p.amount,
                iid: p.iid,
            });
            if p.descriptor.is_none() {
                continue; // nothing to copy — retail never sends such a row (§3.16.2)
            }
            let action = if owned_by_player(tree, p.iid) {
                Materialise::SkipPlayerOwned
            } else if self.materialised.contains(&p.iid) || tree.contains(p.iid) {
                Materialise::Overwrite
            } else {
                Materialise::Create
            };
            if action != Materialise::SkipPlayerOwned {
                self.materialised.insert(p.iid);
            }
            materialise.push((p.iid, action));
        }

        OpenOutcome {
            close_ground_container: true,
            reopened,
            mode,
            add_to_sell,
            materialise,
            released,
        }
    }

    /// `ClientUISystem::CloseVendor` (§3.15.5): clear the stored id, broadcast the
    /// local notice, tell the server **nothing**. Returns the released stock — every
    /// materialised object whose container is this vendor (the §3.16.4 teardown).
    pub fn close(&mut self) -> Vec<u32> {
        self.vendor = None;
        self.mode = vocab::SHOP_MODE_NONE;
        self.stock.clear();
        self.profile = None;
        self.attempt_open_vendor = None;
        self.attempt_sale_object = None;
        std::mem::take(&mut self.materialised).into_iter().collect()
    }
}

/// Is `iid` the player, or held (contained or wielded) anywhere under the player?
///
/// Walked on M6's **logical** tree — `container_id` / `wielder_id`, the ownership
/// half — not the physical parent/child attachment (`world/inventory.md` §3.10: the
/// two trees are not the same tree). The depth cap only guards a cyclic chain, which
/// the model itself never builds.
fn owned_by_player(tree: &InventoryModel, iid: u32) -> bool {
    let player = tree.player();
    if player == 0 {
        return false;
    }
    let mut cur = iid;
    for _ in 0..16 {
        if cur == player {
            return true;
        }
        let Some(node) = tree.get(cur) else {
            return false;
        };
        let holder = if node.weenie.container_id != 0 {
            node.weenie.container_id
        } else {
            node.weenie.wielder_id
        };
        if holder == 0 {
            return false;
        }
        cur = holder;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_proto::wire::PString;

    fn profile() -> VendorProfile {
        VendorProfile {
            item_types: 0x4804_67A7,
            min_value: 0,
            max_value: 100_000,
            magic: 1,
            buy_price: 0.9,
            sell_price: 1.0,
            trade_id: 0,
            trade_num: 0,
            trade_name: PString::new(""),
        }
    }

    fn info(vendor: u32, stock_iids: &[u32]) -> VendorInfo {
        VendorInfo {
            header: (vendor, 1),
            vendor,
            profile: profile(),
            stock: stock_iids
                .iter()
                .map(|&iid| {
                    let mut p = ItemProfile::row(iid, -1);
                    p.tag = -1;
                    p.descriptor = Some(Default::default());
                    p
                })
                .collect(),
        }
    }

    /// §3.16.4 step 3: the mode is literally `SHOP_MODE_BUY + (vendor == attempt)`.
    #[test]
    fn mode_arithmetic_and_drag_to_sell() {
        let mut m = VendorModel::new();
        let tree = InventoryModel::new(0);

        // A plain use opens on Buy, no add-to-sell.
        let out = m.apply(&info(10, &[100]), &tree);
        assert_eq!(out.mode, vocab::SHOP_MODE_BUY);
        assert_eq!(out.add_to_sell, None);
        assert!(out.close_ground_container);

        // A drag-to-sell opens on Sell with the item staged — and clears both fields.
        let act = m.attempt_sell_to_vendor(ObjectId(11), ObjectId(55));
        assert_eq!(
            act,
            ItemAction::Use {
                object: ObjectId(11)
            }
        );
        let out = m.apply(&info(11, &[100]), &tree);
        assert_eq!(out.mode, vocab::SHOP_MODE_SELL);
        assert_eq!(out.add_to_sell, Some(55));
        // The fields were cleared: the next answer is a plain Buy-tab open again.
        let out = m.apply(&info(11, &[100]), &tree);
        assert_eq!(out.mode, vocab::SHOP_MODE_BUY);

        // A different vendor's answer after a drag does NOT open on Sell.
        m.attempt_sell_to_vendor(ObjectId(12), ObjectId(55));
        let out = m.apply(&info(13, &[100]), &tree);
        assert_eq!(out.mode, vocab::SHOP_MODE_BUY);
        assert_eq!(out.add_to_sell, None);
    }

    /// §3.16.4: create on first sight, overwrite on a re-open, release on a switch.
    #[test]
    fn materialise_and_teardown() {
        let mut m = VendorModel::new();
        let tree = InventoryModel::new(0);

        let out = m.apply(&info(10, &[100, 101]), &tree);
        assert!(!out.reopened);
        assert_eq!(
            out.materialise,
            vec![(100, Materialise::Create), (101, Materialise::Create)]
        );
        assert!(out.released.is_empty());
        assert_eq!(m.stock().len(), 2);
        assert_eq!(
            m.stock()[0],
            StockRow {
                amount: -1,
                iid: 100
            }
        );

        // The unsolicited re-send after a buy: same vendor, ids overwrite.
        let out = m.apply(&info(10, &[100, 102]), &tree);
        assert!(out.reopened);
        assert_eq!(
            out.materialise,
            vec![(100, Materialise::Overwrite), (102, Materialise::Create)]
        );

        // Opening a different shop releases the old stock…
        let out = m.apply(&info(20, &[200]), &tree);
        assert!(!out.reopened);
        assert_eq!(out.released, vec![100, 101, 102]);

        // …and closing releases the new one, sending nothing.
        assert_eq!(m.close(), vec![200]);
        assert_eq!(m.vendor(), None);
    }

    /// §3.16.4: a stock id colliding with a player-owned object is left alone — the
    /// branch a corpus replay cannot reach (it runs with an empty tree).
    #[test]
    fn player_owned_stock_id_is_skipped() {
        use ac_proto::objects::{ObjectCreate, ObjectMessage, PublicWeenieDesc};
        let mut tree = InventoryModel::new(0x5000_0001);
        let create = |gid: u32, container: u32| {
            ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(gid),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie: PublicWeenieDesc {
                    container_id: (container != 0).then_some(container),
                    ..Default::default()
                },
            }))
        };
        // The player node must exist first: §3.10's second consequence defers a
        // container move to an unknown destination rather than inventing it.
        tree.apply(&create(0x5000_0001, 0));
        tree.apply(&create(100, 0x5000_0001));
        assert!(tree.contains(100));

        let mut m = VendorModel::new();
        let out = m.apply(&info(10, &[100, 101]), &tree);
        assert_eq!(
            out.materialise,
            vec![
                (100, Materialise::SkipPlayerOwned),
                (101, Materialise::Create)
            ]
        );
    }

    /// §3.15.4's two button laws, and the coalesce rule they disagree about.
    #[test]
    fn button_laws() {
        let v = ObjectId(10);
        let rows = [
            Staged { iid: 1, amount: 2 },
            Staged { iid: 2, amount: 1 },
            Staged { iid: 1, amount: 3 },
        ];
        // Coalesced: first row wins the position, amounts sum, order is panel order.
        let (list, coalesced) = record_contents(&rows);
        assert!(coalesced);
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].iid, list[0].amount), (1, 5));
        assert_eq!((list[1].iid, list[1].amount), (2, 1));

        // Buy sends anyway; Sell refuses.
        assert!(buy_button(v, &rows, 0).is_some());
        assert!(sell_button(v, &rows).is_none());

        // An empty panel: Sell sends an empty list, Buy refuses.
        assert!(matches!(
            sell_button(v, &[]),
            Some(VendorAction::Sell { ref items, .. }) if items.is_empty()
        ));
        assert!(buy_button(v, &[], 0).is_none());
    }

    /// §3.15.6: the clear is two-part — kind AND vendor id.
    #[test]
    fn shop_gate_clear_is_two_part() {
        assert!(clears_shop_gate(vocab::IR_SHOP_EVENT, 10, 10));
        // Right kind, wrong vendor: an unsolicited 0x0062 cannot cancel a pickup.
        assert!(!clears_shop_gate(vocab::IR_SHOP_EVENT, 10, 11));
        // Right object, wrong kind: a 0x0062 for the object a pickup is pending on.
        assert!(!clears_shop_gate(0x01, 10, 10));
    }
}

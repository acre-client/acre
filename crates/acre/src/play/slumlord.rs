//! The slumlord (house purchase / maintenance) panel — `specs/ui/slumlord.md` (A·R334),
//! `ui/panels.md` §6.36; item HP1.
//!
//! ONLY the arrival of `0x021D HouseProfile` opens it (§1): the Use of the crystal is an
//! ordinary `0x0036` that opens nothing. `RecvNotice_UpdateHouseProfile` copies the profile,
//! `RefreshHouse`s the texts, shows the env child `0x10000060` (PanelID 21) and watches the
//! lord at 9.0 m. The tabs set the operation (§3); the player drags payment in (§5) against
//! the client's own price model (§5.1: pyreals = the DAT's COINSTACK, trade notes = the
//! DAT's TradeNotes map); the two buttons and their boxes (§6); `MakePayment` (§7); the
//! server's answers and the `0x0258` re-query (§8).

use std::collections::HashMap;

use ac_proto::interact::InteractAction;
use ac_proto::interactevents::HouseProfile;
use ac_proto::items::ItemAction;
use ac_types::ObjectId;
use ac_ui::dialog::DialogRequest;
use ac_ui::panels::slumlord as ids;
use ac_ui::tree::{STATE_GHOSTED, STATE_NORMAL};

use super::app::App;
use crate::panels::drop::{self as dropbind, AcceptFacts, AcceptPanel, DragIcon};
use crate::rangecheck::RangeHandler;

/// `MaxLordDistance` (§1 step 4): the range watch on the slumlord, in metres.
pub const MAX_LORD_DISTANCE: f64 = 9.0;
/// `CHECK_LORD_INTERVAL` (§1 step 4): the watch's period, seconds.
pub const CHECK_LORD_INTERVAL: f64 = 1.0;
/// The panel's lines print at chat type `0x1A` (§5.2).
const LINE_TYPE: u32 = 0x1A;
/// `HouseProfile::_type` 4 — an apartment: Buy skips the purchase box (§6).
pub const HOUSE_TYPE_APARTMENT: i32 = 4;

/// The purchase box's text (§6), a wide literal in both images.
pub const PURCHASE_TEXT: &str = "When you buy a landscape house like this one, you are restricted from buying another for 30 days. Are you sure you want to buy this house?";
/// The rent-by-proxy box's text (§6).
pub const PROXY_TEXT: &str =
    "You are paying maintenance on someone else's house. Are you sure you wish to continue?";
/// `DragItemAcceptable` test 3's line on a drop (§5.2).
pub const NOT_CARRYING: &str = "You can only trade items you are carrying";
/// The split lines (§5.2, `AcceptDragObject`).
pub const SPLITTING: &str = "Splitting the {} before adding to housing panel";
pub const CANNOT_SPLIT: &str = "Cannot split the stack for dwelling costs";

/// `HouseOp` (`+0x6F8`, §2 / §3): the current operation, which follows the VISIBLE page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HouseOp {
    #[default]
    None,
    Buy,
    Rent,
}

/// One `HousePaymentList` line (§5.1): `{wcid, num, paid, name, pname}`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaymentLine {
    pub wcid: u32,
    pub num: u32,
    pub paid: u32,
    pub name: String,
    pub pname: String,
}

impl PaymentLine {
    pub fn from_wire(p: &ac_proto::interactevents::HousePayment) -> PaymentLine {
        PaymentLine {
            wcid: p.wcid,
            num: p.num,
            paid: p.paid,
            name: p.name.text().to_string(),
            pname: p.pname.text().to_string(),
        }
    }

    /// `HousePayment::GetName` (§4): `num == 1` → `name`; else `pname` when non-empty; else
    /// `name` + `es` when it ends in `s` or `x`, else + `s`.
    pub fn display_name(&self) -> String {
        if self.num == 1 {
            return self.name.clone();
        }
        if !self.pname.is_empty() {
            return self.pname.clone();
        }
        if self.name.ends_with('s') || self.name.ends_with('x') {
            format!("{}es", self.name)
        } else {
            format!("{}s", self.name)
        }
    }
}

/// The price model's two DAT facts (§5.1): the coin line's WCID (`COINSTACK`) and the
/// trade notes' WCID → value map.
#[derive(Debug, Clone, Copy)]
pub struct Money<'a> {
    pub coin_wcid: Option<u32>,
    pub notes: &'a HashMap<u32, u32>,
}

impl Money<'_> {
    fn note_value(&self, wcid: u32) -> Option<u32> {
        self.notes.get(&wcid).copied()
    }
}

/// `HousePaymentList::IsPaidInFull`: every line `paid ≥ num` (§5.1).
pub fn is_paid_in_full(lines: &[PaymentLine]) -> bool {
    lines.iter().all(|l| l.paid >= l.num)
}

/// `HousePaymentList::ClearPayment`: every `paid` to 0 (§5.1).
pub fn clear_payment(lines: &mut [PaymentLine]) {
    for l in lines {
        l.paid = 0;
    }
}

/// `NeedsMore(wcid)` (§5.1), walking the lines in order — the first match decides: the coin
/// line with a trade-note WCID → `paid < num` and the note's value ≤ `num − paid`; a line
/// with this WCID → `paid < num`; no line → false.
pub fn needs_more(lines: &[PaymentLine], money: Money<'_>, wcid: u32) -> bool {
    let note = money.note_value(wcid);
    for l in lines {
        if let (Some(coin), Some(value)) = (money.coin_wcid, note) {
            if l.wcid == coin {
                return l.paid < l.num && value <= l.num - l.paid;
            }
        }
        if l.wcid == wcid {
            return l.paid < l.num;
        }
    }
    false
}

/// `Pay(wcid, count)` (`AttemptToPay`, §5.1): accepted iff it pays something. The coin line
/// with a note → `need = num − paid`; `value ≤ need` → `k = min(count, ⌊need / value⌋)`
/// notes, `paid += k·value`; else nothing. A line with this WCID → `count < 1` or already
/// full → nothing; else `paid = min(num, paid + count)`. `count` 0 reads as 1.
pub fn pay(lines: &mut [PaymentLine], money: Money<'_>, wcid: u32, count: u32) -> bool {
    let count = count.max(1);
    let note = money.note_value(wcid);
    for l in lines.iter_mut() {
        if let (Some(coin), Some(value)) = (money.coin_wcid, note) {
            if l.wcid == coin {
                let need = l.num.saturating_sub(l.paid);
                if value == 0 || value > need {
                    return false;
                }
                let k = count.min(need / value);
                if k == 0 {
                    return false;
                }
                l.paid += k * value;
                return true;
            }
        }
        if l.wcid == wcid {
            if l.paid >= l.num {
                return false;
            }
            l.paid = l.num.min(l.paid + count);
            return true;
        }
    }
    false
}

/// `RemovePayment(wcid, count)` (§5.1): the coin line with a note → `count · value`; a line
/// with this WCID → `count`; `paid −= amount`, floored at 0. `count` 0 reads as 1.
pub fn remove_payment(lines: &mut [PaymentLine], money: Money<'_>, wcid: u32, count: u32) {
    let count = count.max(1);
    let note = money.note_value(wcid);
    for l in lines.iter_mut() {
        if let (Some(coin), Some(value)) = (money.coin_wcid, note) {
            if l.wcid == coin {
                l.paid = l.paid.saturating_sub(count * value);
                return;
            }
        }
        if l.wcid == wcid {
            l.paid = l.paid.saturating_sub(count);
            return;
        }
    }
}

/// `InsertCommas` (§4): a comma every three digits from the right, the sign kept.
pub fn insert_commas(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 {
        format!("-{out}")
    } else {
        out
    }
}

/// `HouseProfile::ComposeText` (Buy: `<num> <name>`) / `ComposeText2` (Rent:
/// `<paid>/<num> <name>`), the lines joined by `", "`, then the trailing `,` / spaces trimmed
/// (§4).
pub fn compose_text(lines: &[PaymentLine], with_paid: bool) -> String {
    let parts: Vec<String> = lines
        .iter()
        .map(|l| {
            if with_paid {
                format!(
                    "{}/{} {}",
                    insert_commas(i64::from(l.paid)),
                    insert_commas(i64::from(l.num)),
                    l.display_name()
                )
            } else {
                format!("{} {}", insert_commas(i64::from(l.num)), l.display_name())
            }
        })
        .collect();
    parts.join(", ").trim_end_matches([',', ' ']).to_string()
}

/// `Owner: ` + the profile's `_name`, or `Owner: None` when it is empty (§4).
pub fn owner_text(name: &str) -> String {
    if name.is_empty() {
        "Owner: None".to_string()
    } else {
        format!("Owner: {name}")
    }
}

/// `gmSlumlordUI`'s members (§2): the slumlord id `+0x6EC`, the panel's copy of the profile
/// `+0x6F0` (the backup `+0x6F4` is written and never read — not kept), the two payment
/// lists with the client's own `paid` counts, the two item lists' rows in add order, and
/// the two boxes' dialog contexts (`+0x720` / `+0x724`).
#[derive(Debug, Clone, Default)]
pub struct SlumlordPanel {
    pub slumlord: u32,
    pub profile: Option<HouseProfile>,
    pub buy: Vec<PaymentLine>,
    pub rent: Vec<PaymentLine>,
    pub buy_rows: Vec<u32>,
    pub rent_rows: Vec<u32>,
    pub purchase_box: Option<u32>,
    pub proxy_box: Option<u32>,
}

impl App {
    /// The panel's root in this tree — the env child `0x10000060` — and its `PanelID`.
    pub fn slumlord_panel(&self) -> Option<(usize, u32)> {
        let root = self.ui.index_of(ids::ROOT)?;
        Some((root, self.ui.input.panel_id_of(&self.ui.gameplay, root)?))
    }

    /// Is the slumlord panel shown?
    pub fn slumlord_shown(&self) -> bool {
        self.slumlord_panel()
            .is_some_and(|(root, _)| self.ui.gameplay.is_shown(root))
    }

    /// `SetVisible` on the panel → element `0x18` → `gmEnvPanelUI`'s law (§1 step 5: the env
    /// slot the vendor / trade / external container / salvage children share).
    fn slumlord_panel_visible(&mut self, shown: bool) {
        let Some((root, pid)) = self.slumlord_panel() else {
            self.log(
                "slumlord: the classic_slumlord env child (0x10000060) is not in the gameplay tree",
            );
            return;
        };
        self.env_panel_visible(root, pid, shown);
    }

    /// The operation follows the VISIBLE page (§3): the Buy page shown → Buy, the
    /// Maintenance page shown → Rent, neither (or the panel hidden) → none.
    pub fn slumlord_op(&self) -> HouseOp {
        if !self.slumlord_shown() {
            return HouseOp::None;
        }
        let shown = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .is_some_and(|e| app.ui.gameplay.is_shown(e))
        };
        if shown(self, ids::PAGE_BUY) {
            HouseOp::Buy
        } else if shown(self, ids::PAGE_RENT) {
            HouseOp::Rent
        } else {
            HouseOp::None
        }
    }

    fn slumlord_list_of(op: HouseOp) -> Option<u32> {
        match op {
            HouseOp::Buy => Some(ids::BUY_LIST),
            HouseOp::Rent => Some(ids::RENT_LIST),
            HouseOp::None => None,
        }
    }

    fn slumlord_rows(&self, op: HouseOp) -> &[u32] {
        match op {
            HouseOp::Buy => &self.slumlord.buy_rows,
            HouseOp::Rent => &self.slumlord.rent_rows,
            HouseOp::None => &[],
        }
    }

    fn slumlord_rows_mut(&mut self, op: HouseOp) -> Option<&mut Vec<u32>> {
        match op {
            HouseOp::Buy => Some(&mut self.slumlord.buy_rows),
            HouseOp::Rent => Some(&mut self.slumlord.rent_rows),
            HouseOp::None => None,
        }
    }

    fn slumlord_set_text(&mut self, id: u32, text: &str) {
        let (Some(e), Some(entry)) = (
            self.ui.index_of(id),
            self.ui.text_props().map(|tp| tp.entry),
        ) else {
            return;
        };
        self.ui.gameplay.set_text(e, entry, text);
    }

    fn slumlord_button_set_state(&mut self, id: u32, state: u32) {
        if let Some(e) = self.ui.index_of(id) {
            self.ui.gameplay.set_button_state(e, state);
        }
    }

    /// `RecvNotice_UpdateHouseProfile(slumlord, profile)` (§1 step 4), in order: `UpdateHouse`
    /// (the id, the profile copied) + `RefreshHouse` (§4); `SetVisible(1)` — the ONLY show in
    /// the class, so every `0x021D` shows the panel; the lord watched at 9.0 m every 1.0 s.
    pub fn recv_update_house_profile(&mut self, slumlord: u32, profile: &HouseProfile) {
        self.log(&format!(
            "<- 0x021D HouseProfile from {} ({slumlord:#010x}): id {:#010x} owner {:#010x} {:?} type {} min_level {} buy [{}] rent [{}]",
            self.object_name(slumlord),
            profile.id,
            profile.owner,
            profile.name.text(),
            profile.house_type,
            profile.min_level,
            profile
                .buy
                .iter()
                .map(|p| format!("{} x{} paid {} ({})", p.name.text(), p.num, p.paid, p.wcid))
                .collect::<Vec<_>>()
                .join(", "),
            profile
                .rent
                .iter()
                .map(|p| format!("{} x{} paid {} ({})", p.name.text(), p.num, p.paid, p.wcid))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        // `UpdateHouse`: the slumlord id and the panel's own copy of the profile.
        self.slumlord.slumlord = slumlord;
        self.slumlord.profile = Some(profile.clone());
        self.slumlord.buy = profile.buy.iter().map(PaymentLine::from_wire).collect();
        self.slumlord.rent = profile.rent.iter().map(PaymentLine::from_wire).collect();
        self.slumlord_refresh_house();
        self.slumlord_panel_visible(true);
        let now = self.now();
        self.range_checks.register(
            RangeHandler::Slumlord,
            slumlord,
            MAX_LORD_DISTANCE,
            true,
            false,
            CHECK_LORD_INTERVAL,
            0.0,
            now,
        );
        self.log(&format!(
            "slumlord: the panel shown (env child 0x10000060), op {:?}; watching {} at {MAX_LORD_DISTANCE} m every {CHECK_LORD_INTERVAL} s",
            self.slumlord_op(),
            self.object_name(slumlord)
        ));
    }

    /// `RefreshHouse` (§4): the Buy requirements (`ComposeText`), the Maintenance requirements
    /// (`ComposeText2`, the server's `paid` figures shown), both owner Texts; then
    /// `CleanItemLists` — which zeroes the client's `paid` counts, so its own counting starts
    /// from zero — and `UpdateButtons`.
    fn slumlord_refresh_house(&mut self) {
        let buy_text = compose_text(&self.slumlord.buy, false);
        let rent_text = compose_text(&self.slumlord.rent, true);
        let name = self
            .slumlord
            .profile
            .as_ref()
            .map(|p| p.name.text().to_string())
            .unwrap_or_default();
        let owner = owner_text(&name);
        self.slumlord_set_text(ids::BUY_REQUIREMENTS, &buy_text);
        self.slumlord_set_text(ids::RENT_REQUIREMENTS, &rent_text);
        self.slumlord_set_text(ids::BUY_OWNER, &owner);
        self.slumlord_set_text(ids::RENT_OWNER, &owner);
        self.log(&format!(
            "slumlord: RefreshHouse — buy {buy_text:?}, maintenance {rent_text:?}, {owner:?}"
        ));
        self.slumlord_clean_item_lists();
        self.slumlord_update_buttons();
    }

    /// `CleanItemLists` (§5.4): BOTH lists' rows lose their trade mark and are flushed, both
    /// buttons `SetState(0xD)`, both payment lists' `paid` zeroed.
    fn slumlord_clean_item_lists(&mut self) {
        let rows: Vec<u32> = self
            .slumlord
            .buy_rows
            .iter()
            .chain(self.slumlord.rent_rows.iter())
            .copied()
            .collect();
        for id in rows {
            self.set_trade_state(id, 0);
        }
        self.slumlord.buy_rows.clear();
        self.slumlord.rent_rows.clear();
        self.slumlord_button_set_state(ids::BUY_BUTTON, STATE_GHOSTED);
        self.slumlord_button_set_state(ids::RENT_BUTTON, STATE_GHOSTED);
        clear_payment(&mut self.slumlord.buy);
        clear_payment(&mut self.slumlord.rent);
    }

    /// `UpdateButtons` (§5.5): op 0 → both ghosted; else Buy = 1 iff the house is unowned AND
    /// `IsPaidInFull(Buy)`, Maintenance = 1 iff the Rent list holds at least one row.
    fn slumlord_update_buttons(&mut self) {
        let op = self.slumlord_op();
        if op == HouseOp::None {
            self.slumlord_button_set_state(ids::BUY_BUTTON, STATE_GHOSTED);
            self.slumlord_button_set_state(ids::RENT_BUTTON, STATE_GHOSTED);
            return;
        }
        let unowned = self.slumlord.profile.as_ref().is_some_and(|p| p.owner == 0);
        let buy = if unowned && is_paid_in_full(&self.slumlord.buy) {
            STATE_NORMAL
        } else {
            STATE_GHOSTED
        };
        let rent = if self.slumlord.rent_rows.is_empty() {
            STATE_GHOSTED
        } else {
            STATE_NORMAL
        };
        self.slumlord_button_set_state(ids::BUY_BUTTON, buy);
        self.slumlord_button_set_state(ids::RENT_BUTTON, rent);
    }

    /// The panel's own 0x18 flip (§3): shown or hidden → `CleanItemLists` + `UpdateButtons`;
    /// hidden → `OnVisibilityChanged(false)`'s `UnregisterAllObjectRangeHandlers` (§8). The
    /// profile, the slumlord id and the open tab survive a close.
    pub fn slumlord_on_visibility_changed(&mut self, shown: bool) {
        let n = self.slumlord.buy_rows.len() + self.slumlord.rent_rows.len();
        self.slumlord_clean_item_lists();
        self.slumlord_update_buttons();
        if !shown {
            self.range_checks.unregister_all(RangeHandler::Slumlord);
        }
        self.log(&format!(
            "slumlord: {} — {n} row(s) released, nothing sent",
            if shown { "shown" } else { "hidden" }
        ));
    }

    /// `OnObjectRangeExit(slumlord)` (§8): more than 9.0 m from the lord → `SetVisible(0)`.
    pub fn slumlord_range_exit(&mut self, id: u32) {
        if id == 0 || id != self.slumlord.slumlord {
            return;
        }
        self.log(&format!(
            "slumlord: {} left {MAX_LORD_DISTANCE} m — the panel closes",
            self.object_name(id)
        ));
        self.slumlord_panel_visible(false);
    }

    /// `IsPaymentAllowed` (§5.2 test 5): Buy → the house is unowned; Rent → it is owned.
    fn slumlord_payment_allowed(&self, op: HouseOp) -> bool {
        let owner = self.slumlord.profile.as_ref().map(|p| p.owner);
        match (op, owner) {
            (HouseOp::Buy, Some(o)) => o == 0,
            (HouseOp::Rent, Some(o)) => o != 0,
            _ => false,
        }
    }

    /// `ACCWeenieObject::GetNumContainedItems(object) > 0`.
    fn slumlord_has_contents(&self, object: u32) -> bool {
        let model = self.session.inventory();
        !crate::items::pack_items(model, ObjectId(object)).is_empty()
            || !crate::items::pack_containers(model, ObjectId(object)).is_empty()
    }

    /// The object's `{wcid, count}` for the price model (§5.1): its weenie class and its
    /// stack size, 0 read as 1 (`ACCWeenieObject::GetHousePayment`).
    fn slumlord_payment_of(&self, object: u32) -> Option<(u32, u32)> {
        let wcid = self.session.object(object)?.wcid;
        let count = self
            .session
            .inventory()
            .get(object)
            .map_or(0, |n| n.weenie.stack_size)
            .max(1);
        Some((wcid, count))
    }

    /// `DragItemAcceptable(id, quiet)` (§5.2's seven tests, in order): a current list; the
    /// object resolves; `IsOwnedByPlayer` (the sentence on a drop only); not already listed;
    /// `IsPaymentAllowed`; contents → accept outright; `NeedsMore(wcid)`.
    pub fn slumlord_drag_acceptable(&mut self, list: u32, icon: DragIcon, quiet: bool) -> bool {
        let op = self.slumlord_op();
        let has_list = op != HouseOp::None && Self::slumlord_list_of(op) == Some(list);
        let object = icon.object;
        if has_list && self.session.inventory().get(object).is_none() {
            return false;
        }
        let money = Money {
            coin_wcid: self.ui.coinstack_wcid,
            notes: &self.ui.trade_notes,
        };
        let needs = match (self.slumlord_payment_of(object), op) {
            (Some((wcid, _)), HouseOp::Buy) => needs_more(&self.slumlord.buy, money, wcid),
            (Some((wcid, _)), HouseOp::Rent) => needs_more(&self.slumlord.rent, money, wcid),
            _ => false,
        };
        let facts = AcceptFacts {
            has_list,
            already_listed: self.slumlord_rows(op).contains(&object),
            is_empty: !self.slumlord_has_contents(object),
            payment_allowed: self.slumlord_payment_allowed(op),
            needs_more: needs,
            ..AcceptFacts::default()
        };
        let owned = self.owned_by_player(object);
        let verdict = dropbind::drag_item_acceptable(AcceptPanel::Slumlord, icon, owned, facts);
        if !quiet {
            if let Some(m) = verdict.message {
                self.add_text_to_scroll(m, LINE_TYPE, 0);
            }
        }
        verdict.accepted
    }

    /// `OnItemListDragOver` (§5.2's hover lamp): a zero object or an alias bit paints
    /// nothing; else `DragItemAcceptable(id, quiet = 1)` → accept / refuse; never prints.
    pub fn slumlord_drag_over(&mut self, list: u32, icon: DragIcon) -> dropbind::DragAccept {
        if icon.object == 0 || icon.is_alias() {
            return dropbind::DragAccept::Neutral;
        }
        if self.slumlord_drag_acceptable(list, icon, true) {
            dropbind::DragAccept::Accept
        } else {
            dropbind::DragAccept::Reject
        }
    }

    /// `HandleDropRelease` (§5.2): the drag names an object with no alias bit, dropped on the
    /// CURRENT list → `DragItemAcceptable(quiet 0)` → `AcceptDragObject`.
    pub fn slumlord_drop(&mut self, list: u32, icon: DragIcon) {
        if icon.object == 0 || icon.is_alias() {
            return;
        }
        if self.slumlord_drag_acceptable(list, icon, false) {
            self.slumlord_accept_drag_object(icon.object);
        }
    }

    /// `AcceptDragObject(id)` (§5.2): the whole stack dragged → the object's waiting state
    /// cleared, `AddObject`, `UpdateButtons`; a split (the split strip's size below the
    /// stack's) → the ordinary split request into the item's own container and *Splitting the
    /// <name> before adding to housing panel* — nothing is added, the new pile must be dragged
    /// in again; a refused split → *Cannot split the stack for dwelling costs*.
    fn slumlord_accept_drag_object(&mut self, id: u32) {
        let selected = self.selected.as_ref().map(|(g, _)| *g);
        let split = selected == Some(id)
            && self.split.shown
            && self.split.split_size < self.split.max_split_size;
        if !split {
            self.set_waiting(id, false);
            self.slumlord_add_object(id);
            self.slumlord_update_buttons();
            return;
        }
        let container = self
            .session
            .inventory()
            .get(id)
            .map_or(0, |n| n.weenie.container_id);
        let action = ItemAction::StackableSplitToContainer {
            stack: ObjectId(id),
            container: ObjectId(container),
            placement: 0,
            amount: self.split.split_size as i32,
        };
        let name = self.object_name(id);
        match self.send_item(&action) {
            Ok(step) => {
                let _ = self.emit(&step);
                let line = SPLITTING.replace("{}", &name);
                self.add_text_to_scroll(&line, LINE_TYPE, 0);
            }
            Err(e) => {
                self.log(&format!("slumlord: the split request refused: {e}"));
                self.add_text_to_scroll(CANNOT_SPLIT, LINE_TYPE, 0);
            }
        }
    }

    /// `AddObject` (§5.2): with contents → `AddContainer` (each contained item that passes
    /// `DragItemAcceptable(quiet 1)` → `AddObject`, sub-packs recursing; the container is
    /// never a row; nothing printed); else `AddItem`.
    fn slumlord_add_object(&mut self, id: u32) {
        if self.slumlord_has_contents(id) {
            let model = self.session.inventory();
            let mut contents = crate::items::pack_items(model, ObjectId(id));
            contents.extend(crate::items::pack_containers(model, ObjectId(id)));
            let op = self.slumlord_op();
            let Some(list) = Self::slumlord_list_of(op) else {
                return;
            };
            for c in contents {
                let icon = DragIcon {
                    object: c,
                    ..DragIcon::default()
                };
                if self.slumlord_drag_acceptable(list, icon, true) {
                    self.slumlord_add_object(c);
                }
            }
        } else {
            self.slumlord_add_item(id);
        }
    }

    /// `AddItem` (§5.2): not a container, a current list, not already listed → `Pay(op,
    /// {wcid, count})`; accepted → `SetTradeState(1)`, the row appended LAST (the object's
    /// `BeingDeleted` is heard through the object-removal path); a `Pay` that pays nothing
    /// adds nothing, silently.
    fn slumlord_add_item(&mut self, id: u32) {
        let op = self.slumlord_op();
        if op == HouseOp::None || self.slumlord_rows(op).contains(&id) {
            return;
        }
        let Some((wcid, count)) = self.slumlord_payment_of(id) else {
            return;
        };
        let money = Money {
            coin_wcid: self.ui.coinstack_wcid,
            notes: &self.ui.trade_notes,
        };
        let accepted = match op {
            HouseOp::Buy => pay(&mut self.slumlord.buy, money, wcid, count),
            HouseOp::Rent => pay(&mut self.slumlord.rent, money, wcid, count),
            HouseOp::None => false,
        };
        if !accepted {
            self.log(&format!(
                "slumlord: {} (wcid {wcid} x{count}) pays nothing — not added",
                self.object_name(id)
            ));
            return;
        }
        self.set_trade_state(id, 1);
        if let Some(rows) = self.slumlord_rows_mut(op) {
            rows.push(id);
        }
        let lines = match op {
            HouseOp::Buy => &self.slumlord.buy,
            _ => &self.slumlord.rent,
        };
        let paid: Vec<String> = lines
            .iter()
            .map(|l| format!("{}/{} {}", l.paid, l.num, l.display_name()))
            .collect();
        self.log(&format!(
            "slumlord: row {} = {} (wcid {wcid} x{count}) — {:?} now [{}]",
            self.slumlord_rows(op).len(),
            self.object_name(id),
            op,
            paid.join(", ")
        ));
    }

    /// `RemoveItem(object)` (§5.3): the row of the CURRENT list whose id matches —
    /// `SetTradeState(0)`, the row deleted, `RemovePayment(op, {wcid, count})`; then
    /// `UpdateButtons`.
    pub fn slumlord_remove_item(&mut self, id: u32) {
        let op = self.slumlord_op();
        let Some(rows) = self.slumlord_rows_mut(op) else {
            return;
        };
        let Some(i) = rows.iter().position(|&r| r == id) else {
            return;
        };
        rows.remove(i);
        self.set_trade_state(id, 0);
        if let Some((wcid, count)) = self.slumlord_payment_of(id) {
            let money = Money {
                coin_wcid: self.ui.coinstack_wcid,
                notes: &self.ui.trade_notes,
            };
            match op {
                HouseOp::Buy => remove_payment(&mut self.slumlord.buy, money, wcid, count),
                HouseOp::Rent => remove_payment(&mut self.slumlord.rent, money, wcid, count),
                HouseOp::None => {}
            }
        }
        self.slumlord_update_buttons();
        self.log(&format!(
            "slumlord: {} removed ({} row(s) left)",
            self.object_name(id),
            self.slumlord_rows(op).len()
        ));
    }

    /// `RecvNotice_ItemListBeginDrag` for the CURRENT list (§5.3): the row leaves at the
    /// start of the drag, wherever it is dropped.
    pub fn slumlord_begin_drag(&mut self, list: u32, object: u32) {
        if Self::slumlord_list_of(self.slumlord_op()) != Some(list) {
            return;
        }
        self.slumlord_remove_item(object);
    }

    /// `0x186A8 ServerSaysMoveItem` (§5.3): a listed object no longer owned by the player.
    pub fn slumlord_server_says_move_item(&mut self, moved: u32) {
        let op = self.slumlord_op();
        if !self.slumlord_rows(op).contains(&moved) || self.owned_by_player(moved) {
            return;
        }
        self.slumlord_remove_item(moved);
    }

    /// `BeingDeleted` (`0x186AF`) on a listed object (§5.3).
    pub fn slumlord_object_removed(&mut self, id: u32) {
        let op = self.slumlord_op();
        if !self.slumlord_rows(op).contains(&id) {
            return;
        }
        self.slumlord_remove_item(id);
    }

    /// Message 1 (§6): the tabs open their page (`ui/widgets.md` §4.4.1); the close button
    /// `SetVisible(0)`; **Buy** — an apartment (`_type` 4) → `MakePayment` at once, else the
    /// purchase box; **Maintenance** — the player is the owner → `MakePayment`, else the
    /// rent-by-proxy box. A ghosted button never clicks (`ui/widgets.md` §4.4.3 — the
    /// framework refuses the hit); a second click while its box is up does nothing. Answers
    /// whether `element` was the panel's.
    pub fn slumlord_button_press(&mut self, element: usize) -> bool {
        let owner = |app: &App, id: u32| {
            app.ui
                .index_of(id)
                .is_some_and(|b| b == element || app.ui.gameplay.is_descendant(element, b))
        };
        for tab in [ids::TAB_BUY, ids::TAB_RENT] {
            if owner(self, tab) {
                if let (Some(wp), Some(host)) = (self.ui.wprops, self.ui.index_of(ids::ROOT)) {
                    let _ = ac_ui::panel::open_tab(&mut self.ui.gameplay, &wp, host, tab);
                    // Its `0x2C` climbs to nobody (§6.4.2.2 (c.1)) — dropped.
                    self.deliver_element_messages();
                }
                // The page flip sets the op (§3) and re-runs the buttons.
                self.slumlord_update_buttons();
                self.log(&format!(
                    "slumlord: tab {tab:#010x} — op {:?}",
                    self.slumlord_op()
                ));
                return true;
            }
        }
        if owner(self, ids::CLOSE_BUTTON) {
            self.slumlord_panel_visible(false);
            return true;
        }
        if owner(self, ids::BUY_BUTTON) {
            let apartment = self
                .slumlord
                .profile
                .as_ref()
                .is_some_and(|p| p.house_type == HOUSE_TYPE_APARTMENT);
            if apartment {
                self.slumlord_make_payment();
            } else if self.slumlord.purchase_box.is_none() {
                self.slumlord.purchase_box = self.slumlord_make_box(PURCHASE_TEXT);
            }
            return true;
        }
        if owner(self, ids::RENT_BUTTON) {
            let me = self.session.player_id().map_or(0, |p| p.0);
            let is_owner = self
                .slumlord
                .profile
                .as_ref()
                .is_some_and(|p| p.owner == me);
            if is_owner {
                self.slumlord_make_payment();
            } else if self.slumlord.proxy_box.is_none() {
                self.slumlord.proxy_box = self.slumlord_make_box(PROXY_TEXT);
            }
            return true;
        }
        false
    }

    /// `DialogFactory::MakeDialogInCurrentUI({0x8E = 1, 0xC5 text})` (§6): the Yes/No box —
    /// not modal, no timer, the same request as the fellowship box. Answers its context.
    fn slumlord_make_box(&mut self, text: &str) -> Option<u32> {
        let req = DialogRequest::confirmation(text);
        match self.make_dialog(req) {
            Ok(dialog) => {
                self.ui.fit_dialog(&mut self.dialogs, dialog);
                self.log(&format!("slumlord: box {dialog} — {text:?}"));
                Some(dialog)
            }
            Err(e) => {
                self.log(&format!("slumlord: box: {e:?}"));
                None
            }
        }
    }

    /// `RecvNotice_CloseDialog` (§6): the context matched against the purchase box, then the
    /// proxy box; cleared first; purchase Yes → `MakePayment` only if `IsPaidInFull(Buy)`
    /// still holds, rent Yes → if the Rent list is non-empty; **No → `SetVisible(0)`** — the
    /// whole panel closes. Answers whether `context` was one of the panel's boxes.
    pub fn slumlord_close_dialog(&mut self, context: u32, yes: bool) -> bool {
        if self.slumlord.purchase_box == Some(context) {
            self.slumlord.purchase_box = None;
            if yes {
                if is_paid_in_full(&self.slumlord.buy) {
                    self.slumlord_make_payment();
                }
            } else {
                self.slumlord_panel_visible(false);
            }
            return true;
        }
        if self.slumlord.proxy_box == Some(context) {
            self.slumlord.proxy_box = None;
            if yes {
                if !self.slumlord.rent_rows.is_empty() {
                    self.slumlord_make_payment();
                }
            } else {
                self.slumlord_panel_visible(false);
            }
            return true;
        }
        false
    }

    /// `MakePayment` (§7): op 1 or 2, a current list, a non-zero slumlord; the rows' ids
    /// first to last (an empty list → nothing sent, nothing cleared); `CleanItemLists` +
    /// `UpdateButtons` BEFORE the send; `0x021C BuyHouse` / `0x0221 RentHouse
    /// {slumlord, items}`. The panel stays open.
    fn slumlord_make_payment(&mut self) {
        let op = self.slumlord_op();
        let slumlord = self.slumlord.slumlord;
        let items: Vec<u32> = self.slumlord_rows(op).to_vec();
        if op == HouseOp::None || slumlord == 0 || items.is_empty() {
            return;
        }
        self.slumlord_clean_item_lists();
        self.slumlord_update_buttons();
        let action = match op {
            HouseOp::Buy => InteractAction::BuyHouse {
                slumlord: ObjectId(slumlord),
                items: items.clone(),
            },
            _ => InteractAction::RentHouse {
                slumlord: ObjectId(slumlord),
                items: items.clone(),
            },
        };
        let step = self.session.send_interact_action(&action);
        let _ = self.emit(&step);
        let names: Vec<String> = items.iter().map(|&i| self.object_name(i)).collect();
        self.log(&format!(
            "-> {} {{{}, [{}]}}",
            match op {
                HouseOp::Buy => "BuyHouse (0x021C)",
                _ => "RentHouse (0x0221)",
            },
            self.object_name(slumlord),
            names.join(", ")
        ));
    }

    /// `RecvNotice_FailedHouseTransaction` (§8): `0x0226` / `0x0259` reach one handler; the
    /// code is ignored — if the panel holds a profile (any `0x021D` this session; it need not
    /// be visible) the client sends `0x0258 QueryLord {slumlord}`, whose `0x021D` answer
    /// re-opens the panel. Nothing is printed for 1121.
    pub fn recv_failed_house_transaction(&mut self, opcode: u32, status: u32) {
        self.log(&format!(
            "<- {opcode:#06x} house status {status} (the client prints nothing for it)"
        ));
        if self.slumlord.profile.is_none() || self.slumlord.slumlord == 0 {
            return;
        }
        let action = InteractAction::QueryLord {
            house: self.slumlord.slumlord,
        };
        let step = self.session.send_interact_action(&action);
        let _ = self.emit(&step);
        self.log(&format!(
            "-> QueryLord (0x0258) {} — the answer's 0x021D re-opens the panel",
            self.object_name(self.slumlord.slumlord)
        ));
    }
}

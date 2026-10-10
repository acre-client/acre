//! Drop targets — `ui/panels.md` §6.20: who accepts a dragged item, what the cursor
//! says, and which `world/inventory.md` §3.14 resolver each drop lands on.
//!
//! `framework.md` §3.12.8 stops at the dispatch level. Item drops do **not** ride the
//! `CatchDroppedItem` / `DragAndDropComplete` vtable pair — they ride the ItemList's
//! own message path, and this module is that game-level half. It decides *which*
//! gesture a release is; `ac_inventory::place` then decides what that gesture sends.

use ac_inventory::place::{self, Ctx, Gesture, Plan, Side};

/// §6.20.1 `DropItemFlags`, folded by `UIElement_ItemList::InqDropIconInfo` @0xE26F0
/// out of five UIItem properties on the drag icon.
pub mod flags {
    /// The dragged object is a pack.
    pub const IS_CONTAINER: u32 = 0x1;
    /// The icon is a **vendor stock row**, not a real object.
    pub const IS_VENDOR: u32 = 0x2;
    /// The icon is a **hotbar shortcut**, not a real object.
    pub const IS_SHORTCUT: u32 = 0x4;
    /// The icon is a **salvage-panel row**.
    pub const IS_SALVAGE: u32 = 0x8;
    /// The union of the three above — the load-bearing one: an *alias* icon stands for
    /// an object that is somewhere else, and **every** real drop target refuses a drag
    /// whose flags intersect it. The single exception is the hotbar, which accepts
    /// `IS_SHORTCUT` because moving a shortcut between wells is its own gesture.
    pub const IS_ALIAS: u32 = 0xE;
}

/// What the drag icon is carrying (`InqDropIconInfo`'s three out-params).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DragIcon {
    pub object: u32,
    pub container: u32,
    pub flags: u32,
}

impl DragIcon {
    pub fn is_alias(&self) -> bool {
        self.flags & flags::IS_ALIAS != 0
    }
    pub fn is_shortcut(&self) -> bool {
        self.flags & flags::IS_SHORTCUT != 0
    }
    pub fn is_container(&self) -> bool {
        self.flags & flags::IS_CONTAINER != 0
    }
    /// A zero `object_id` refuses everywhere (§6.20.1).
    pub fn valid(&self) -> bool {
        self.object != 0
    }
}

/// §6.20.2's three drag-accept widget states, set on the hovered cell by
/// `UIElement_UIItem::SetDragAcceptState` @0xE1290.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragAccept {
    /// `0x1000003F` — hidden / neutral (`widgets.md` §4.2's `m_elem_Icon_DragAccept`).
    #[default]
    Neutral,
    /// `0x10000040` — this drop is legal here.
    Accept,
    /// `0x10000041` — legal drag, illegal target.
    Reject,
    /// `0x10000046` — the hovered cell is a pack with room and the drop goes *inside*
    /// it rather than beside it.
    IntoContainer,
}

impl DragAccept {
    /// The widget-state id `SetDragAcceptState` writes.
    pub fn state_id(self) -> u32 {
        match self {
            DragAccept::Neutral => 0x1000_003F,
            DragAccept::Accept => 0x1000_0040,
            DragAccept::Reject => 0x1000_0041,
            DragAccept::IntoContainer => 0x1000_0046,
        }
    }
}

/// One row of §6.20.4's paperdoll slot table, walked out of
/// `gmPaperDollUI::GetLocationInfoFromElementID` @0xA37F0's own jump tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaperdollSlot {
    pub element: u32,
    /// The slot's `INVENTORY_LOC` mask.
    pub mask: u32,
    pub side: Side,
}

const fn slot(element: u32, mask: u32, side: Side) -> PaperdollSlot {
    PaperdollSlot {
        element,
        mask,
        side,
    }
}

/// §6.20.4's 24 rows — CONFIRMED in both images, and `[D4]` proves all 24 ids are real
/// slot children of `classic_paperdoll 0x21000024` in both DAT sets.
///
/// Two laws come out of it:
///
/// - **The main-hand slot is a four-bit mask.** `0x3500000` is `WEAPON_READY_SLOT_LOC`
///   — melee, missile, two-handed and `HELD_LOC` all land in the same element, which is
///   why one paperdoll cell accepts a sword, a bow, a staff and a torch.
/// - **The off-hand slot accepts a melee weapon** — see [`dual_wield_coverage`].
pub const PAPERDOLL_SLOTS: &[PaperdollSlot] = &[
    slot(0x1000_01DA, 0x0000_8000, Side::Right), // neck
    slot(0x1000_01DB, 0x0001_0000, Side::Left),  // wrist L
    slot(0x1000_01DC, 0x0004_0000, Side::Left),  // ring L
    slot(0x1000_01DD, 0x0002_0000, Side::Right), // wrist R
    slot(0x1000_01DE, 0x0008_0000, Side::Right), // ring R
    slot(0x1000_01DF, 0x0350_0000, Side::Right), // weapon — WEAPON_READY_SLOT_LOC
    slot(0x1000_01E0, 0x0080_0000, Side::Right), // ammo
    slot(0x1000_01E1, 0x0020_0000, Side::Left),  // shield
    slot(0x1000_01E2, 0x0000_0002, Side::Right), // shirt
    slot(0x1000_01E3, 0x0000_0040, Side::Right), // pants
    slot(0x1000_058E, 0x0400_0000, Side::Right), // trinket
    slot(0x1000_05E9, 0x0800_0000, Side::Right), // cloak
    slot(0x1000_0595, 0x1000_0000, Side::Right), // sigil 1
    slot(0x1000_0596, 0x2000_0000, Side::Right), // sigil 2
    slot(0x1000_0597, 0x4000_0000, Side::Right), // sigil 3
    slot(0x1000_05AB, 0x0000_0001, Side::Right), // head
    slot(0x1000_05AC, 0x0000_0200, Side::Right), // chest
    slot(0x1000_05AD, 0x0000_0400, Side::Right), // abdomen
    slot(0x1000_05AE, 0x0000_0800, Side::Right), // upper arm
    slot(0x1000_05AF, 0x0000_1000, Side::Right), // lower arm
    slot(0x1000_05B0, 0x0000_0020, Side::Right), // hand
    slot(0x1000_05B1, 0x0000_2000, Side::Right), // upper leg
    slot(0x1000_05B2, 0x0000_4000, Side::Right), // lower leg
    slot(0x1000_05B3, 0x0000_0100, Side::Right), // foot
];

/// `gmPaperDollUI::GetLocationInfoFromElementID` @0xA37F0 — a pure switch, no data.
pub fn paperdoll_slot(element: u32) -> Option<PaperdollSlot> {
    PAPERDOLL_SLOTS
        .iter()
        .copied()
        .find(|s| s.element == element)
}

/// The doll's own drag-mask element `0x100001D6` — the 3D figure, no slot (§6.20.4).
pub const DOLL_DRAG_MASK: u32 = 0x1000_01D6;

/// §6.20.4's dual-wield special case, carried identically by the hover
/// (`gmPaperDollUI::OnItemListDragOver` @0xA4270) and the drop (`AcceptDragObject`
/// @0xA3B10): when the target slot is `SHIELD_LOC` and the item's `_valid_locations`
/// carries `MELEE_WEAPON_LOC`, the item's coverage is treated as if it also carried
/// `SHIELD_LOC` and the drop is sent as `SLOT_SIDE_LEFT`.
///
/// This is the *client* half of the corpus anomaly `world/inventory.md` §4 records —
/// 3,321 creates with `location = SHIELD_LOC` and `valid_locations = MELEE_WEAPON_LOC`.
pub fn dual_wield_coverage(slot_mask: u32, valid_locations: u32) -> Option<u32> {
    (slot_mask == place::SHIELD_LOC && valid_locations & place::MELEE_WEAPON_LOC != 0)
        .then_some(valid_locations | place::SHIELD_LOC)
}

/// The routing §6.20.4 ends on: a slot mask intersecting `CLOTHING_LOC 0x080001FF` goes
/// to `AutoWear`, everything else to `AutoWield` with the slot's side.
pub fn wears_rather_than_wields(slot_mask: u32) -> bool {
    slot_mask & place::CLOTHING_LOC != 0
}

/// `gmPaperDollUI::HandleDropRelease` @0xA4D80 — a slot hit ⇒ `AcceptDragObject`, a hit
/// on the doll's own drag mask ⇒ `AcceptPaperDollDragObject`, anything else ⇒ refuse.
/// A drag carrying `DROPITEM_IS_CONTAINER` is refused before either: **you cannot wear
/// a pack**.
///
/// §6.20.4 (A·R505): the release prints **nothing of its own** — a zero id, an alias
/// drag, a container, a non-slot element and every `AcceptDragObject` refusal are all
/// silent ([`Plan::default`], nothing sent). Every sentence a cell drop can print comes
/// from inside `AutoWear` / `AutoWield`; the one sentence the drop family owns is the
/// FIGURE arm's. Which refusals clear the item's waiting flag (all but the zero-id /
/// alias return) is the caller's ([`paperdoll_release_clears_waiting`]).
pub fn paperdoll_drop(ctx: &Ctx<'_>, drag: DragIcon, element: u32) -> Plan {
    // Steps (3)–(4): a zero id or any alias bit returns; a container takes the clear path.
    if !drag.valid() || drag.is_alias() || drag.is_container() {
        return Plan::default();
    }
    // `AcceptPaperDollDragObject` @0xA4A70 (§6.20.4): the one paperdoll drop with a
    // refusal of its own — an unknown object silently, a coverage outside the wear band
    // with *"You can't put that item there"* — then §3.14.1's gate (at send) and
    // `AutoWear(item, &scratch, quiet = 0)`.
    if element == DOLL_DRAG_MASK {
        let Some(valid) = ctx.model.get(drag.object).map(|n| n.weenie.valid_locations) else {
            return Plan::default();
        };
        // The literal goes out through `SendNotice_DisplayStringInfo` at chat type `0x1A`.
        if valid & place::WEAR_BAND == 0 {
            return refuse(place::refusal::CANT_PUT_THERE);
        }
        return place::auto_wear(ctx, drag.object);
    }
    // Step (5): no slot and not the figure — the clear path, silently.
    let Some(s) = paperdoll_slot(element) else {
        return Plan::default();
    };
    // Step (6), `AcceptDragObject` @0xA3B10, in order. No weenie → false.
    let Some(valid) = ctx.model.get(drag.object).map(|n| n.weenie.valid_locations) else {
        return Plan::default();
    };
    // The dual-wield rewrite, then the coverage test — **silent**: a helmet on the
    // weapon cell sends nothing and says nothing.
    let (coverage, side) = match dual_wield_coverage(s.mask, valid) {
        Some(c) => (c, Side::Left),
        None => (valid, s.side),
    };
    if s.mask & coverage == 0 {
        return Plan::default();
    }
    // No `CPlayerSystem` → false: this client's player system exists whenever a drag can
    // (the inventory model is the session's own), so the arm has no state to test.
    if wears_rather_than_wields(s.mask) {
        // `AutoWear(item, &scratch, quiet = 0)`.
        place::auto_wear(ctx, drag.object)
    } else {
        // `AutoWield(item, side, quiet_gate = 0, allow_swap = 1, allow_sort = 0,
        // prefer_other_side = 0)` — §3.14.5's caller table: the paperdoll drop is the ONE
        // site passing `prefer_other_side = 0`; a drop on a named cell means THAT cell.
        place::auto_wield(ctx, drag.object, side, true, false)
    }
}

/// §6.20.4 step (3) against step (7): of `HandleDropRelease`'s refusals only the zero-id /
/// alias return leaves the item's waiting flag alone; every other one ends in
/// `GetWeenieObject(object)` → `SetWaitingState(0)`.
pub fn paperdoll_release_clears_waiting(drag: DragIcon) -> bool {
    drag.valid() && !drag.is_alias()
}

/// `UIElement_ItemList::AcceptDragObject` @0xE4250 via `HandleDropRelease` @0xE4790
/// (§6.20.3) — the pack's own four literals, printed before any §3.14 resolver runs,
/// then `AttemptToPlaceInContainer`.
///
/// `hovered` is the object in the cell the release landed on, when there is one: the
/// drop goes *into* it when it is a pack (`_itemsCapacity != 0`), otherwise beside it
/// at that cell's index.
pub fn pack_drop(
    ctx: &Ctx<'_>,
    drag: DragIcon,
    list_is_container_list: bool,
    parent_container: u32,
    cell: usize,
    hovered: Option<u32>,
    pending: bool,
) -> Plan {
    // §6.20.3 (A·R510): the zero-id and alias refusals print NOTHING — `HandleDropRelease`
    // has no literal and no sink; *"You can't put that item there"* is the figure's alone.
    if !drag.valid() || drag.is_alias() {
        return Plan::default();
    }
    if drag.object == parent_container && parent_container == ctx.model.player() {
        return refuse(place::refusal::SELF_IN_INVENTORY);
    }
    if drag.is_container() && !list_is_container_list {
        return refuse(place::refusal::CONTAINER_IN_ITEM_LIST);
    }
    // Whether this release goes *into* the hovered pack rather than beside
    // it — §6.20.3's `_itemsCapacity != 0` test, run BEFORE the containers-list
    // refusal below because it is the case that refusal is carved out of.
    //
    // §6.20.2 gives the containers column a drag-accept state of its own,
    // `0x10000046` = "the hovered cell is a pack with room, and the drop will
    // go INSIDE it rather than beside it", and the DAT authors that state on
    // exactly one drag-accept base — 0x1000045E, the one the container
    // column's cell root 0x1000033F uses (`widgets.md` §4.2). A drag carrying
    // `IS_CONTAINER` can never be the subject: §3.14.2's `WillItemFitInContainer`
    // measures a container against the destination's `_containersCapacity`,
    // which is 0 on every side pack, and §6.20.2 says "free ITEM slots". So
    // the state exists for an ITEM dropped onto a pack in the containers
    // column, and the "Cannot place item in container list" refusal below is
    // what is left of that case: an item onto an EMPTY column cell, or onto a
    // column cell that is not a pack at all.
    //
    // This ordering is what board defect 27 was: the cross-check ran first,
    // so the one case the spec gives a state id of its own was refused aloud.
    //
    // …and the subject can only be an ITEM, which is the half board defect 30 was:
    // a pack dropped on a column cell that already held a pack took this branch and
    // became "put pack INTO pack", whose `WillItemFitInContainer` measures the drag
    // against the destination's `_containersCapacity` — 0 on every side pack — so the
    // reorder came back as *"You do not have enough free slots to hold that item"*.
    // The paragraph above already says why: a drag carrying `IS_CONTAINER` can never
    // be the subject of `0x10000046`. With the guard, a pack onto a pack falls through
    // to the ordinary placement below and reorders at that cell like any other drop.
    let into = hovered.filter(|&h| {
        !drag.is_container()
            && h != drag.object
            && ctx
                .model
                .get(h)
                .is_some_and(|n| n.weenie.items_capacity != 0)
    });
    if into.is_none() && !drag.is_container() && list_is_container_list {
        return refuse(place::refusal::ITEM_IN_CONTAINER_LIST);
    }
    if pending {
        return refuse(place::refusal::ALREADY_PLACING);
    }
    // §3.14.4's THIRD entry point: *"a drop straight onto another item's cell: a
    // pack's `UIElement_ItemList::AcceptDragObject` opens with `AttemptMerge(dragged,
    // that_row, quiet = 1)` and falls through to ordinary placement when it refuses —
    // which is why dropping Blunt Arrows onto Arrows silently becomes a move rather
    // than an error."* It is the ONLY path that can produce a partial fill: the
    // §3.14.2 step 5 probe below skips any candidate without room for the whole
    // amount, so without this call a partial stack dropped on a partial stack just
    // moved to that cell (board defect 37). The merge is against the hovered object
    // itself, whatever it is — a pack refuses on `_maxStackSize <= 1` and falls
    // through to the `into` dispatch unchanged.
    //
    // Ordering: §3.14.4 says AcceptDragObject "opens with" it, while `panels.md`
    // §6.20.3 says the four literals above print "before any §3.14 resolver runs".
    // The only case the two readings differ on is a merge attempted while the list
    // already has a pending item, so the §6.20.3 order is taken — it is the sentence
    // that is about ordering.
    if let Some(row) = hovered.filter(|&h| h != drag.object) {
        let merged = place::attempt_merge(ctx, drag.object, row, true);
        if merged.gesture.is_some() {
            return merged;
        }
        // Step 2's lookup — the body's fifth literal (§6.20.3, A·R510): an item, not a
        // container, dropped on a cell whose object `IsContainer` with `_itemsCapacity
        // == 0` ⇒ *"The %s cannot accept items"*, `%s` = that cell's object.
        let full_stop = !drag.is_container()
            && ctx.is_container(row)
            && ctx
                .model
                .get(row)
                .is_some_and(|n| n.weenie.items_capacity == 0);
        if full_stop {
            return place::Plan::refuse_naming(place::refusal::CANNOT_ACCEPT_ITEMS, row);
        }
    }
    // §6.20.3's five arguments, and the `merge` byte is the whole of A·R35. It is a
    // one-byte local in retail's body: **0** by default, set to **1** on exactly one
    // branch — the step-2 redirect above. So an ordinary cell drop reaches the resolver
    // with the auto-merge probe DISARMED (a drop on an empty cell just moves, whole
    // stack or partial alike, which is why splitting a stack three ways and shuffling
    // the pieces leaves three stacks), while a drop that redirects INTO a hovered pack
    // arms it — because that gesture is really a stow. `preferred` is a literal 0 (the
    // pack view never hints), and `placement` is the clamped cell index only when `top`
    // stayed the list's own container.
    //
    // The suppression has to live HERE and not inside the resolver: the four stow paths
    // share that function and pass a literal 1, so a guard in there fixes the drag by
    // breaking **F**. That is the shape of board defect 40, and it is why the client's
    // first two attempts at this kept undoing each other.
    match into {
        Some(pack) => place::attempt_to_place_in_container(ctx, drag.object, pack, 0, true, 0),
        None => place::attempt_to_place_in_container(
            ctx,
            drag.object,
            parent_container,
            0,
            false,
            cell as i32,
        ),
    }
}

/// `AcceptDragObject`'s insert decision (`ui/panels.md` §6.20.8, A·R342, item GS3): after
/// §6.20.3's refusals, the *"Already attempting"* gate and a failed `AttemptMerge`, the list
/// inserts the item's pending cell **only** when the destination is the list's own container
/// (no redirect into a hovered pack) and `IsDragIntoContainerAttemptLegal(item, destination)`
/// passes — before `AttemptToPlaceInContainer` decides, so a later local refusal leaves it.
pub fn pack_drop_inserts_pending(
    ctx: &Ctx<'_>,
    drag: DragIcon,
    list_is_container_list: bool,
    parent_container: u32,
    hovered: Option<u32>,
    pending: bool,
) -> bool {
    if !drag.valid() || drag.is_alias() || pending {
        return false;
    }
    if drag.object == parent_container && parent_container == ctx.model.player() {
        return false;
    }
    if drag.is_container() && !list_is_container_list {
        return false;
    }
    let into = hovered.filter(|&h| {
        !drag.is_container()
            && h != drag.object
            && ctx
                .model
                .get(h)
                .is_some_and(|n| n.weenie.items_capacity != 0)
    });
    if into.is_some() || (!drag.is_container() && list_is_container_list) {
        return false;
    }
    if let Some(row) = hovered.filter(|&h| h != drag.object) {
        if place::attempt_merge(ctx, drag.object, row, true)
            .gesture
            .is_some()
        {
            return false;
        }
    }
    place::is_drag_into_container_legal(ctx, drag.object, parent_container)
}

/// §6.20.2's hover answer for a pack cell — the same rule as the drop, run quietly, so
/// the cursor already says no before the player releases.
pub fn pack_hover(
    ctx: &Ctx<'_>,
    drag: DragIcon,
    list_is_container_list: bool,
    parent_container: u32,
    hovered: Option<u32>,
) -> DragAccept {
    if !drag.valid() || drag.is_alias() {
        return DragAccept::Reject;
    }
    // A CONTAINER list hovering a non-empty cell that is a pack with free item
    // slots paints "into this container" — and it is tested BEFORE the
    // cross-check below, because an item over a pack in the containers column
    // is exactly the case the cross-check would otherwise reject and the case
    // `0x10000046` exists for (see [`pack_drop`] for why the state can only
    // be about an item). The hover half additionally requires the pack to
    // have ROOM, which the drop does not: §6.20.2 says "with free item
    // slots", while a release that does not fit falls through to §3.14.2
    // step 6's destination walk.
    if list_is_container_list && !drag.is_container() {
        if let Some(h) = hovered.filter(|&h| h != drag.object) {
            let is_pack = ctx
                .model
                .get(h)
                .is_some_and(|n| n.weenie.items_capacity != 0);
            if is_pack && place::will_item_fit_in_container(ctx, drag.object, h) {
                return DragAccept::IntoContainer;
            }
        }
    }
    // The engine's own cross-check: a container into an items list, or an item into a
    // containers list, rejects.
    if drag.is_container() != list_is_container_list {
        return DragAccept::Reject;
    }
    if place::is_drag_into_container_legal(ctx, drag.object, parent_container) {
        DragAccept::Accept
    } else {
        DragAccept::Reject
    }
}

/// `gmPaperDollUI::OnItemListDragOver` @0xA4270 (§6.20.4, A·R167) — the hover over one of
/// the 24 slot CELLS, a predicate of its own and NOT the drop's: the slot's own
/// `slot_mask & _valid_locations` test (with [`dual_wield_coverage`]'s rewrite), then
/// `AutoWieldIsLegal(object, quiet = 1)` on **every** cell, clothing cells included —
/// `AutoWearIsLegal` is never asked here. So a cell can say accept for a garment the
/// figure would refuse, and only the drop finds out.
///
/// It returns `true` on every path, so it never falls to §6.20.2's engine fallback; its
/// four early refusals (a zero object, any alias bit, an object with no weenie, no
/// `CPlayerSystem`) paint nothing — [`DragAccept::Neutral`], as §6.20.6's five do. The
/// fourth is the caller's: no player id, no hover at all.
pub fn paperdoll_hover(ctx: &Ctx<'_>, drag: DragIcon, element: u32) -> DragAccept {
    if !drag.valid() || drag.is_alias() {
        return DragAccept::Neutral;
    }
    let Some(valid) = ctx.model.get(drag.object).map(|n| n.weenie.valid_locations) else {
        return DragAccept::Neutral;
    };
    let Some(s) = paperdoll_slot(element) else {
        return DragAccept::Neutral;
    };
    let coverage = dual_wield_coverage(s.mask, valid).unwrap_or(valid);
    if s.mask & coverage == 0 {
        return DragAccept::Reject;
    }
    // `AutoWieldIsLegal` tests the item's OWN `_valid_locations` (§3.14.7), not the
    // rewritten coverage.
    if place::auto_wield_is_legal(ctx, drag.object, valid).is_some() {
        DragAccept::Reject
    } else {
        DragAccept::Accept
    }
}

/// `gmPaperDollUI::HandlePaperDollDragOver` @0xA3A70 (§6.28.7) — the figure's drop badge,
/// three-valued because `AutoWearIsLegal` (`world/inventory.md` §3.14.5d) is: accept on
/// `true`, reject on `false` with the flag clear, and **`None` — no repaint** — when the
/// flag is set (the dragged piece is the one on the doll). A zero object or any alias bit
/// paints nothing either. The plan carries the one sentence a `quiet = 1` call can still
/// print: §3.14.1's, asked with the literal 0.
pub fn paperdoll_figure_hover(
    ctx: &Ctx<'_>,
    drag: DragIcon,
    gate: Result<(), &'static str>,
) -> (Option<DragAccept>, Plan) {
    if !drag.valid() || drag.is_alias() {
        return (None, Plan::default());
    }
    let v = place::auto_wear_is_legal(ctx, drag.object, gate, true);
    let state = match (v.legal, v.already_worn) {
        (true, _) => Some(DragAccept::Accept),
        (false, false) => Some(DragAccept::Reject),
        (false, true) => None,
    };
    (state, v.text)
}

/// §6.20.6's five `DragItemAcceptable` panels — the ones that pair an
/// `OnItemListDragOver` with a `DragItemAcceptable(object, quiet)` predicate, so the
/// hover state and the drop share **one** rule.
///
/// The hover half is the same six lines in all five: a zero object or any
/// `DROPITEM_IS_ALIAS` bit paints nothing, otherwise the predicate decides between
/// accept and reject, and the handler always returns `true` — so **none of these five
/// ever falls through to the engine's fallback**. The refusal *sentences* are printed
/// on the drop only (`quiet = 1` on hover), which is why [`DragItemAcceptable::message`]
/// is separate from the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptPanel {
    /// `VendorSellUI` @0xC20C0.
    VendorSell,
    /// `gmExternalContainerUI` @0xCBB60 — a ground container or a house hook.
    ExternalContainer,
    /// `gmSecureTradeUI` @0xCA6A0.
    SecureTrade,
    /// `gmSalvageUI` @0xCB650.
    Salvage,
    /// `gmSlumlordUI` @0xC85F0.
    Slumlord,
}

/// What one of those five answered: the verdict, and the sentence it prints on a drop
/// (`None` on a silent refusal — two of the five never print at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragItemAcceptable {
    pub accepted: bool,
    pub message: Option<&'static str>,
}

impl DragItemAcceptable {
    fn yes() -> Self {
        DragItemAcceptable {
            accepted: true,
            message: None,
        }
    }
    fn no(message: Option<&'static str>) -> Self {
        DragItemAcceptable {
            accepted: false,
            message,
        }
    }
    /// §6.20.2's hover state: accept `0x10000040` or reject `0x10000041`, never the
    /// engine fallback and never `IntoContainer`.
    pub fn hover(self) -> DragAccept {
        if self.accepted {
            DragAccept::Accept
        } else {
            DragAccept::Reject
        }
    }
}

/// The refusal literals §6.20.6 quotes, verbatim.
pub mod accept_refusal {
    pub const VENDOR_NOT_CARRYING: &str = "You can only sell items you are carrying";
    pub const VENDOR_CANNOT_SELL_HERE: &str = "That item cannot be sold here";
    pub const VENDOR_NO_VALUE: &str = "That item has no value and cannot be sold";
    pub const VENDOR_TOO_CHEAP: &str = "That item is too cheap to sell here";
    pub const VENDOR_TOO_VALUABLE: &str = "That item is too valuable to sell here";
    pub const VENDOR_CANNOT_SELL_THAT_HERE: &str = "You cannot sell that here";
    pub const TRADE_NOT_CARRYING: &str = "You can only trade items you are carrying";
    pub const SALVAGE_NOT_YOURS: &str = "You can only salvage items that you own!";
}

/// Everything the five predicates read that is not the drag itself. Each field maps to
/// one call in §6.20.6's table, and the caller answers it from its own panel state —
/// this module owns no vendor, trade, salvage or slumlord model.
#[derive(Debug, Clone, Copy, Default)]
pub struct AcceptFacts {
    /// `VendorProfile::InqAcceptability`'s non-zero codes: 1 cannot be sold here,
    /// 2 no value, 3 too cheap, 4 too valuable, anything else the generic sentence.
    /// Zero is acceptable.
    pub vendor_acceptability: u32,
    /// `ItemHolder::CheckHookStatus(item, groundObject)`.
    pub hook_ok: bool,
    /// The panel has a list at all (`gmSalvageUI`'s salvage list, `gmSlumlordUI`'s
    /// current item list).
    pub has_list: bool,
    /// The object is already in this panel's own list.
    pub already_listed: bool,
    /// `ACCWeenieObject::GetNumContainedItems(object) == 0`.
    pub is_empty: bool,
    /// `gmSalvageUI::IsItemSuitable` @0xCB040.
    pub salvage_suitable: bool,
    /// `gmSlumlordUI::IsPaymentAllowed`.
    pub payment_allowed: bool,
    /// `gmSlumlordUI::NeedsMore(wcid)` — the rent/purchase schedule still wants it.
    pub needs_more: bool,
}

/// `DragItemAcceptable(object, quiet)` for one of the five panels, **in the order the
/// body tests them** — the order is the whole point, because it decides which sentence
/// a drop that fails two tests prints.
///
/// Two findings A·R17 read out of the binaries are encoded here rather than commented
/// away, because both are the kind a re-implementation "tidies up":
///
/// - **`ExternalContainer` never prints.** It has no string at all: a refused drop into
///   a ground container or onto a house hook is silent, and the only feedback is the
///   red cell the hover already painted.
/// - **`SecureTrade`'s contents test is DEAD CODE.** The body loads
///   `GetNumContainedItems` into AL and immediately clobbers it with `MOV AL,1`, so a
///   container with contents and one without are treated **identically** by the trade
///   panel. Salvage and slumlord use the same call as a real early-accept; trade does
///   not — do not port their shortcut into it.
pub fn drag_item_acceptable(
    panel: AcceptPanel,
    drag: DragIcon,
    owned_by_player: bool,
    facts: AcceptFacts,
) -> DragItemAcceptable {
    // The shared six-line hover preamble: a zero object or any alias bit is out.
    if !drag.valid() || drag.is_alias() {
        return DragItemAcceptable::no(None);
    }
    match panel {
        AcceptPanel::VendorSell => {
            if !owned_by_player {
                return DragItemAcceptable::no(Some(accept_refusal::VENDOR_NOT_CARRYING));
            }
            // "a non-empty container skips the call and is always acceptable".
            if !facts.is_empty {
                return DragItemAcceptable::yes();
            }
            match facts.vendor_acceptability {
                0 => DragItemAcceptable::yes(),
                1 => DragItemAcceptable::no(Some(accept_refusal::VENDOR_CANNOT_SELL_HERE)),
                2 => DragItemAcceptable::no(Some(accept_refusal::VENDOR_NO_VALUE)),
                3 => DragItemAcceptable::no(Some(accept_refusal::VENDOR_TOO_CHEAP)),
                4 => DragItemAcceptable::no(Some(accept_refusal::VENDOR_TOO_VALUABLE)),
                _ => DragItemAcceptable::no(Some(accept_refusal::VENDOR_CANNOT_SELL_THAT_HERE)),
            }
        }
        AcceptPanel::ExternalContainer => {
            // Both tests, and neither says anything.
            if !facts.hook_ok {
                return DragItemAcceptable::no(None);
            }
            DragItemAcceptable::yes()
        }
        AcceptPanel::SecureTrade => {
            if !owned_by_player {
                return DragItemAcceptable::no(Some(accept_refusal::TRADE_NOT_CARRYING));
            }
            if facts.already_listed {
                return DragItemAcceptable::no(None);
            }
            // …and NOT a contents test. The dead `MOV AL,1` is the whole reason this
            // arm ends here instead of consulting `is_empty` the way the next two do.
            DragItemAcceptable::yes()
        }
        AcceptPanel::Salvage => {
            if !owned_by_player {
                return DragItemAcceptable::no(Some(accept_refusal::SALVAGE_NOT_YOURS));
            }
            if !facts.has_list || facts.already_listed {
                return DragItemAcceptable::no(None);
            }
            // A non-empty container is accepted outright — you can drop a full pack on
            // the panel.
            if !facts.is_empty {
                return DragItemAcceptable::yes();
            }
            if !facts.salvage_suitable {
                return DragItemAcceptable::no(None);
            }
            DragItemAcceptable::yes()
        }
        AcceptPanel::Slumlord => {
            if !facts.has_list {
                return DragItemAcceptable::no(None);
            }
            if !owned_by_player {
                return DragItemAcceptable::no(Some(accept_refusal::TRADE_NOT_CARRYING));
            }
            if facts.already_listed || !facts.payment_allowed {
                return DragItemAcceptable::no(None);
            }
            if !facts.is_empty {
                return DragItemAcceptable::yes();
            }
            if !facts.needs_more {
                return DragItemAcceptable::no(None);
            }
            DragItemAcceptable::yes()
        }
    }
}

/// `SpellCastSubMenu::OnItemListDragOver` @0xC5990 — **not** one of the five. It has no
/// predicate, tests neither the object id nor the alias flags, and accepts whenever the
/// drag's **container id** is non-zero. Together with §6.22's finding that the toolbar
/// never files a spell id, that is why the spell "shortcut" is a favourites list rather
/// than a hotbar well.
pub fn spell_submenu_hover(drag: DragIcon) -> DragAccept {
    if drag.container != 0 {
        DragAccept::Accept
    } else {
        DragAccept::Neutral
    }
}

fn refuse(message: &'static str) -> Plan {
    // §6.20.3's own literals (and the figure's), printed by the panel before any
    // resolver runs — each names the item being dragged, each at `0x1A` (A·R510).
    Plan::refuse(message)
}

/// `gmToolbarUI::HandleDropRelease` @0xBE7C0's first branch (§6.20.5): dropping an item
/// on the toolbar's **inventory button** `0x100001B1` stows it — an item the player
/// already owns goes through `PlaceInBackpack`, anything else through
/// `AttemptToPlaceInContainer(item, playerID, 0, 1, 0)`.
pub fn toolbar_inventory_button_drop(ctx: &Ctx<'_>, item: u32) -> Plan {
    if ctx.owned_by_player(item) {
        place::place_in_backpack(ctx, item, false)
    } else {
        place::attempt_to_place_in_container(ctx, item, ctx.model.player(), 0, true, 0)
    }
}

/// A resolved gesture's `ItemAction`, when it has one (the vendor and trade gestures do
/// not — they are the caller's to route).
pub fn item_action(plan: &Plan) -> Option<&ac_proto::items::ItemAction> {
    match plan.gesture.as_ref()? {
        Gesture::Item(a) => Some(a),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slot_table_is_the_24_confirmed_rows_and_the_main_hand_is_a_four_bit_mask() {
        assert_eq!(PAPERDOLL_SLOTS.len(), 24);
        // One element per id, one mask per element.
        let mut ids: Vec<u32> = PAPERDOLL_SLOTS.iter().map(|s| s.element).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 24);
        assert_eq!(paperdoll_slot(0x1000_01DF).unwrap().mask, 0x0350_0000);
        // …and the shirt/pants slots are single bits, not the wear bands an earlier
        // DERIVED join guessed (§6.20.4).
        assert_eq!(paperdoll_slot(0x1000_01E2).unwrap().mask, 0x2);
        assert_eq!(paperdoll_slot(0x1000_01E3).unwrap().mask, 0x40);
    }

    #[test]
    fn the_routing_test_is_clothing_loc() {
        // `CLOTHING_LOC` is 0x080001FF — the clothing band plus the cloak, and it
        // deliberately STOPS below `ARMOR_LOC` (0x7E00). So head/shirt/hand/pants/foot
        // and the cloak WEAR…
        assert!(wears_rather_than_wields(0x1)); // head
        assert!(wears_rather_than_wields(0x2)); // shirt
        assert!(wears_rather_than_wields(0x40)); // pants
        assert!(wears_rather_than_wields(0x0800_0000)); // cloak
                                                        // …and the ARMOUR slots WIELD, one bit at a time, through `AutoWield`'s scan.
        assert!(!wears_rather_than_wields(0x200)); // chest armour
        assert!(!wears_rather_than_wields(0x2000)); // upper leg armour
        assert!(!wears_rather_than_wields(0x0350_0000)); // weapon
        assert!(!wears_rather_than_wields(0x0000_8000)); // neck
        assert!(!wears_rather_than_wields(0x1000_0000)); // sigil
    }

    #[test]
    fn the_off_hand_accepts_a_melee_weapon_and_adds_shield_loc() {
        assert_eq!(
            dual_wield_coverage(place::SHIELD_LOC, place::MELEE_WEAPON_LOC),
            Some(place::MELEE_WEAPON_LOC | place::SHIELD_LOC)
        );
        // A real shield is not the special case.
        assert_eq!(
            dual_wield_coverage(place::SHIELD_LOC, place::SHIELD_LOC),
            None
        );
        // Nor is a melee weapon on the main-hand slot.
        assert_eq!(
            dual_wield_coverage(0x0350_0000, place::MELEE_WEAPON_LOC),
            None
        );
    }

    fn icon(object: u32) -> DragIcon {
        DragIcon {
            object,
            container: 0,
            flags: 0,
        }
    }

    #[test]
    fn the_two_silent_panels_refuse_without_a_sentence() {
        // §6.20.6: `gmExternalContainerUI` has no string at all — a refused drop into
        // a ground container or onto a house hook is silent.
        let hook_fails = AcceptFacts {
            hook_ok: false,
            ..AcceptFacts::default()
        };
        let r = drag_item_acceptable(AcceptPanel::ExternalContainer, icon(1), true, hook_fails);
        assert!(!r.accepted);
        assert_eq!(r.message, None);
        assert_eq!(r.hover(), DragAccept::Reject);
        // …and it accepts an unowned object: it never tests ownership.
        let ok = AcceptFacts {
            hook_ok: true,
            ..AcceptFacts::default()
        };
        assert!(drag_item_acceptable(AcceptPanel::ExternalContainer, icon(1), false, ok).accepted);
    }

    #[test]
    fn the_trade_panel_treats_a_full_and_an_empty_container_identically() {
        // The dead-code finding: `gmSecureTradeUI`'s `GetNumContainedItems` result is
        // clobbered by `MOV AL,1`, so contents cannot change its answer — unlike
        // salvage and slumlord, which use the same call as a real early-accept.
        for is_empty in [true, false] {
            let f = AcceptFacts {
                is_empty,
                ..AcceptFacts::default()
            };
            assert!(drag_item_acceptable(AcceptPanel::SecureTrade, icon(1), true, f).accepted);
        }
        // Salvage DOES read it: an empty, unsuitable item is refused, while a
        // non-empty container is accepted outright before the suitability test runs.
        let base = AcceptFacts {
            has_list: true,
            salvage_suitable: false,
            ..AcceptFacts::default()
        };
        assert!(
            !drag_item_acceptable(
                AcceptPanel::Salvage,
                icon(1),
                true,
                AcceptFacts {
                    is_empty: true,
                    ..base
                }
            )
            .accepted
        );
        assert!(
            drag_item_acceptable(
                AcceptPanel::Salvage,
                icon(1),
                true,
                AcceptFacts {
                    is_empty: false,
                    ..base
                }
            )
            .accepted
        );
    }

    #[test]
    fn each_panel_tests_in_its_own_stated_order() {
        // Vendor: ownership FIRST, so an unowned item that is also unsellable prints
        // the carrying sentence, not the acceptability one.
        let unsellable = AcceptFacts {
            vendor_acceptability: 4,
            is_empty: true,
            ..AcceptFacts::default()
        };
        assert_eq!(
            drag_item_acceptable(AcceptPanel::VendorSell, icon(1), false, unsellable).message,
            Some(accept_refusal::VENDOR_NOT_CARRYING)
        );
        assert_eq!(
            drag_item_acceptable(AcceptPanel::VendorSell, icon(1), true, unsellable).message,
            Some(accept_refusal::VENDOR_TOO_VALUABLE)
        );
        // Slumlord: the LIST test comes before ownership, so no list is a silent
        // refusal even for someone else's item — the opposite order from salvage.
        let no_list = AcceptFacts::default();
        assert_eq!(
            drag_item_acceptable(AcceptPanel::Slumlord, icon(1), false, no_list).message,
            None
        );
        assert_eq!(
            drag_item_acceptable(AcceptPanel::Salvage, icon(1), false, no_list).message,
            Some(accept_refusal::SALVAGE_NOT_YOURS)
        );
    }

    #[test]
    fn all_five_refuse_an_alias_and_a_zero_object_before_anything_else() {
        let good = AcceptFacts {
            hook_ok: true,
            has_list: true,
            salvage_suitable: true,
            payment_allowed: true,
            needs_more: true,
            ..AcceptFacts::default()
        };
        for p in [
            AcceptPanel::VendorSell,
            AcceptPanel::ExternalContainer,
            AcceptPanel::SecureTrade,
            AcceptPanel::Salvage,
            AcceptPanel::Slumlord,
        ] {
            let alias = DragIcon {
                object: 0x5001,
                container: 0,
                flags: flags::IS_SHORTCUT,
            };
            assert!(
                !drag_item_acceptable(p, alias, true, good).accepted,
                "{p:?}"
            );
            assert!(
                !drag_item_acceptable(p, icon(0), true, good).accepted,
                "{p:?}"
            );
        }
    }

    #[test]
    fn the_spell_submenu_is_not_one_of_the_five() {
        // No predicate, no alias test, no object test: it paints accept whenever the
        // drag's container id is non-zero.
        let alias_in_a_container = DragIcon {
            object: 0,
            container: 0x8001,
            flags: flags::IS_SHORTCUT,
        };
        assert_eq!(
            spell_submenu_hover(alias_in_a_container),
            DragAccept::Accept
        );
        assert_eq!(spell_submenu_hover(icon(0x5001)), DragAccept::Neutral);
    }

    #[test]
    fn every_real_target_refuses_an_alias_drag() {
        for f in [flags::IS_VENDOR, flags::IS_SHORTCUT, flags::IS_SALVAGE] {
            let d = DragIcon {
                object: 0x5001,
                container: 0,
                flags: f,
            };
            assert!(d.is_alias(), "flag {f:#x} is in the alias union");
        }
        assert_eq!(
            flags::IS_ALIAS,
            flags::IS_VENDOR | flags::IS_SHORTCUT | flags::IS_SALVAGE
        );
        // A pack is NOT an alias — it is a real object being dragged.
        assert!(!DragIcon {
            object: 0x5001,
            container: 0,
            flags: flags::IS_CONTAINER
        }
        .is_alias());
    }
}

#[cfg(test)]
mod figure_badge_tests {
    use super::*;
    use ac_inventory::{Dispatch, InventoryModel};
    use ac_proto::objects::{ObjectCreate, ObjectMessage, PublicWeenieDesc};
    use ac_types::ObjectId;

    const ME: u32 = 0x5000_0001;
    const SHIRT: u32 = 0x8000_0010;
    const PLATE: u32 = 0x8000_0011;
    const SHIRT2: u32 = 0x8000_0012;
    const SWORD2H: u32 = 0x8000_0013;
    const SHIELD: u32 = 0x8000_0014;

    /// `world/inventory.md` §3.14.5d's worked triple, plus its two-hander row: a shirt
    /// worn (`SHIRT_LOC 0x2`, `_priority 0x78`) and a shield worn, so the rebuild leaves
    /// `inventoryMask = 0x200002` and `clothingPriorityMask = 0x78`.
    fn model() -> InventoryModel {
        let mut model = InventoryModel::new(ME);
        let create = |m: &mut InventoryModel, id: u32, f: &dyn Fn(&mut PublicWeenieDesc)| {
            let mut weenie = PublicWeenieDesc {
                name: ac_proto::wire::PString::new("x"),
                wcid: 1,
                container_id: Some(ME),
                ..Default::default()
            };
            f(&mut weenie);
            let d = m.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(id),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie,
            })));
            assert!(matches!(d, Dispatch::Processed { .. }), "{d:?}");
        };
        create(&mut model, ME, &|w| {
            w.container_id = None;
            w.items_capacity = Some(102);
            w.containers_capacity = Some(7);
        });
        let worn = |loc: u32, prio: u32| {
            move |w: &mut PublicWeenieDesc| {
                w.container_id = None;
                w.wielder_id = Some(ME);
                w.location = Some(loc);
                w.valid_locations = Some(loc);
                w.priority = Some(prio);
            }
        };
        create(&mut model, SHIRT, &worn(0x2, 0x78));
        create(&mut model, SHIELD, &worn(0x0020_0000, 0));
        create(&mut model, PLATE, &|w| {
            w.valid_locations = Some(0x200);
            w.priority = Some(0x400);
        });
        create(&mut model, SHIRT2, &|w| {
            w.valid_locations = Some(0x2);
            w.priority = Some(0x78);
        });
        create(&mut model, SWORD2H, &|w| {
            w.valid_locations = Some(0x0200_0000)
        });
        model.handle_player_placements([SHIELD, SHIRT]);
        model
    }

    fn with_ctx<T>(model: &InventoryModel, f: impl FnOnce(&Ctx<'_>) -> T) -> T {
        let item_type = |_: u32| 0u32;
        let trade_state = |_: u32| 0u32;
        let hook = |_: u32| place::Hook::default();
        let same_kind = |_: u32, _: u32| false;
        let ctx = Ctx {
            model,
            facts: place::Facts {
                item_type: &item_type,
                trade_state: &trade_state,
                hook: &hook,
                same_kind: &same_kind,
            },
            open_container: ME,
            ground_object: 0,
            main_pack_preferred: false,
            drag_on_player_opens_trade: false,
            on_ground: true,
            combat_mode: place::NONCOMBAT_COMBAT_MODE,
            split: place::Split::default(),
        };
        f(&ctx)
    }

    fn icon(object: u32) -> DragIcon {
        DragIcon {
            object,
            container: ME,
            flags: 0,
        }
    }

    /// §3.14.5d's worked table through the production drag-over function: accept,
    /// reject, NO repaint, and a silent reject for a weapon — and the quiet call prints
    /// nothing on any of them.
    #[test]
    fn the_badge_is_three_valued_on_the_worked_triple() {
        let model = model();
        with_ctx(&model, |ctx| {
            assert_eq!(
                ctx.clothing_priority_mask(),
                0x78,
                "the shield adds nothing"
            );
            for (item, want) in [
                (PLATE, Some(DragAccept::Accept)),
                (SHIRT2, Some(DragAccept::Reject)),
                (SHIRT, None),
                (SWORD2H, Some(DragAccept::Reject)),
            ] {
                let (state, text) = paperdoll_figure_hover(ctx, icon(item), Ok(()));
                assert_eq!(state, want, "{item:#x}");
                assert_eq!(text.message, None, "quiet = 1 prints nothing: {item:#x}");
            }
        });
    }

    /// §3.14.5d step 1 is asked with the literal 0: the serialiser's sentence survives
    /// `quiet = 1`, and the badge says reject.
    #[test]
    fn the_serialiser_speaks_through_the_quiet_hover() {
        let model = model();
        with_ctx(&model, |ctx| {
            let (state, text) =
                paperdoll_figure_hover(ctx, icon(PLATE), Err(place::refusal::ONE_AT_A_TIME));
            assert_eq!(state, Some(DragAccept::Reject));
            assert_eq!(text.message, Some(place::refusal::ONE_AT_A_TIME));
        });
    }

    /// §6.20.4: the figure's drop — the unquiet `AutoWear` names the blocker for a second
    /// shirt, says "already being worn" for the worn one, and a weapon gets
    /// `AcceptPaperDollDragObject`'s own sentence.
    #[test]
    fn the_figure_drop_prints_the_unquiet_sentences() {
        let model = model();
        with_ctx(&model, |ctx| {
            let p = paperdoll_drop(ctx, icon(SHIRT2), DOLL_DRAG_MASK);
            assert_eq!(p.message, Some(place::refusal::MUST_REMOVE));
            assert_eq!(p.subject, Some(SHIRT));
            let p = paperdoll_drop(ctx, icon(SHIRT), DOLL_DRAG_MASK);
            assert_eq!(p.message, Some(place::refusal::ALREADY_WORN));
            assert_eq!(p.subject, Some(SHIRT));
            let p = paperdoll_drop(ctx, icon(SWORD2H), DOLL_DRAG_MASK);
            assert_eq!(p.message, Some(place::refusal::CANT_PUT_THERE));
            let p = paperdoll_drop(ctx, icon(PLATE), DOLL_DRAG_MASK);
            assert!(p.gesture.is_some() && p.message.is_none(), "{p:?}");
        });
    }
}

#[cfg(test)]
mod into_container_tests {
    use super::*;
    use ac_inventory::{Dispatch, InventoryModel};
    use ac_proto::items::ItemAction;
    use ac_proto::objects::{ObjectCreate, ObjectMessage, PublicWeenieDesc};
    use ac_types::ObjectId;

    const ME: u32 = 0x5000_0001;
    /// A side pack in the player's `_containersList`, 24 item slots (retail's
    /// "Can hold up to 24 items" pack).
    const PACK: u32 = 0x8000_0001;
    /// A loose item in the main pack — the thing being dragged.
    const ITEM: u32 = 0x8000_0002;
    /// A second loose item, so the column can be hovered over a NON-pack too.
    const OTHER: u32 = 0x8000_0003;

    fn model() -> InventoryModel {
        let mut model = InventoryModel::new(ME);
        let create = |m: &mut InventoryModel, id: u32, f: &dyn Fn(&mut PublicWeenieDesc)| {
            let mut weenie = PublicWeenieDesc {
                name: ac_proto::wire::PString::new("x"),
                wcid: 1,
                container_id: Some(ME),
                ..Default::default()
            };
            f(&mut weenie);
            let d = m.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(id),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie,
            })));
            assert!(matches!(d, Dispatch::Processed { .. }), "{d:?}");
        };
        create(&mut model, ME, &|w| {
            w.container_id = None;
            w.items_capacity = Some(102);
            w.containers_capacity = Some(7);
        });
        // A real side pack is `BF_OPENABLE` (§3.14.2 step 3 refuses "The %s
        // is locked" otherwise) and holds 24 items.
        create(&mut model, PACK, &|w| {
            w.items_capacity = Some(24);
            w.bitfield = place::bf::OPENABLE;
        });
        create(&mut model, ITEM, &|_| {});
        create(&mut model, OTHER, &|_| {});
        model
    }

    fn with_ctx<T>(model: &InventoryModel, f: impl FnOnce(&Ctx<'_>) -> T) -> T {
        let item_type = |_: u32| 0u32;
        let trade_state = |_: u32| 0u32;
        let hook = |_: u32| place::Hook::default();
        let same_kind = |_: u32, _: u32| false;
        let ctx = Ctx {
            model,
            facts: place::Facts {
                item_type: &item_type,
                trade_state: &trade_state,
                hook: &hook,
                same_kind: &same_kind,
            },
            open_container: ME,
            ground_object: 0,
            main_pack_preferred: false,
            drag_on_player_opens_trade: false,
            on_ground: true,
            combat_mode: place::NONCOMBAT_COMBAT_MODE,
            split: place::Split::default(),
        };
        f(&ctx)
    }

    fn icon(object: u32, container: bool) -> DragIcon {
        DragIcon {
            object,
            container: ME,
            flags: if container { flags::IS_CONTAINER } else { 0 },
        }
    }

    /// Board defect 27 / §6.20.2: an item dragged over a PACK cell in the
    /// side-pack column paints `0x10000046` — "into this container" — and the
    /// release puts it inside that pack instead of refusing.
    #[test]
    fn an_item_over_a_pack_in_the_column_goes_into_it() {
        let model = model();
        with_ctx(&model, |ctx| {
            assert_eq!(
                pack_hover(ctx, icon(ITEM, false), true, ME, Some(PACK)),
                DragAccept::IntoContainer
            );
            assert_eq!(DragAccept::IntoContainer.state_id(), 0x1000_0046);
            let plan = pack_drop(ctx, icon(ITEM, false), true, ME, 0, Some(PACK), false);
            assert_eq!(plan.message, None, "no refusal is printed");
            assert!(
                matches!(
                    item_action(&plan),
                    Some(ItemAction::PutItemInContainer { item, container, placement })
                        if item.0 == ITEM && container.0 == PACK && *placement == 0
                ),
                "{plan:?}"
            );
        });
    }

    /// …and the refusal it is carved out of is still alive: the column's
    /// EMPTY cells, and any cell that is not a pack, still say so (§6.20.3).
    #[test]
    fn the_containers_list_refusal_survives_for_every_other_cell() {
        let model = model();
        with_ctx(&model, |ctx| {
            // An empty column cell — nothing hovered.
            let plan = pack_drop(ctx, icon(ITEM, false), true, ME, 3, None, false);
            assert_eq!(plan.message, Some(place::refusal::ITEM_IN_CONTAINER_LIST));
            assert!(plan.gesture.is_none());
            assert_eq!(
                pack_hover(ctx, icon(ITEM, false), true, ME, None),
                DragAccept::Reject
            );
            // A cell holding something with no item capacity is not a pack.
            let plan = pack_drop(ctx, icon(ITEM, false), true, ME, 1, Some(OTHER), false);
            assert_eq!(plan.message, Some(place::refusal::ITEM_IN_CONTAINER_LIST));
            assert_eq!(
                pack_hover(ctx, icon(ITEM, false), true, ME, Some(OTHER)),
                DragAccept::Reject
            );
            // And the mirror refusal — a PACK dropped into the items grid —
            // is untouched by the re-ordering.
            let plan = pack_drop(ctx, icon(PACK, true), false, ME, 0, None, false);
            assert_eq!(plan.message, Some(place::refusal::CONTAINER_IN_ITEM_LIST));
        });
    }

    /// The hover's extra clause: §6.20.2 wants the pack to have ROOM ("free
    /// item slots"), so a FULL pack paints reject even though the release
    /// would still resolve through §3.14.2's destination walk.
    #[test]
    fn a_full_pack_does_not_paint_into_this_container() {
        let mut model = model();
        // Fill the 24-slot pack.
        for i in 0..24u32 {
            let d = model.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(0x9000_0000 + i),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie: PublicWeenieDesc {
                    name: ac_proto::wire::PString::new("x"),
                    wcid: 1,
                    container_id: Some(PACK),
                    ..Default::default()
                },
            })));
            assert!(matches!(d, Dispatch::Processed { .. }), "{d:?}");
        }
        with_ctx(&model, |ctx| {
            assert_eq!(
                pack_hover(ctx, icon(ITEM, false), true, ME, Some(PACK)),
                DragAccept::Reject
            );
        });
    }

    /// A·R35 / §6.20.3's `merge` byte, and the three things tested in retail.
    /// This is the CALL-SITE half of board defect 40: the resolver is gated on nothing
    /// but the argument (§3.14.4a), so the whole law lives here.
    #[test]
    fn the_pack_drop_arms_the_probe_only_when_it_redirects_into_a_pack() {
        // Two compatible stacks of the same wcid, plus the side pack from `model()`.
        const A: u32 = 0x8000_0010;
        const B: u32 = 0x8000_0011;
        // A third compatible stack, this one INSIDE the side pack — the probe's walk is
        // rooted at `top`, and the redirect makes `top` the pack (§3.14.4a), so only a
        // candidate in there can prove the probe ran.
        const C: u32 = 0x8000_0012;
        let mut model = model();
        for (id, size, home) in [(A, 90u16, ME), (B, 10u16, ME), (C, 10u16, PACK)] {
            let d = model.apply(&ObjectMessage::ObjectCreate(Box::new(ObjectCreate {
                gid: ObjectId(id),
                obj_desc: Default::default(),
                physics: Default::default(),
                weenie: PublicWeenieDesc {
                    name: ac_proto::wire::PString::new("x"),
                    wcid: 7,
                    container_id: Some(home),
                    stack_size: Some(size),
                    max_stack_size: Some(100),
                    ..Default::default()
                },
            })));
            assert!(matches!(d, Dispatch::Processed { .. }), "{d:?}");
        }
        let item_type = |_: u32| 0u32;
        let trade_state = |_: u32| 0u32;
        let hook = |_: u32| place::Hook::default();
        // §3.14.4's kind comparison is `_wcid`; only A and B share one.
        let same_kind =
            |a: u32, b: u32| matches!((a, b), (A, B) | (B, A) | (A, C) | (C, A) | (B, C) | (C, B));
        let mk = |split: place::Split| place::Ctx {
            model: &model,
            facts: place::Facts {
                item_type: &item_type,
                trade_state: &trade_state,
                hook: &hook,
                same_kind: &same_kind,
            },
            open_container: ME,
            ground_object: 0,
            main_pack_preferred: false,
            drag_on_player_opens_trade: false,
            on_ground: true,
            combat_mode: place::NONCOMBAT_COMBAT_MODE,
            split,
        };

        // 1. A drop on an EMPTY cell just MOVES — the probe never runs, so the 90-unit
        //    stack does not find B and consolidate.
        let ctx = mk(place::Split::default());
        let plan = pack_drop(&ctx, icon(A, false), false, ME, 5, None, false);
        assert!(
            matches!(
                item_action(&plan),
                Some(ItemAction::PutItemInContainer { placement: 5, .. })
            ),
            "{plan:?}"
        );

        // …and a PARTIAL is the same law, which is what makes three splits stay three.
        let ctx = mk(place::Split {
            object: Some(A),
            size: 10,
            max: 90,
        });
        let plan = pack_drop(&ctx, icon(A, false), false, ME, 5, None, false);
        assert!(
            matches!(
                item_action(&plan),
                Some(ItemAction::StackableSplitToContainer {
                    placement: 5,
                    amount: 10,
                    ..
                })
            ),
            "{plan:?}"
        );

        // 2. A drop on an OCCUPIED compatible stack merges through the CLAMP — B has
        //    90 units of headroom, so the 90-unit source empties into it.
        let ctx = mk(place::Split::default());
        let plan = pack_drop(&ctx, icon(A, false), false, ME, 2, Some(B), false);
        assert!(
            matches!(
                item_action(&plan),
                Some(ItemAction::StackableMerge { amount: 90, .. })
            ),
            "{plan:?}"
        );

        // 3. A drop that redirects INTO a hovered pack is really a stow, so it DOES arm
        //    the probe: the resolver is called with `top` = the pack and `merge = 1`,
        //    and the walk finds C inside it rather than filing A in a free cell.
        let plan = pack_drop(&ctx, icon(A, false), false, ME, 2, Some(PACK), false);
        assert!(
            matches!(
                item_action(&plan),
                Some(ItemAction::StackableMerge { merge_to, .. }) if merge_to.0 == C
            ),
            "{plan:?}"
        );
    }
}

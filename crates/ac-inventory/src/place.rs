//! The move / drop matrix — `specs/world/inventory.md` §3.14.
//!
//! Everything between the player's drag and the `CM_Inventory` sender: the six
//! resolvers, the two legality predicates, the refusal vocabulary the client prints
//! itself, destination resolution, the whole-vs-partial split, and the four gestures
//! that hide inside `AttemptPlaceIn3D`.
//!
//! ## What this module is for
//!
//! `net/messages-outbound.md` §3.8 is the *last* step of a gesture. A client that owns
//! only that layer can send correct bytes for the wrong gesture — dropping a sword on
//! a vendor sends `0x001B DropItem` instead of the sell band, dropping a stack on a
//! matching stack sends a put instead of a merge, and a drop into a full pack is sent
//! at all rather than refused locally. §3.14 is the layer that decides which of those
//! it is, and this is that layer.
//!
//! ## The three things it is easy to get wrong
//!
//! - **The merge-and-fit walk runs BEFORE a slot is picked.** `AttemptToPlaceInContainer`
//!   probes for a stack to merge into first, and only then resolves a destination
//!   (preferred hint → top → the first side pack that fits). A client that picks the
//!   dropped-on slot and sends is sending a gesture retail would not have.
//! - **Wear and wield send the same opcode with different values.** `AutoWear` sends
//!   the item's *entire* `_valid_locations`; `AutoWield` sends **one** slot bit (with
//!   two named exceptions). 1,549 of 53,648 captured `0x001A`s carry a multi-bit
//!   location, and every one is a subset of the wear band — a decoder that treats
//!   `location` as "the slot the player clicked" is wrong for all of them.
//! - **Burden is never checked here** (§3.14.8). Both encumbrance refusals in the
//!   binary are the *server's* answer being rendered. A client that gates a move on the
//!   load is sending less traffic than retail and refusing moves retail allows.
//!
//! ## The one thing this module cannot do
//!
//! `BF_STUCK` and `BF_OPENABLE`'s **bit values** are not in `specs/`
//! (`world/inventory.md` §3.14.2 names the flags; no spec states which bits they are —
//! only `BF_VENDOR 0x200`, `BF_REQUIRES_PACKSLOT 0x800000`, `BF_RETAINED 0x1000000` and
//! `BF_INCLUDES_SECOND_HEADER 0x4000000` are given). Rather than guess a bit, the two
//! predicates that need them answer **"cannot judge"** and the resolver then lets the
//! *server* judge — which is §3.14.8's own posture for everything the client does not
//! check. See [`Flags`]; recorded in `client/BACKLOG.md` as an RE gap.

use ac_proto::items::ItemAction;
use ac_types::ObjectId;

use crate::model::InventoryModel;
use crate::object::ObjectNode;

/// The refusal vocabulary — every literal §3.14 / `ui/panels.md` §6.20 quotes, in one
/// place so a caller prints retail's sentence and not a paraphrase.
pub mod refusal {
    /// §3.14.1 — the hard serialiser, printed when the gate refuses non-quietly.
    pub const ONE_AT_A_TIME: &str = "You can only move or use one item at a time";
    /// §3.8.10's second refusal (`net/messages-outbound.md`): `attackInProgress` is set.
    pub const WHILE_ATTACKING: &str = "You cannot move or use an item while attacking";
    /// §3.14.3 step 3.
    pub const MUST_PICK_UP: &str = "You must first pick up the %s";
    /// §3.14.3 step 4.
    pub const TRADING_CANNOT_DROP: &str = "You are trading the %s, it cannot be dropped";
    /// §3.14.3 step 5.2 — a partial stack cannot be sold.
    pub const SPLIT_BEFORE_SELLING: &str = "You must split the stack before selling it.";
    /// §3.14.3 step 5.5.
    pub const IS_LOCKED: &str = "The %s is locked";
    /// §3.14.3 step 5.5.
    pub const MUST_OPEN_FIRST: &str = "You must open the %s first";
    /// §3.14.3 step 5.6.
    pub const CANNOT_GIVE: &str = "Cannot give %s to %s";
    /// §3.14.3 step 6.
    pub const NOT_IN_MID_AIR: &str = "You cannot do that in mid air";
    /// §3.14.3 step 6 — re-dropping something already lying in the world.
    pub const MOVE_CANCELLED: &str = "Move cancelled";
    /// §3.14.2 step 6 — nothing the walk tried had room: the "full" refusal, four forms
    /// (§3.14.1a), `%s` = `top`'s name. `top` `IsPlayer` → the first two (a container
    /// item / anything else); any other `top` → the last two. (*"You do not have enough
    /// free slots to hold that item."* is in neither binary.)
    pub const FULL_PLAYER_CONTAINERS: &str = "%s can carry no more containers!";
    pub const FULL_PLAYER: &str = "%s is completely full!";
    pub const FULL_CONTAINERS: &str = "The %s can fit no more containers!";
    pub const FULL: &str = "The %s is completely full!";
    /// §3.14.2 step 2 — `AttemptToPlaceInContainer_IsItemLegal`'s six, in its order.
    pub const ITEM_NOT_VALID: &str = "That item is not valid!";
    pub const SELF_IN_CONTAINER: &str = "You cannot place yourself within a container!";
    pub const NO_CREATURES: &str = "You cannot pick up creatures!";
    pub const CANNOT_BE_PICKED_UP: &str = "The %s cannot be picked up!";
    pub const WIELDED_BY_OTHER: &str = "The %s is being wielded by someone else!";
    pub const PACK_CANT_BE_PICKED_UP: &str = "The %s can't be picked up!";
    /// §3.14.2 step 3 — `AttemptToPlaceInContainer_IsContainerLegal`'s, in its order
    /// ([`IS_LOCKED`] is the third; `%s` = the destination).
    pub const DEST_NOT_VALID: &str = "The destination container is not valid!";
    pub const WITHIN_ITSELF: &str = "You cannot place an object within itself!";
    pub const BEING_TRADED: &str = "The %s is being traded";
    pub const HOOK_REFUSED: &str = "That item cannot be placed on the hook.";
    /// [`HOOK_REFUSED`] with *" You must own the house to manipulate the hook."*
    /// appended — `CheckHookStatus` set the owner flag.
    pub const HOOK_REFUSED_UNOWNED: &str =
        "That item cannot be placed on the hook. You must own the house to manipulate the hook.";
    /// §3.14.4's three merge refusals.
    pub const MERGE_DIFFERENT_TYPES: &str = "You cannot merge different types of items.";
    pub const MERGE_DEST_FULL: &str = "The destination stack is already full.";
    pub const MERGE_WHILE_TRADING: &str = "You cannot merge items while they are being traded.";
    /// §3.14.5 — `AutoWearIsLegal`'s two sentences.
    pub const ALREADY_WORN: &str = "The %s is already being worn";
    pub const MUST_REMOVE: &str = "You must remove your %s to wear that";
    /// §6.20.4 — a drop on the bare doll whose coverage misses the wear band.
    pub const CANT_PUT_THERE: &str = "You can't put that item there";
    /// §6.20.3's four literals, printed by the pack before any resolver runs.
    pub const SELF_IN_INVENTORY: &str = "You cannot place yourself in your inventory!";
    pub const CONTAINER_IN_ITEM_LIST: &str = "Cannot place container in item list";
    pub const ITEM_IN_CONTAINER_LIST: &str = "Cannot place item in container list";
    pub const ALREADY_PLACING: &str = "Already attempting to place %s here";
    /// §6.20.3's fifth (A·R510): an item dropped on a hovered cell whose object
    /// `IsContainer` with `_itemsCapacity == 0`; `%s` = that cell's object.
    pub const CANNOT_ACCEPT_ITEMS: &str = "The %s cannot accept items";
    /// §6.20.5 — `CreateShortcutToItem` with no explicit well and none free.
    pub const NO_FREE_SHORTCUT: &str = "There are no free shortcut slots";
    /// §3.14.7's `AutoWieldIsLegal` — the three LOCAL refusals that run before the
    /// slot scan. All three name the **other** item in the sentence except the last,
    /// which names the item itself; [`Plan::subject`] carries which.
    pub const AMMO_INCOMPATIBLE: &str = "Cannot be used with %s";
    pub const SHIELD_WITH_WEAPON: &str = "A shield may not be worn with the %s";
    pub const CANNOT_HOLD_IN_COMBAT: &str = "Cannot hold %s while in combat";
    /// §3.14.5b's ammo arm (A·R80) — the ONE sentence whose `%s` is the item's
    /// **plural** name ([`super::Plan::subject_plural`]), printed when the ammo slot
    /// already holds the same `_wcid` and the merge could not take the stack.
    pub const CANNOT_WIELD_MORE: &str = "You cannot wield more %s";
    /// §3.14.1a — the unblock cascade's own line, `%s` = the blocker: printed when the
    /// stow is accepted; refused, the second form (the blocker's name twice) prints after
    /// whatever the refusing resolver printed itself.
    pub const MOVING_TO_BACKPACK: &str = "Moving %s to your backpack";
    pub const MOVING_CANNOT_UNWIELD: &str = "Moving %s to your backpack - cannot unwield the %s";
    /// §3.14.1a — `AutoWield`'s occupied-slot lines, one per slot of §3.14.5's scan (the
    /// wrist / ring pair one each). Unless `allow_swap`, each occupied slot prints its own.
    pub const WEARING_NECK: &str = "You're already wearing jewelry on your neck.";
    pub const WEARING_TRINKET: &str = "You're already wearing a trinket.";
    pub const WEARING_CLOAK: &str = "You're already wearing a cloak.";
    pub const WEARING_HELM: &str = "You're already wearing a helm.";
    pub const WEARING_CHEST: &str = "You're already wearing chest armor.";
    pub const WEARING_ABDOMEN: &str = "You're already wearing abdomen armor.";
    pub const WEARING_UPPER_ARM: &str = "You're already wearing upper arm armor.";
    pub const WEARING_LOWER_ARM: &str = "You're already wearing lower arm armor.";
    pub const WEARING_HAND: &str = "You're already wearing hand armor.";
    pub const WEARING_UPPER_LEG: &str = "You're already wearing upper leg armor.";
    pub const WEARING_LOWER_LEG: &str = "You're already wearing lower leg armor.";
    pub const WEARING_FOOT: &str = "You're already wearing foot armor.";
    pub const WEARING_WRISTS: &str = "You're already wearing jewelry on both wrists.";
    pub const WEARING_HANDS: &str = "You're already wearing jewelry on both hands.";
    /// §3.14.1a 'When `AutoWield`'s own lines fire' (A·R511) — the three sigil slots'
    /// occupied lines: `SIGIL_ONE_LOC` → Lyr, `SIGIL_TWO_LOC` → Kor, `SIGIL_THREE_LOC` → Tem.
    pub const AETHERIA_LYR: &str = "You're already using aetheria of Lyr.";
    pub const AETHERIA_KOR: &str = "You're already using aetheria of Kor.";
    pub const AETHERIA_TEM: &str = "You're already using aetheria of Tem.";
    /// The clothing tail's shirt+pants collision — gated by neither `quiet_gate` nor
    /// `allow_swap`, and it sets no blocker.
    pub const MUST_UNWIELD_SHIRT_PANTS: &str =
        "You must unwield your shirt and pants to wield that.";
    /// `AutoWield`'s own test (no `!`, unlike [`WIELDED_BY_OTHER`]): `_wielderID` non-zero
    /// and not the player; silenced only by `quiet_gate`.
    pub const WIELDED_BY_SOMEONE_ELSE: &str = "The %s is being wielded by someone else";

    /// The chat type `ECM_UI::SendNotice_DisplayStringInfo` is pushed with — for EVERY
    /// sentence above (`world/inventory.md` §3.14.1a, A·R510: one sink, one type, every
    /// call after `push 0x1A`). [`super::Plan::chat_type`] carries it (`chat.md` §4's
    /// error colour).
    pub const STRING_INFO_TYPE: u32 = 0x1A;
}

/// `PublicWeenieDesc::BitfieldIndex` — §3.14.10's whole table (A·R18), so nothing
/// downstream has to guess a bit. The names are the 11.4186 PDB's own.
///
/// Five of these are read here: `BF_OPENABLE` and `BF_STUCK` by §3.14.2's two legality
/// predicates, `BF_VENDOR` by §3.14.3 step 5.2, and `BF_REQUIRES_PACKSLOT` /
/// `BF_WIELD_ON_USE` / `BF_WIELD_LEFT` by §3.15's use classification. The rest are
/// here because the table is the table: a re-implementation that keeps half of it
/// invites the next reader to invent the other half.
pub mod bf {
    pub const OPENABLE: u32 = 0x0000_0001;
    pub const INSCRIBABLE: u32 = 0x0000_0002;
    pub const STUCK: u32 = 0x0000_0004;
    pub const PLAYER: u32 = 0x0000_0008;
    pub const ATTACKABLE: u32 = 0x0000_0010;
    pub const PLAYER_KILLER: u32 = 0x0000_0020;
    pub const HIDDEN_ADMIN: u32 = 0x0000_0040;
    pub const UI_HIDDEN: u32 = 0x0000_0080;
    pub const BOOK: u32 = 0x0000_0100;
    pub const VENDOR: u32 = 0x0000_0200;
    pub const PKSWITCH: u32 = 0x0000_0400;
    pub const NPKSWITCH: u32 = 0x0000_0800;
    pub const DOOR: u32 = 0x0000_1000;
    pub const CORPSE: u32 = 0x0000_2000;
    pub const LIFESTONE: u32 = 0x0000_4000;
    pub const FOOD: u32 = 0x0000_8000;
    pub const HEALER: u32 = 0x0001_0000;
    pub const LOCKPICK: u32 = 0x0002_0000;
    pub const PORTAL: u32 = 0x0004_0000;
    pub const ADMIN: u32 = 0x0010_0000;
    pub const FREE_PKSTATUS: u32 = 0x0020_0000;
    pub const IMMUNE_CELL_RESTRICTIONS: u32 = 0x0040_0000;
    /// The bit `ACCWeenieObject::IsContainer` reads (§3.11) and §3.15 code 2's
    /// "a loose container" test.
    pub const REQUIRES_PACKSLOT: u32 = 0x0080_0000;
    pub const RETAINED: u32 = 0x0100_0000;
    pub const PKLITE_PKSTATUS: u32 = 0x0200_0000;
    /// The wire's own "a second header word follows" flag — kept in the stored word
    /// on purpose, because the equality tests above read the whole dword.
    pub const INCLUDES_SECOND_HEADER: u32 = 0x0400_0000;
    pub const BINDSTONE: u32 = 0x0800_0000;
    pub const VOLATILE_RARE: u32 = 0x1000_0000;
    /// §3.15 code 3's third test.
    pub const WIELD_ON_USE: u32 = 0x2000_0000;
    /// §3.15's off-hand selector — the only place in the client where an item asks
    /// to be wielded LEFT, and the whole reason code 8 exists (`3 + 5`).
    pub const WIELD_LEFT: u32 = 0x4000_0000;
}

/// `ITEM_TYPE::TYPE_CREATURE` (`types/enums.md` §5.1) — the one item type §3.14 tests
/// by name (twice: the container path's item legality and the 3D path's give).
pub const TYPE_CREATURE: u32 = 0x0000_0010;

/// §3.14.5's wear band: the coverage an item must intersect for `AutoWear` to run.
pub const WEAR_BAND: u32 = 0x0800_7FFF;
/// `CLOTHING_LOC` — `ui/panels.md` §6.20.4's routing test (a paperdoll slot whose mask
/// intersects this wears, everything else wields).
pub use crate::enums::inventory_loc::CLOTHING_LOC;
/// `WEAPON_READY_SLOT_LOC` — the multi-bit value `AutoWield`'s ready branch sends, and
/// the mask the paperdoll's single main-hand cell carries (§6.20.4).
pub const WEAPON_READY_SLOT_LOC: u32 = 0x0350_0000;
/// `MISSILE_WEAPON_LOC` — the launcher bit of the ready band.
pub use crate::enums::inventory_loc::MISSILE_WEAPON_LOC;
/// `MELEE_WEAPON_LOC` / `SHIELD_LOC` — §6.20.4's dual-wield special case.
///
/// The `INVENTORY_LOC` bits have ONE home: [`crate::enums::inventory_loc`]
/// (§3.12). These are re-exports so this module's spec-section names still
/// resolve — never a second copy of the value.
pub use crate::enums::inventory_loc::{MELEE_WEAPON_LOC, SHIELD_LOC};
/// `WEAPON_LOC` — melee | missile | two-handed, and **not** `HELD_LOC`. §3.14.5b's
/// left-hand rewrite tests this: a *weapon* dropped on `SLOT_SIDE_LEFT` becomes a
/// `SHIELD_LOC` candidate, while a held item (a wand, a torch) stays held.
pub const WEAPON_LOC: u32 = 0x0250_0000;
/// `HELD_LOC` — the ready sub-band a caster or a torch occupies.
pub use crate::enums::inventory_loc::HELD_LOC;
/// `COMBAT_USE`'s two ordinals `BlocksUseOfShield` names (`types/enums.md` §6.6 —
/// `NONE 0, MELEE 1, MISSILE 2, AMMO 3, SHIELD 4, TWO_HANDED 5`).
pub const COMBAT_USE_MISSILE: u8 = 2;
pub const COMBAT_USE_TWO_HANDED: u8 = 5;
/// `NONCOMBAT_COMBAT_MODE` as the wire spells it (`types/enums.md` §6.2).
pub const NONCOMBAT_COMBAT_MODE: u32 = 1;
/// `AMMO_TYPE`'s zero — "this object takes / is no ammunition" (`types/appraisal.md`).
pub const AMMO_NONE: u16 = 0;
/// `MISSILE_AMMO_LOC` — the quiver slot (`ui/panels.md` §6.20.4's `0x100001E0` row).
pub use crate::enums::inventory_loc::MISSILE_AMMO_LOC;
/// `READY_SLOT_LOC` (§3.12) — the union of the **six** held slots, which is what
/// §3.14.5's scan means by "then the ready slots". `WEAPON_READY_SLOT_LOC` is only the
/// four-bit sub-band the multi-bit exception sends; the other two bits, `SHIELD_LOC`
/// and `MISSILE_AMMO_LOC`, are ordinary one-bit slots and are [`READY_SLOT_TAIL`].
pub const READY_SLOT_LOC: u32 = 0x03F0_0000;
/// The two ready slots outside `WEAPON_READY_SLOT_LOC`, in bit order.
///
/// [DERIVED — order only.] §3.14.5 ends the scan on "the ready slots" without ordering
/// them, and §6.20.4's paperdoll table gives each its own cell. The order is
/// unobservable in practice: no retail item's `_valid_locations` covers more than one
/// of the three ready sub-bands, so no drag can reach the second entry. Bit order is
/// taken, matching `READY_SLOT_LOC`'s own definition.
pub const READY_SLOT_TAIL: [u32; 2] = [SHIELD_LOC, MISSILE_AMMO_LOC];
/// The paired wrist / ring slots §3.14.5's scan reaches after the singles.
pub const WRIST_PAIR: u32 = 0x0003_0000;
pub const RING_PAIR: u32 = 0x000C_0000;
/// The clothing tail's combined shirt+pants mask (§3.14.5's second "one bit" exception).
pub const SHIRT_PANTS: u32 = 0x0000_0042;
/// The tail's three bits (§3.14.1a, A·R511): *S* `CHEST_WEAR_LOC`, *P*
/// `UPPER_LEG_WEAR_LOC`, *C* `CLOAK_LOC`.
pub const CHEST_WEAR_LOC: u32 = 0x0000_0002;
pub const UPPER_LEG_WEAR_LOC: u32 = 0x0000_0040;
pub const CLOAK_LOC: u32 = 0x0800_0000;
/// `ARMOR_LOC` (§3.12) — the six armour slots, and the band `DetermineHigherPriority`
/// gives its zero-priority exception to.
pub const ARMOR_LOC: u32 = 0x0000_7E00;

/// `InventoryPlacement::DetermineHigherPriority(a, b, mask)` (`types/enums.md` §5.3) —
/// does placement `a` (`loc_`, `priority_`) outrank `b` under `mask`? The two
/// `priority_` words compare as plain unsigned integers, larger winning, **a tie going
/// to the first argument**; a masked location inside the armour span `0x200 … 0x4000`
/// with `priority_` 0 counts as **127**.
///
/// Its ONLY caller in either image is `gmPaperDollUI::GetUpperInvObj`
/// ([`upper_inv_obj`]) — NOT `GetObjectAtLocation`, whose walk has no ordering step at
/// all (§3.14.5c, A·R80).
pub fn determine_higher_priority(a: (u32, u32), b: (u32, u32), mask: u32) -> bool {
    let effective = |(loc, priority): (u32, u32)| {
        if priority == 0 && (0x200..=0x4000).contains(&(loc & mask)) {
            127
        } else {
            priority
        }
    };
    effective(a) >= effective(b)
}

/// `gmPaperDollUI::GetUpperInvObj(mask)` (`ui/panels.md` §6.28.3) over `(iid, loc_,
/// priority_)` entries in placement-list order: every entry whose `loc_` intersects
/// `mask` runs [`determine_higher_priority`]`(candidate, best_so_far)`, so **a tie goes
/// to the LATER entry**; nothing intersecting answers the **player's own id**; a zero
/// mask or no player answers 0 (the caller drops the gesture).
pub fn upper_inv_obj_of(
    entries: impl IntoIterator<Item = (u32, u32, u32)>,
    player: u32,
    mask: u32,
) -> u32 {
    if mask == 0 || player == 0 {
        return 0;
    }
    let mut best: Option<(u32, u32, u32)> = None;
    for e in entries {
        if e.1 & mask == 0 {
            continue;
        }
        best = match best {
            Some(b) if !determine_higher_priority((e.1, e.2), (b.1, b.2), mask) => Some(b),
            _ => Some(e),
        };
    }
    best.map_or(player, |b| b.0)
}

/// [`upper_inv_obj_of`] over the player's own `_invPlacement` list. The list keeps
/// only the ids, in list order ([`InventoryModel::player_placements`]); each entry's
/// `loc_` and `priority_` are read back off the node, where this client keeps them.
pub fn upper_inv_obj(model: &InventoryModel, mask: u32) -> u32 {
    let entries = model.player_placements().iter().filter_map(|&id| {
        model
            .get(id)
            .map(|n| (id, n.weenie.location, n.weenie.priority))
    });
    upper_inv_obj_of(entries, model.player(), mask)
}

#[cfg(test)]
mod upper_inv_tests {
    use super::*;

    const ME: u32 = 0x5000_0001;

    /// §5.3: the larger `priority_` wins; a tie goes to the first argument.
    #[test]
    fn the_larger_priority_wins_and_a_tie_goes_first() {
        assert!(determine_higher_priority((0x200, 8), (0x200, 4), 0x202));
        assert!(!determine_higher_priority((0x200, 4), (0x200, 8), 0x202));
        assert!(determine_higher_priority((0x200, 8), (0x200, 8), 0x202));
    }

    /// §5.3's one special case: zero-priority armour counts as 127 — inside the
    /// masked span only.
    #[test]
    fn bare_armour_counts_as_127() {
        assert!(determine_higher_priority((0x200, 0), (0x2, 126), 0x202));
        assert!(!determine_higher_priority((0x200, 0), (0x2, 128), 0x202));
        // The shirt bit is outside 0x200..=0x4000, so a zero shirt stays zero.
        assert!(!determine_higher_priority((0x2, 0), (0x2, 1), 0x202));
    }

    /// §6.28.3: the top layer, the later entry on a tie, yourself on an empty
    /// region, and 0 on a zero mask.
    #[test]
    fn get_upper_inv_obj_takes_the_top_layer() {
        // A shirt (chest coverage 0x2, priority 8) under a breastplate (0x200, 0).
        let worn = [(0x11, 0x2, 8), (0x22, 0x200, 0)];
        assert_eq!(
            upper_inv_obj_of(worn, ME, 0x0202),
            0x22,
            "the breastplate is on top"
        );
        // Two equal pieces: the LATER one.
        let tie = [(0x11, 0x2040, 16), (0x22, 0x2040, 16)];
        assert_eq!(upper_inv_obj_of(tie, ME, 0x2040), 0x22);
        // Nothing on the head: the player.
        assert_eq!(upper_inv_obj_of(worn, ME, 0x0001), ME);
        // A black pixel: 0, dropped.
        assert_eq!(upper_inv_obj_of(worn, ME, 0), 0);
    }
}

/// §3.14.5's fixed scan order, singles only — neck, trinket, cloak, the three sigils,
/// then head → foot. The paired wrist/ring slots and the ready slots follow it and are
/// handled separately because they are the two places the "one bit" rule bends.
pub const WIELD_SCAN: &[u32] = &[
    0x0000_8000, // neck
    0x0400_0000, // trinket
    0x0800_0000, // cloak
    0x1000_0000, // sigil 1
    0x2000_0000, // sigil 2
    0x4000_0000, // sigil 3
    0x0000_0001, // head
    0x0000_0200, // chest
    0x0000_0400, // abdomen
    0x0000_0800, // upper arm
    0x0000_1000, // lower arm
    0x0000_0020, // hand
    0x0000_2000, // upper leg
    0x0000_4000, // lower leg
    0x0000_0100, // foot
];

/// Which side of a paired slot a wield prefers (`AutoWield`'s `side` argument;
/// `ui/panels.md` §6.20.4 sources it from the paperdoll slot the drop landed on).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Side {
    #[default]
    Right,
    Left,
}

/// `CheckHookStatus`'s three inputs (§3.14.2). All-zero is the pass-through case —
/// which is every destination that is not a housing hook, and is what a client with no
/// housing decode supplies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Hook {
    pub hook_type: u32,
    /// An `ITEM_TYPE` mask; `TYPE_UNDEF` (0) also means "not a hook".
    pub hook_item_types: u32,
    pub house_owner: u32,
}

/// `GenItemHolder::splitSize` / `::maxSplitSize` as §3.14 consumes them: the pair
/// belongs to **THE selected object** and every other object drags whole
/// (`ItemHolder::GetObjectSplitSize`, §3.14.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Split {
    /// The object the strip is showing for, if any.
    pub object: Option<u32>,
    pub size: u32,
    pub max: u32,
}

impl Split {
    /// §3.14.2 step 7 / §3.14.3 step 6: is this drag a partial stack?
    pub fn is_partial(&self, item: u32) -> bool {
        self.object == Some(item) && self.size < self.max
    }

    /// `GetObjectSplitSize(item)` (§3.14.3): the strip's size for the selected object,
    /// else the item's own `_stackSize` read with 0 as 1.
    pub fn amount_for(&self, item: u32, stack_size: u32) -> u32 {
        if self.object == Some(item) {
            self.size.max(1)
        } else {
            stack_size.max(1)
        }
    }
}

/// The object facts §3.14 reads that the inventory tree does not carry: the wire's
/// `ITEM_TYPE`, the trade state, and the housing-hook properties. Supplied by the
/// caller so this crate keeps its `ac-proto` + `ac-types` footing.
pub struct Facts<'a> {
    /// `ACCWeenieObject::InqItemType` — the create's `_type` word.
    pub item_type: &'a dyn Fn(u32) -> u32,
    /// `tradeState`: 0 = not in a trade.
    pub trade_state: &'a dyn Fn(u32) -> u32,
    /// The destination's hook properties (all-zero = not a hook).
    pub hook: &'a dyn Fn(u32) -> Hook,
    /// `IsMergeAttemptLegal`'s first test — are these two objects "the same
    /// kind of item"? [STATED — §3.14.4 step 6 (A·R18): `item._wcid != into._wcid`;
    /// the reading was: §3.14.4 states the *refusal* (*"You cannot
    /// merge different types of items."*) and names no comparison. The wire's
    /// own kind identity is `PublicWeenieDesc._wcid`, which the object
    /// directory keeps, so the caller answers with that.] Getting this too
    /// loose is not a cosmetic error: a merge probe that accepts any two
    /// stacks of the same ITEM_TYPE will merge Blunt Arrows into Arrows.
    pub same_kind: &'a dyn Fn(u32, u32) -> bool,
}

impl Facts<'_> {
    fn is_creature(&self, id: u32) -> bool {
        (self.item_type)(id) & TYPE_CREATURE != 0
    }
}

/// The three bitfield tests §3.14 makes. Each still answers `Option<bool>` — the
/// shape that used to mean "the spec does not state this bit" — but all three now
/// answer, because §3.14.10 (A·R18) tabulates the whole `BitfieldIndex` enum. `None`
/// is kept for the one case that is still genuinely unjudgeable: an object the client
/// has no descriptor for at all, which the caller passes as `None` rather than as a
/// zero word (a zeroed `bitfield` is a real answer — "none of these bits" — and must
/// not be confused with "no descriptor").
pub struct Flags;

impl Flags {
    /// `BF_VENDOR` (0x200) — §3.14.3 step 5.2.
    pub fn vendor(bitfield: u32) -> bool {
        bitfield & bf::VENDOR != 0
    }
    /// `BF_STUCK` (0x4, §3.14.10) — read by `AttemptToPlaceInContainer_IsItemLegal`
    /// (§3.14.2 step 2), `IsShortcutEligible` (`ui/panels.md` §6.22.4) and
    /// `DetermineUseResult` (§3.15).
    pub fn stuck(bitfield: u32) -> Option<bool> {
        Some(bitfield & bf::STUCK != 0)
    }
    /// `BF_OPENABLE` (0x1, §3.14.10) — read by
    /// `AttemptToPlaceInContainer_IsContainerLegal` (§3.14.2 step 3) and
    /// `AttemptPlaceIn3D` step 5.5.
    pub fn openable(bitfield: u32) -> Option<bool> {
        Some(bitfield & bf::OPENABLE != 0)
    }
}

/// What a resolver decided to do. Three of §3.14's outcomes are not `CM_Inventory`
/// messages at all — §3.14.3's steps 5.2 and 5.3 hand the gesture to the vendor and
/// trade bands — so the caller routes them to the senders it already owns.
#[derive(Debug, Clone, PartialEq)]
pub enum Gesture {
    /// One of §3.8's twelve.
    Item(ItemAction),
    /// §3.14.3 step 5.2 — `ClientUISystem::AttemptSellToVendor` (`CM_Vendor`).
    SellToVendor { vendor: u32, item: u32 },
    /// §3.14.3 step 5.3 — `ClientTradeSystem::AttemptToTradeItem` (`CM_Trade`).
    OfferTrade { target: u32, item: u32 },
}

/// §3.14.9's unblock latch — the seven adjacent `CPlayerSystem` dwords, minus the two
/// spell fields this path never reads: the wield could not run because every candidate
/// slot was occupied, so the blocker is being stowed and the wield is retried when the
/// server confirms the stow. This costs **two** round trips, not one.
///
/// The counter is deliberately not modelled, and **there is no give-up counter**
/// (§3.14.9, CORRECTED by A·R19). `unblockAttemptNum` is only ever incremented,
/// stored and zeroed; nothing in either image compares it against a limit. A·R17 read
/// `AutoWield`'s arguments 4 and 5 in the wrong order and concluded "retried exactly
/// once" from `allow_sort = 0`; the flag that matters is **`allow_swap`**, argument 4,
/// and the retry passes it as **1**. So a wield is retried **once per blocker** — each
/// retry may find a *different* blocker, arm the latch again and stow that one too.
/// The chain terminates because every round removes one item from the doll and step 1
/// refuses to stow the item it is trying to wield. An `Option<Blocked>` in the caller
/// is `unblockAttemptNum > 0`, and it is re-armed by the retry's own plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocked {
    /// `blockedID` — the item the player is trying to wield.
    pub item: u32,
    /// `blockingID` — the item in the way, now being stowed. The retry fires only on
    /// **this** object's own `ServerSaysMoveItem`, never on any other item answer.
    pub blocking: u32,
    /// `blockingDestID` — where the stow sent the blocker. §3.14.9 stores the **player
    /// id** the stow named, not whichever pack `AttemptToPlaceInContainer` resolved
    /// to, and the retry runs only when the notice's new container matches it.
    pub dest: u32,
    /// `blockedSide`.
    pub side: Side,
}

/// A resolver's whole answer: at most one gesture, the sentence the client prints
/// itself, and the unblock latch when one was armed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub gesture: Option<Gesture>,
    /// The refusal / notice literal (`%s` placeholders left for the caller to fill from
    /// the object directory — this crate holds no names).
    pub message: Option<&'static str>,
    /// **Which object fills the `%s`.** Most of §3.14's sentences name the item the
    /// player is dragging, and the caller's default is that; but §3.14.7's first two
    /// `AutoWieldIsLegal` refusals and §3.14.5's `MUST_REMOVE` name the *other* item —
    /// the launcher, the wielded weapon, the piece already on the doll. `None` means
    /// "the dragged item", which is what the caller already had.
    pub subject: Option<u32>,
    /// The subject's `%s` is the **PLURAL** name, not the appropriate one.
    ///
    /// Exactly one sentence in the whole vocabulary wants it — §3.14.5b's
    /// [`refusal::CANNOT_WIELD_MORE`], which reads *"You cannot wield more Arrows"*
    /// off the item's plural (`NameType::Plural`, §3.16) rather than off its stack
    /// size. Everything else takes the appropriate name.
    pub subject_plural: bool,
    /// The object the sentence's **second** `%s` names — §3.14.3 step 5.6's *"Cannot
    /// give %s to %s"* (the target) and the cascade's *"Moving %s to your backpack -
    /// cannot unwield the %s"* (the blocker again). `None`: the sentence has one `%s`.
    pub subject2: Option<u32>,
    /// **The chat type the sentence is printed at** — `0x1A` for every sentence of the
    /// move / drop / wield family (`world/inventory.md` §3.14.1a, A·R510), which is every
    /// sentence a resolver here builds; `None` only on a plan with no sentence.
    pub chat_type: Option<u32>,
    /// Sentences printed BEFORE this plan's own, in order (each message-only): the
    /// occupied-slot lines `AutoWield` prints as its scan passes each slot (§3.14.5), and
    /// the refusing resolver's line ahead of the cascade's *"… - cannot unwield the %s"*.
    pub preceding: Vec<Plan>,
    pub blocked: Option<Blocked>,
}

impl Plan {
    fn nothing() -> Plan {
        Plan::default()
    }
    /// A sentence of the family — a code literal raised as
    /// `SendNotice_DisplayStringInfo(0x1A, …)` (§3.14.1a, every one of them).
    pub fn refuse(message: &'static str) -> Plan {
        Plan {
            message: Some(message),
            chat_type: Some(refusal::STRING_INFO_TYPE),
            ..Plan::default()
        }
    }
    /// A refusal whose `%s` is the dragged item's **plural** name (§3.14.5b).
    fn refuse_plural(message: &'static str) -> Plan {
        Plan {
            subject_plural: true,
            ..Plan::refuse(message)
        }
    }
    /// A refusal whose `%s` names an object other than the one being dragged.
    pub fn refuse_naming(message: &'static str, subject: u32) -> Plan {
        Plan {
            subject: Some(subject),
            ..Plan::refuse(message)
        }
    }
    /// A two-`%s` sentence: `first` (or the dragged item, `None`) then `second`.
    fn refuse_naming2(message: &'static str, first: Option<u32>, second: u32) -> Plan {
        Plan {
            subject: first,
            subject2: Some(second),
            ..Plan::refuse(message)
        }
    }
    /// `lines` print before this plan's own sentence.
    fn after(mut self, mut lines: Vec<Plan>) -> Plan {
        lines.append(&mut self.preceding);
        self.preceding = lines;
        self
    }
    fn send(g: Gesture) -> Plan {
        Plan {
            gesture: Some(g),
            ..Plan::default()
        }
    }
    fn item(a: ItemAction) -> Plan {
        Plan::send(Gesture::Item(a))
    }
    /// Did this plan produce anything at all?
    pub fn is_empty(&self) -> bool {
        self.gesture.is_none()
            && self.message.is_none()
            && self.blocked.is_none()
            && self.preceding.is_empty()
    }
    /// The object the `%s` in [`Plan::message`] names, given the item the gesture was
    /// about.
    pub fn subject_or(&self, item: u32) -> u32 {
        self.subject.unwrap_or(item)
    }
}

/// Everything the resolvers read. One borrow of the model plus the caller-owned facts
/// and the handful of client-wide statics §3.14 consults.
pub struct Ctx<'a> {
    pub model: &'a InventoryModel,
    pub facts: Facts<'a>,
    /// `CPlayerSystem::mOpenContainerID` — the pack the player currently has open.
    pub open_container: u32,
    /// `ClientUISystem::groundObject` — the ground container currently open, if any.
    pub ground_object: u32,
    /// The `MainPackPreferred` PlayerOption (§3.14.6).
    pub main_pack_preferred: bool,
    /// The `DragItemOnPlayerOpensSecureTrade` PlayerOption (§3.14.3 step 5.3).
    pub drag_on_player_opens_trade: bool,
    /// The player's own physics object reports `on_ground` (§3.14.3 step 6).
    pub on_ground: bool,
    /// `COMBAT_MODE` as the wire spells it (`types/enums.md` §6.2: 1
    /// `NONCOMBAT_COMBAT_MODE`, 2 melee, 4 missile, 8 magic). §3.14.7's third
    /// `AutoWieldIsLegal` refusal is the only reader.
    pub combat_mode: u32,
    pub split: Split,
}

impl Ctx<'_> {
    fn player(&self) -> u32 {
        self.model.player()
    }

    fn node(&self, id: u32) -> Option<&ObjectNode> {
        self.model.get(id).filter(|n| n.created)
    }

    fn exists(&self, id: u32) -> bool {
        id != 0 && self.node(id).is_some()
    }

    fn trading(&self, id: u32) -> bool {
        (self.facts.trade_state)(id) != 0
    }

    /// `ACCWeenieObject::IsOwnedByPlayer` @0x18D160 = `IsOwnedByObject(this, player_id)`
    /// @0x18CEB0, whose domain `ui/panels.md` §6.22.8 states in full: it answers true
    /// **when the object *is* the player**, when its `_containerID` or its `_wielderID`
    /// is the player, when the player's container list already holds the object's
    /// container, or when `GetLocationOnObject(player, id)` is non-zero.
    ///
    /// The first of those was missing, and it is not academic: the toolbar's own pack
    /// cell IS the player object, so `CreateShortcutToItem` on the Main Pack took
    /// §6.22.4's *not yet owned* branch, tried to `PlaceInBackpack(player)` first, and
    /// was refused by §3.14.2's `item == player` test with *"You cannot place yourself
    /// in your inventory!"*. That was A1 board defect 16(b).
    pub fn owned_by_player(&self, id: u32) -> bool {
        self.model.owned_by_player(id)
    }

    /// `ACCWeenieObject::IsContainer` over the live descriptor (§3.11).
    pub fn is_container(&self, id: u32) -> bool {
        self.node(id)
            .is_some_and(|n| n.weenie.is_container_with(self.bitfield(id)))
    }

    /// The object's `_bitfield` word off the model's one table (item BF2) — for a
    /// CREATED node, as the node's own copy was read; 0 otherwise.
    fn bitfield(&self, id: u32) -> u32 {
        self.node(id)
            .and_then(|_| self.model.bitfield(id))
            .unwrap_or(0)
    }

    /// The union of every slot the player currently has covered — `inventoryMask`
    /// (§3.14.5a), which §3.14.5b's ready-slot branch tests as ONE element.
    ///
    /// This is `gmPaperDollUI::RemakeCharacterInventory`'s shape, not the incremental
    /// maintainer's: seed 0 and OR the **granted `loc`** of every entry in the player's
    /// placement list. This client recomputes it on every read rather than latching it,
    /// so the rebuild is the only self-consistent of the two — the maintainer's wear
    /// branch ORs a worn item's whole `_valid_locations`, and the two disagree for a
    /// garment whose granted `location` is a strict subset of its coverage. Nothing in
    /// §3.14.5b reads those bits; recorded in `client/BACKLOG.md`.
    pub fn inventory_mask(&self) -> u32 {
        let me = self.player();
        self.model
            .objects()
            .filter(|n| n.weenie.wielder_id == me)
            .fold(0, |m, n| m | n.weenie.location)
    }

    /// `clothingPriorityMask` (§3.14.5a) — **the OR of the `_priority` coverage words
    /// of the worn set, and nothing else ever enters it.** The rebuild's rule is
    /// `if loc & 0x08007FFF: clothingPriorityMask |= priority`, so an item contributes
    /// only when the slot it was actually granted lands in the wear band; a wielded
    /// weapon contributes nothing.
    ///
    /// This is the word `AutoWear` collides against, and it is **not** `inventoryMask`:
    /// the test is coverage-against-coverage (`_priority` vs this), never
    /// coverage-against-locations. A client that collides `_valid_locations` with
    /// `inventoryMask` refuses garments retail wears and wears ones retail refuses.
    pub fn clothing_priority_mask(&self) -> u32 {
        let me = self.player();
        self.model
            .objects()
            .filter(|n| n.weenie.wielder_id == me && n.weenie.location & WEAR_BAND != 0)
            .fold(0, |m, n| m | n.weenie.priority)
    }

    /// `ACCWeenieObject::GetObjectAtLocation(mask, priority)` @0x18CE00 on the player
    /// object (§3.14.5c) — **a first-match walk of `_invPlacement`, not a priority
    /// contest**. `AutoWear`'s `MUST_REMOVE` names the answer.
    ///
    /// The body has no ordering step and no call at all. It walks the player's
    /// placement list — [`crate::InventoryModel::player_placements`], whose order is
    /// the whole rule: login-blob wire order, with every wield since inserted at the
    /// HEAD — and returns the **first** node satisfying both tests:
    ///
    /// ```text
    /// (priority_ & priority) != 0  ||  priority == 0        the FILTER
    /// (loc_ & mask) != 0                                    the slot test
    /// ```
    ///
    /// So `priority` is a filter, **not** a tie-break: a worn item that covers a bit
    /// of `mask` but shares no priority bit with the asking item is SKIPPED, and when
    /// several collide the answer is the newest. The five other call sites in the
    /// image (`UpdateAmmoID` ×2, `UpdateEndowmentIcon`, `GetDefaultCombatMode` ×2)
    /// are single-slot lookups passing a priority of 0, where the filter is a no-op.
    ///
    /// (This read "the worn item covering any bit of `mask`, highest `priority`
    /// first, `DetermineHigherPriority` breaking ties" until A·R80 read the body.
    /// The difference is not only the *name* in the sentence: the filter produces a
    /// `None` — and so a **silent** refusal — that no ordering rule can.)
    fn object_at_location(&self, mask: u32, priority: u32) -> Option<u32> {
        self.model.player_placements().iter().copied().find(|&id| {
            self.node(id).is_some_and(|n| {
                (priority == 0 || n.weenie.priority & priority != 0)
                    && n.weenie.location & mask != 0
            })
        })
    }

    /// The player-wielded item covering `slot`, if any (the `blockingID` §3.14.5
    /// latches).
    fn blocker_in(&self, slot: u32) -> Option<u32> {
        let me = self.player();
        self.model
            .objects()
            .find(|n| n.weenie.wielder_id == me && n.weenie.location & slot != 0)
            .map(|n| n.id)
    }
}

/// `WillItemFitInContainer(item, container)` @0x187D60 (§3.14.2).
///
/// The two lists are counted **separately**: a container item is measured against
/// `_containersCapacity`, anything else against `_itemsCapacity`. The capacity is the wire
/// byte SIGN-EXTENDED (`ui/panels.md` §6.26.2: `0x80`–`0xFE` are −128 … −2). −1, and ONLY
/// −1, is unlimited — the test is an equality; the count compare is signed, so any other
/// negative capacity is always full (`world/inventory.md` §3.14.2, A·R402, item U1). A
/// full list still fits **iff the item is already in it** — which is what makes
/// re-ordering inside a full pack legal — and for the items list that re-order
/// additionally needs the whole stack to be moving, so a stack cannot be split into a
/// full pack.
pub fn will_item_fit_in_container(ctx: &Ctx<'_>, item: u32, container: u32) -> bool {
    let Some(dest) = ctx.node(container) else {
        return false;
    };
    let as_container = ctx.is_container(item);
    let (cap, list) = if as_container {
        (dest.weenie.containers_capacity_signed(), &dest.containers)
    } else {
        (dest.weenie.items_capacity_signed(), &dest.items)
    };
    // `CMP EDI,-1 ; JZ fits`: −1 is unlimited.
    if cap == -1 {
        return true;
    }
    // `CMP EAX,EDI ; JL fits`, signed: −2 … −128 never fit here.
    if (list.len() as i64) < i64::from(cap) {
        return true;
    }
    // Full: only a re-order of something already in this list.
    if !list.contains(&item) {
        return false;
    }
    as_container || !ctx.split.is_partial(item)
}

/// `CheckHookStatus(item, hook, &owner_flag)` @0x186E90 (§3.14.2) — a **pass-through**
/// for everything that is not a housing hook. Returns `(ok, unowned_house)`.
pub fn check_hook_status(ctx: &Ctx<'_>, item: u32, dest: u32) -> (bool, bool) {
    let h = (ctx.facts.hook)(dest);
    if h.hook_type == 0 || h.hook_item_types == 0 {
        return (true, false);
    }
    if h.house_owner == 0 {
        return (false, true);
    }
    let valid = ctx
        .node(item)
        .map(|n| n.weenie.valid_locations)
        .unwrap_or(0);
    let ok = valid & h.hook_type != 0 && (ctx.facts.item_type)(item) & h.hook_item_types != 0;
    (ok, false)
}

/// `AttemptToPlaceInContainer_IsItemLegal(item, quiet)` @0x1870C0 (§3.14.2 step 2) —
/// the refusals, in the spec's order, each with §3.14.1a's sentence (`%s` = the item).
pub fn is_item_legal(ctx: &Ctx<'_>, item: u32) -> Result<(), Plan> {
    let Some(n) = ctx.node(item) else {
        return Err(Plan::refuse(refusal::ITEM_NOT_VALID));
    };
    if item == ctx.player() {
        return Err(Plan::refuse(refusal::SELF_IN_CONTAINER));
    }
    if ctx.facts.is_creature(item) {
        return Err(Plan::refuse(refusal::NO_CREATURES));
    }
    // `BF_STUCK` **and** neither contained nor wielded. The bit is unspecced, so this
    // test cannot run and the server refuses instead (§3.14.8's posture).
    if Flags::stuck(ctx.bitfield(item)) == Some(true)
        && n.weenie.container_id == 0
        && n.weenie.wielder_id == 0
    {
        return Err(Plan::refuse(refusal::CANNOT_BE_PICKED_UP));
    }
    // Not owned by the player AND wearing a non-zero `_location` — someone else has it
    // on.
    if !ctx.owned_by_player(item) && n.weenie.location != 0 {
        return Err(Plan::refuse(refusal::WIELDED_BY_OTHER));
    }
    // A container that can itself hold containers — the player's own top-level pack.
    if ctx.is_container(item) && n.weenie.containers_capacity != 0 {
        return Err(Plan::refuse(refusal::PACK_CANT_BE_PICKED_UP));
    }
    Ok(())
}

/// `AttemptToPlaceInContainer_IsContainerLegal(item, top, quiet)` @0x1879B0 (§3.14.2
/// step 3) — in its order, each with §3.14.1a's sentence (`%s` = the destination).
pub fn is_container_legal(ctx: &Ctx<'_>, item: u32, top: u32) -> Result<(), Plan> {
    if !ctx.exists(top) {
        return Err(Plan::refuse(refusal::DEST_NOT_VALID));
    }
    if item == top {
        return Err(Plan::refuse(refusal::WITHIN_ITSELF));
    }
    if top != ctx.player() {
        let bf = ctx.bitfield(top);
        // `BF_OPENABLE` is unspecced: `Some(false)` would refuse, `None` cannot judge
        // and lets the destination through to the server.
        if Flags::openable(bf) == Some(false) {
            return Err(Plan::refuse_naming(refusal::IS_LOCKED, top));
        }
    }
    if ctx.trading(top) {
        return Err(Plan::refuse_naming(refusal::BEING_TRADED, top));
    }
    let (ok, unowned) = check_hook_status(ctx, item, top);
    if !ok {
        return Err(Plan::refuse(if unowned {
            refusal::HOOK_REFUSED_UNOWNED
        } else {
            refusal::HOOK_REFUSED
        }));
    }
    Ok(())
}

/// `ItemHolder::IsDragIntoContainerAttemptLegal` @0x187E90 (§3.14.1) — the **hover**
/// predicate, the same two tests run quietly so a mouse-move cannot spam the scroll.
/// This is what `ui/panels.md` §6.20.2's accept/reject cursor state is painted from.
pub fn is_drag_into_container_legal(ctx: &Ctx<'_>, item: u32, top: u32) -> bool {
    is_item_legal(ctx, item).is_ok() && is_container_legal(ctx, item, top).is_ok()
}

/// `ItemHolder::IsMergeAttemptLegal` @0x186F30 (§3.14.4), the predicate in its order —
/// `Err(None)` is a SILENT refusal (steps 2–4: *"only the last three refusals print
/// anything"*), `Err(Some(_))` one of §3.14.1a's three.
fn is_merge_legal(ctx: &Ctx<'_>, item: u32, into: u32) -> Result<(), Option<&'static str>> {
    // 2. the item onto itself; 3. either object unknown.
    if item == into {
        return Err(None);
    }
    let (Some(a), Some(b)) = (ctx.node(item), ctx.node(into)) else {
        return Err(None);
    };
    // 4. `_maxStackSize` is the stackability test.
    if a.weenie.max_stack_size <= 1 || b.weenie.max_stack_size <= 1 {
        return Err(None);
    }
    // 5. either side in a trade.
    if ctx.trading(item) || ctx.trading(into) {
        return Err(Some(refusal::MERGE_WHILE_TRADING));
    }
    // 6. the `_wcid` identity — the caller's predicate.
    if !(ctx.facts.same_kind)(item, into) {
        return Err(Some(refusal::MERGE_DIFFERENT_TYPES));
    }
    // 7. the destination already full.
    if b.weenie.stack_size >= b.weenie.max_stack_size {
        return Err(Some(refusal::MERGE_DEST_FULL));
    }
    Ok(())
}

/// `ItemHolder::AttemptMerge(item, into, quiet)` @0x1878F0 (§3.14.4) — on success,
/// `UIAttemptMerge` ⇒ `0x0054 StackableMerge`.
///
/// **The amount is clamped to the destination's headroom** (§3.14.4), and that is a
/// different law from the candidate SEARCH rule [`attempt_auto_merge`] carries:
///
/// - the auto-merge probe skips any candidate without room for the *whole* amount, so
///   it never produces a partial fill (board defect 29 — a full 25,000 Pyreal stack
///   merged into a 5,235 one instead of moving to the empty slot the player asked for);
/// - an **explicit** drop onto a stack the player named takes this clamp:
///   `amount = min(source_amount, into._maxStackSize − into._stackSize)`. *"A stack too
///   big for the destination is **not** refused: retail tops the destination up and
///   leaves the remainder in the source."* That was board defect 37 — dropping a
///   partial stack onto another partial stack did nothing, because the unclamped
///   amount was more than the destination could take.
///
/// Both hold at once: the clamp lives here, on the send, and the whole-amount test
/// lives in the probe's candidate walk. §3.14.4 refuses only when the destination is
/// *already full* (`is_merge_legal` test 7); a destination with one unit of room is
/// legal and takes one unit.
pub fn attempt_merge(ctx: &Ctx<'_>, item: u32, into: u32, quiet: bool) -> Plan {
    match is_merge_legal(ctx, item, into) {
        Ok(()) => {
            let stack = ctx.node(item).map(|n| n.weenie.stack_size).unwrap_or(1);
            let want = ctx.split.amount_for(item, stack);
            // `is_merge_legal` has already established `_stackSize < _maxStackSize`,
            // so the headroom is at least 1 and the clamp can never send a zero.
            let free = ctx
                .node(into)
                .map(|n| n.weenie.max_stack_size.saturating_sub(n.weenie.stack_size))
                .unwrap_or(want);
            Plan::item(ItemAction::StackableMerge {
                merge_from: ObjectId(item),
                merge_to: ObjectId(into),
                amount: want.min(free) as i32,
            })
        }
        Err(Some(m)) if !quiet => Plan::refuse(m),
        Err(_) => Plan::nothing(),
    }
}

/// `ItemHolder::AttemptAutoMerge(item, top, preferred)` @0x187C40 (§3.14.2 step 5) —
/// the **quiet** probe: walk the destination's contents for a stack to merge into. It
/// never prints.
///
/// Two things §3.14.4's own paragraph says about it, and this client had neither
/// (board defect 29 — a FULL stack dropped on an empty slot merged instead of moving):
///
/// - the walk is `GetExhaustiveContainedItemsList(top)`: **`top`'s own items list
///   first, then each side container in `_containersList` order, that container's
///   items list** — two levels, no deeper recursion. `preferred` is **dead**: the
///   retail body computes whether the candidate sits in the preferred container and
///   then discards the answer, so the open pack does not bias where an auto-merge
///   lands;
/// - a candidate qualifies only when it passes `IsMergeAttemptLegal` **and has room
///   for the WHOLE amount** (`splitSize <= cand._maxStackSize − cand._stackSize`).
///   *"The auto-merge probe never produces a partial fill; only an explicit drop onto
///   a named stack does."* Without that clause a full 25,000 Pyreal stack found the
///   first Pyreal stack with a single unit of room and merged into it, so the move the
///   player asked for never happened.
fn attempt_auto_merge(ctx: &Ctx<'_>, item: u32, top: u32, _preferred: u32) -> Option<Plan> {
    let amount = ctx
        .node(item)
        .map(|n| ctx.split.amount_for(item, n.weenie.stack_size))
        .unwrap_or(1);
    let has_room_for_whole = |candidate: u32| {
        ctx.node(candidate).is_some_and(|c| {
            let free = c.weenie.max_stack_size.saturating_sub(c.weenie.stack_size);
            amount <= free
        })
    };
    // `GetExhaustiveContainedItemsList(top)` — two levels, in list order.
    let t = ctx.node(top)?;
    let lists = std::iter::once(top).chain(t.containers.iter().copied());
    for dest in lists {
        let Some(c) = ctx.node(dest) else { continue };
        for &candidate in c.items.iter() {
            if candidate == item || !has_room_for_whole(candidate) {
                continue;
            }
            let plan = attempt_merge(ctx, item, candidate, true);
            if plan.gesture.is_some() {
                return Some(plan);
            }
        }
    }
    None
}

/// `ItemHolder::AttemptToPlaceInContainer(item, top, preferred, merge, placement)`
/// @0x188140 — §3.14.2, in the spec's own seven steps.
///
/// The §3.14.1 serialiser is the caller's (it is one client-wide flag, not a model
/// fact); everything after it is here.
pub fn attempt_to_place_in_container(
    ctx: &Ctx<'_>,
    item: u32,
    top: u32,
    preferred: u32,
    merge: bool,
    placement: i32,
) -> Plan {
    // 2. the item's own legality.
    if let Err(refused) = is_item_legal(ctx, item) {
        return refused;
    }
    // 3. the destination's.
    if let Err(refused) = is_container_legal(ctx, item, top) {
        return refused;
    }
    // 4. the preferred hint is validated separately and SILENTLY dropped.
    let mut hint = preferred;
    if hint != 0 {
        let bad = hint == item
            || !ctx.exists(hint)
            || (hint != ctx.player() && Flags::openable(ctx.bitfield(hint)) == Some(false))
            || ctx.trading(hint)
            || !check_hook_status(ctx, item, hint).0;
        if bad {
            hint = 0;
        }
    }
    // 5. the merge probe runs BEFORE a slot is picked, and a successful merge ENDS the
    // gesture — a `0x0054` and no `PutItemInContainer`.
    //
    // **The `merge` argument is the only gate** (A·R35, §3.14.2 step 5 / §3.14.4a). It
    // used to carry a `!ctx.split.is_partial(item)` guard here as well, which was this
    // client's answer to board defect 40 — and it was a real test hung on the wrong
    // step: the `splitSize >= maxSplitSize` comparison that shares this body belongs to
    // step 7's SEND discriminator, seven bytes away, and hoisting it up here turns the
    // suppression into a property of the RESOLVER when it is a property of the CALL
    // SITE. That matters because the stow and the drag share this function, so a guard
    // in here fixes one gesture by breaking the other — which is exactly what kept
    // happening. Retail's suppression is `merge = 0` from the pack's own
    // `AcceptDragObject` (`ui/panels.md` §6.20.3); the four stow paths pass a literal 1
    // and auto-merge a partial split just as happily as a whole one.
    if merge {
        if let Some(p) = attempt_auto_merge(ctx, item, top, hint) {
            return p;
        }
    }
    // 6. destination resolution: preferred → top → the first side pack that fits.
    let dest = [hint, top]
        .into_iter()
        .find(|&c| c != 0 && will_item_fit_in_container(ctx, item, c))
        .or_else(|| {
            ctx.node(top).and_then(|t| {
                t.containers
                    .iter()
                    .copied()
                    .find(|&c| will_item_fit_in_container(ctx, item, c))
            })
        });
    // Nothing fits: the "full" refusal, four forms (§3.14.1a), `%s` = `top`. `top`
    // `IsPlayer` is `BF_PLAYER` (`ui/panels.md` §6.9.4's join, as [`is_player`]).
    let Some(dest) = dest else {
        let player_top = ctx.bitfield(top) & bf::PLAYER != 0;
        let line = match (player_top, ctx.is_container(item)) {
            (true, true) => refusal::FULL_PLAYER_CONTAINERS,
            (true, false) => refusal::FULL_PLAYER,
            (false, true) => refusal::FULL_CONTAINERS,
            (false, false) => refusal::FULL,
        };
        return Plan::refuse_naming(line, top);
    };
    // 7. the whole-vs-partial split.
    Plan::item(if ctx.split.is_partial(item) {
        ItemAction::StackableSplitToContainer {
            stack: ObjectId(item),
            container: ObjectId(dest),
            placement,
            amount: ctx.split.size as i32,
        }
    } else {
        ItemAction::PutItemInContainer {
            item: ObjectId(item),
            container: ObjectId(dest),
            placement,
        }
    })
}

/// `CPlayerSystem::PlaceInBackpack(item, force_main_pack)` @0x15D8C0 (§3.14.6) — the
/// "put this away" primitive, and **both** keyboard commands `ui/panels.md` §6.21 names:
/// `SelectionPickUp` passes `false`, `SelectionMoveToMainPack` passes `true`.
pub fn place_in_backpack(ctx: &Ctx<'_>, item: u32, force_main_pack: bool) -> Plan {
    let hint = if force_main_pack || ctx.main_pack_preferred {
        ctx.player()
    } else {
        ctx.open_container
    };
    attempt_to_place_in_container(ctx, item, ctx.player(), hint, true, 0)
}

/// What `CPlayerSystem::AutoWearIsLegal(objectID, int& alreadyWorn, quiet)` @0x15EF40
/// answers (§3.14.5d) — a trichotomy, and a caller that keeps only the `bool` throws a
/// third of it away:
///
/// | `legal` | `already_worn` | means |
/// |---|---|---|
/// | true | false | no worn garment's coverage collides |
/// | false | false | something is in the way, or the item is not wearable, or the serialiser is busy |
/// | false | true | *this* item is the one on the doll |
///
/// `text` is the sentence the call prints: §3.14.1's own (whatever `quiet` says), or —
/// unquiet only — *"The %s is already being worn"* / *"You must remove your %s to wear
/// that"*. `Plan::nothing()` on success and on every silent arm.
#[derive(Debug, Clone)]
pub struct WearLegal {
    pub legal: bool,
    pub already_worn: bool,
    pub text: Plan,
}

/// `CPlayerSystem::AutoWearIsLegal` (§3.14.5d), in the body's own order.
///
/// `gate` is step 1 — `IsPlayerReadyToMakeInventoryRequest(0)`, the literal 0, so its
/// refusal sentence prints even when `quiet` is set. The serialiser is one client-wide
/// flag and not a model fact (see [`attempt_to_place_in_container`]), so the caller
/// answers it: `Err(sentence)` is the gate's own refusal.
///
/// There is **no** `INVENTORY_LOC` conflict test, no two-handed rule and no shield rule
/// here — the whole test is coverage against coverage, and `inventoryMask` is read once,
/// at step 9, only to NAME the blocker.
pub fn auto_wear_is_legal(
    ctx: &Ctx<'_>,
    item: u32,
    gate: Result<(), &'static str>,
    quiet: bool,
) -> WearLegal {
    // 0. `alreadyWorn = 0` — before any test, so every early refusal leaves it defined.
    let refused = |already_worn: bool, text: Plan| WearLegal {
        legal: false,
        already_worn,
        text,
    };
    // 1. §3.14.1's serialiser, asked with 0. Its line is the GATE's own, at `0x1A`
    //    (§3.15.3 step 2, A·R483: the gate's two sinks, each `push 0x1A`).
    if let Err(sentence) = gate {
        return refused(false, Plan::refuse(sentence));
    }
    // 2. `GetWeenieObject(objectID)` — silent on a miss.
    let Some(n) = ctx.node(item) else {
        return refused(false, Plan::nothing());
    };
    // 3. the wear band — silent.
    if n.weenie.valid_locations & WEAR_BAND == 0 {
        return refused(false, Plan::nothing());
    }
    // 4. a coverage collision against `clothingPriorityMask` (§3.14.5a). None is the
    //    ONE success.
    if n.weenie.priority & ctx.clothing_priority_mask() == 0 {
        return WearLegal {
            legal: true,
            already_worn: false,
            text: Plan::nothing(),
        };
    }
    // 5. the player's own weenie. Retail's null check jumps past step 6 but NOT past
    //    step 9, which would then fault; guarded here rather than reproduced.
    let player_known = ctx.node(ctx.player()).is_some();
    // 6. `GetLocationOnObject(objectID)` on the PLAYER's placement list — not the item's
    //    own `_location`, which another player's equipment also carries.
    let already_worn = player_known && location_on_player(ctx, item) != 0;
    // 7. `quiet`, read once: the flag as set, no text.
    if quiet {
        return refused(already_worn, Plan::nothing());
    }
    // 8. the dragged item is the piece on the doll. Both sentences go out as a
    //    `StringInfo` on channel `0x1A` (§3.14.5d).
    if already_worn {
        return refused(true, Plan::refuse_naming(refusal::ALREADY_WORN, item));
    }
    if !player_known {
        return refused(false, Plan::nothing());
    }
    // 9. the blocker, by `GetObjectAtLocation(inventoryMask & _valid_locations,
    //    _priority)` (§3.14.5c); a 0 answer refuses silently.
    match ctx.object_at_location(
        ctx.inventory_mask() & n.weenie.valid_locations,
        n.weenie.priority,
    ) {
        Some(b) => refused(false, Plan::refuse_naming(refusal::MUST_REMOVE, b)),
        None => refused(false, Plan::nothing()),
    }
}

/// `ACCWeenieObject::GetLocationOnObject(objectID)` on the player: a first-match walk of
/// the player's `_invPlacement` returning that entry's `loc_` — 0 when the object is not
/// on the doll. This client keeps the list's ids and reads `loc_` off the node.
fn location_on_player(ctx: &Ctx<'_>, item: u32) -> u32 {
    if ctx.model.player_placements().contains(&item) {
        ctx.node(item).map_or(0, |n| n.weenie.location)
    } else {
        0
    }
}

/// `CPlayerSystem::AutoWear(item, &alreadyWorn, quiet)` @0x1601C0 (§3.14.5) —
/// [`auto_wear_is_legal`], then `UIAttemptWield(item, item->_valid_locations)`: the
/// item's **entire** coverage, verbatim. The flag comes back for [`auto_sort`], the one
/// `AutoWear` caller that reads it; the §3.14.1 gate is answered at send time here.
pub fn auto_wear_flagged(ctx: &Ctx<'_>, item: u32, quiet: bool) -> (Plan, bool) {
    let v = auto_wear_is_legal(ctx, item, Ok(()), quiet);
    if !v.legal {
        return (v.text, v.already_worn);
    }
    let coverage = ctx.node(item).map_or(0, |n| n.weenie.valid_locations);
    (
        Plan::item(ItemAction::GetAndWieldItem {
            item: ObjectId(item),
            location: coverage as i32,
        }),
        false,
    )
}

/// [`auto_wear_flagged`] for the two paperdoll drops, which pass a zeroed scratch and
/// never read it back (`quiet = 0`).
pub fn auto_wear(ctx: &Ctx<'_>, item: u32) -> Plan {
    auto_wear_flagged(ctx, item, false).0
}

/// `ACCWeenieObject::BlocksUseOfShield()` @0x15D3E0 (§3.14.7) — **true for three kinds
/// of weapon**, not just a two-hander:
///
/// | Clause | Test | Name |
/// |---|---|---|
/// | 1 | `_combatUse == 2` **and** `_ammoType != AMMO_NONE` | `COMBAT_USE_MISSILE` — a launcher that takes ammunition |
/// | 2 | `_combatUse == 5` | `COMBAT_USE_TWO_HANDED` |
/// | 3 | else `InqType() & 0x8000` | `ITEM_TYPE`'s `TYPE_CASTER` — a wand, orb or staff |
///
/// So a bow and a war wand refuse a shield exactly as a two-hander does. The
/// `COMBAT_USE` ordinals are `types/enums.md` §6.6's (`NONE 0, MELEE 1, MISSILE 2,
/// AMMO 3, SHIELD 4, TWO_HANDED 5`).
pub fn blocks_use_of_shield(ctx: &Ctx<'_>, object: u32) -> bool {
    let Some(n) = ctx.node(object) else {
        return false;
    };
    if n.weenie.combat_use == COMBAT_USE_MISSILE && n.weenie.ammo_type != AMMO_NONE {
        return true;
    }
    if n.weenie.combat_use == COMBAT_USE_TWO_HANDED {
        return true;
    }
    (ctx.facts.item_type)(object) & TYPE_CASTER != 0
}

/// `CPlayerSystem::AutoWieldIsLegal(item, quiet)` @0x15ED60 (§3.14.7) — `AutoWield`'s
/// last gate, entirely **local**: no message is sent and none is waited for. It runs
/// after the *wielded by someone else* refusal and before the slot scan, and carries
/// exactly three refusals, tested in this order against the item's `_valid_locations`.
/// All three are silenced by `quiet` (`AutoWield`'s argument 3, so only `AutoSort`'s
/// call is quiet).
///
/// Refusal 2 is the "shield with a two-hander" §3.14.7's table used to name without
/// defining, and it is **asymmetric**: this is the shield-onto-a-wielded-weapon
/// direction and it is a hard stop. The mirror — a weapon onto a wielded shield — is
/// not a refusal at all; §3.14.5b's ready-slot branch makes the shield the
/// `blockingID` and the cascade stows it.
///
/// Its other caller is the paperdoll's cell hover, `gmPaperDollUI::OnItemListDragOver`
/// (`ui/panels.md` §6.20.4, A·R167), which asks it with `quiet = 1` on every cell: a
/// `Some` there is the reject verdict and its sentence is never printed.
pub fn auto_wield_is_legal(ctx: &Ctx<'_>, item: u32, valid: u32) -> Option<Plan> {
    // The object in the WEAPON-ready slot — all four bits are one element (§3.14.5b).
    let in_weapon_slot = ctx.blocker_in(WEAPON_READY_SLOT_LOC);

    // 1. ammunition against an incompatible launcher.
    if valid & MISSILE_AMMO_LOC != 0 {
        if let Some(w) = in_weapon_slot {
            let launcher = ctx.node(w).map(|n| n.weenie.ammo_type).unwrap_or(AMMO_NONE);
            let mine = ctx
                .node(item)
                .map(|n| n.weenie.ammo_type)
                .unwrap_or(AMMO_NONE);
            if launcher != AMMO_NONE && launcher != mine {
                return Some(Plan::refuse_naming(refusal::AMMO_INCOMPATIBLE, w));
            }
        }
    }
    // 2. a shield against a two-hander, a loaded launcher or a caster.
    if valid & SHIELD_LOC != 0 {
        if let Some(w) = in_weapon_slot {
            if blocks_use_of_shield(ctx, w) {
                return Some(Plan::refuse_naming(refusal::SHIELD_WITH_WEAPON, w));
            }
        }
    }
    // 3. a held item in combat, unless it is a caster. (`NONCOMBAT_COMBAT_MODE` is
    //    the wire's 1; the sentence names the ITEM, not the other object.)
    if valid & HELD_LOC != 0
        && ctx.combat_mode != NONCOMBAT_COMBAT_MODE
        && (ctx.facts.item_type)(item) & TYPE_CASTER == 0
    {
        return Some(Plan::refuse(refusal::CANNOT_HOLD_IN_COMBAT));
    }
    None
}

/// `CPlayerSystem::AutoWield(item, side, quiet_gate, allow_swap, allow_sort,
/// prefer_other_side)` @0x160A60 (§3.14.5) — scans the slots in the fixed order and
/// sends **one bit**, with the two named exceptions (the ready band, which sends
/// `_valid_locations & 0x3500000`, and the clothing tail, which can send the combined
/// `0x42`).
///
/// The scan's tail is **the ready slots** — `READY_SLOT_LOC`'s six bits, not just the
/// four of `WEAPON_READY_SLOT_LOC`; see [`READY_SLOT_TAIL`].
///
/// `allow_swap` is **argument 4** — the flag that silences the "you're already wearing
/// …" sentences *and arms the unblock cascade*. (A·R17 had it swapped with argument 5,
/// `allow_sort`, which is 0 at every call site in the image and whose `AutoSort`
/// fallback is therefore unreachable; that argument is not modelled here at all.) When
/// every candidate slot is occupied and `allow_swap` is set `AutoWield` does not
/// refuse: it stows the blocker and latches [`Blocked`], and the wield is retried when
/// the server confirms the stow — **the retry passes `allow_swap = 1` too**, so a
/// second blocker arms the latch again (§3.14.9, corrected by A·R19).
///
/// `prefer_other_side` is **argument 6**, read by the paired wrist / ring branch and
/// nowhere else: 1 lets the *other* side of the pair be tried when the asked-for side
/// holds a different item. §3.14.5's caller table passes 1 everywhere except
/// `gmPaperDollUI::AcceptDragObject` — which is the point, since a drop on a named
/// paperdoll cell means *that* cell.
///
/// **Its sentences are §3.14.1a's and no others**: every occupied slot of the scan
/// prints its own line as the scan passes it (unless `allow_swap`) — they ride the
/// result as [`Plan::preceding`] (the sigils' aetheria lines among them); the ready slots
/// have none. The clothing tail's shirt+pants collision prints whatever the flags; an item
/// another player wields prints *"The %s is being wielded by someone else"* (A·R511). The
/// cascade opens with *"Moving %s to your backpack"*.
pub fn auto_wield(
    ctx: &Ctx<'_>,
    item: u32,
    side: Side,
    allow_swap: bool,
    prefer_other_side: bool,
) -> Plan {
    let mut said = Vec::new();
    let plan = auto_wield_scan(ctx, item, side, allow_swap, prefer_other_side, &mut said);
    plan.after(said)
}

/// §3.14.1a's occupied-slot line for one of [`WIELD_SCAN`]'s singles. The sigils are
/// A·R511's table: each tested against its own bit only, after the cloak, before the head.
fn occupied_line(slot: u32) -> Option<&'static str> {
    Some(match slot {
        0x0000_8000 => refusal::WEARING_NECK,
        0x0400_0000 => refusal::WEARING_TRINKET,
        0x0800_0000 => refusal::WEARING_CLOAK,
        0x1000_0000 => refusal::AETHERIA_LYR,
        0x2000_0000 => refusal::AETHERIA_KOR,
        0x4000_0000 => refusal::AETHERIA_TEM,
        0x0000_0001 => refusal::WEARING_HELM,
        0x0000_0200 => refusal::WEARING_CHEST,
        0x0000_0400 => refusal::WEARING_ABDOMEN,
        0x0000_0800 => refusal::WEARING_UPPER_ARM,
        0x0000_1000 => refusal::WEARING_LOWER_ARM,
        0x0000_0020 => refusal::WEARING_HAND,
        0x0000_2000 => refusal::WEARING_UPPER_LEG,
        0x0000_4000 => refusal::WEARING_LOWER_LEG,
        0x0000_0100 => refusal::WEARING_FOOT,
        _ => return None,
    })
}

/// [`auto_wield`]'s body; `said` collects the occupied-slot lines in scan order.
fn auto_wield_scan(
    ctx: &Ctx<'_>,
    item: u32,
    side: Side,
    allow_swap: bool,
    prefer_other_side: bool,
    said: &mut Vec<Plan>,
) -> Plan {
    // No object: `AutoWield` has no sentence for it (§3.14.1a's list) — nothing.
    let Some(n) = ctx.node(item) else {
        return Plan::nothing();
    };
    // §3.14.1a 'When `AutoWield`'s own lines fire' step 3 — wielded by someone else:
    // `_wielderID` non-zero and not the player, nothing else read. Unless `quiet_gate`
    // (ours: `!allow_swap`, see below) the line prints; false either way.
    let wielder = n.weenie.wielder_id;
    if wielder != 0 && wielder != ctx.player() {
        return if allow_swap {
            Plan::refuse(refusal::WIELDED_BY_SOMEONE_ELSE)
        } else {
            Plan::nothing()
        };
    }
    let valid = n.weenie.valid_locations;
    // Step 4: no wieldable location ⇒ false, silent.
    if valid & 0x7FFF_FFFF == 0 {
        return Plan::nothing();
    }
    // §3.14.7's three LOCAL refusals run BEFORE the slot scan, and they REFUSE either
    // way — `quiet_gate` (argument 3) silences the sentence, not the refusal. It is 1
    // at exactly one call site, `AutoSort`'s, which is also the only one passing
    // `allow_swap = 0` (§3.14.5's table), so the one flag serves for both: a quiet
    // refusal sends nothing and says nothing.
    if let Some(refused) = auto_wield_is_legal(ctx, item, valid) {
        return if allow_swap { refused } else { Plan::nothing() };
    }
    let worn = ctx.inventory_mask();
    let wield = |bits: u32| {
        Plan::item(ItemAction::GetAndWieldItem {
            item: ObjectId(item),
            location: bits as i32,
        })
    };

    // The singles, in §3.14.5's order. §3.14.1a step 6: an occupied slot WRITES
    // `blockingID = that slot's item` and the scan continues to the next bit, so over
    // a multi-slot item the LAST occupied slot is the blocker the latch stows (item
    // DMSG4; this kept the first until then). Every arm below assigns for the same
    // reason — none keeps an earlier blocker.
    let mut blocking: Option<u32> = None;
    for &slot in WIELD_SCAN {
        if valid & slot == 0 {
            continue;
        }
        if worn & slot == 0 {
            return wield(slot);
        }
        blocking = ctx.blocker_in(slot);
        // §3.14.5: each occupied slot prints its own sentence — unless `allow_swap`.
        if !allow_swap {
            said.extend(occupied_line(slot).map(Plan::refuse));
        }
    }
    // The paired wrist / ring slots (§3.14.5, the pair bits, A·R80).
    //
    // **The LOW bit of each pair is LEFT** — `CInvSlotModule`'s constructor gives
    // `leftWristSlot` 0x10000 and `rightWristSlot` 0x20000, `leftRingSlot` 0x40000 and
    // `rightRingSlot` 0x80000, exactly as the PDB's `WRIST_WEAR_LEFT_LOC` /
    // `FINGER_WEAR_LEFT_LOC` names say. (This read the low bit as RIGHT until A·R80,
    // which put every left-side drop on the right hand.)
    //
    // **And the branch is keyed on the SLOT, not on the item's bits.** `valid & pair`
    // only decides WHICH PAIR is in play; the bit actually asked for is the side's own
    // `m_invLoc`, so a one-sided bracelet dropped on the right side is asked for
    // 0x20000 whichever wrist bit it happens to carry. That is why the inner test
    // below reads `worn` alone and never `valid & slot`.
    for pair in [WRIST_PAIR, RING_PAIR] {
        if valid & pair == 0 {
            continue;
        }
        let low = pair & pair.wrapping_neg();
        let high = pair & !low;
        let (primary, other) = match side {
            Side::Left => (low, high),
            Side::Right => (high, low),
        };
        if worn & primary == 0 {
            return wield(primary);
        }
        // Occupied. The other side is tried **only** when `prefer_other_side` is set
        // AND the primary holds a *different* item; otherwise the blocker is the
        // PRIMARY's item — not whatever the pair happens to hold first.
        let held = ctx.blocker_in(primary);
        if prefer_other_side && held != Some(item) && worn & other == 0 {
            return wield(other);
        }
        blocking = held;
        // *"…jewelry on both wrists."* / *"…on both hands."* — one sink for the pair.
        if !allow_swap {
            said.push(Plan::refuse(if pair == WRIST_PAIR {
                refusal::WEARING_WRISTS
            } else {
                refusal::WEARING_HANDS
            }));
        }
    }
    // §3.14.5b — the six ready slots, and they do NOT behave like the slots above
    // them. Three tests run, in this order, and the FIRST covers four `INVENTORY_LOC`
    // bits at once.
    //
    // The left-hand rewrite comes first: a *weapon* (`WEAPON_LOC` = melee | missile |
    // two-handed, and NOT `HELD_LOC`) dropped on `SLOT_SIDE_LEFT` becomes a
    // `SHIELD_LOC` candidate — the left hand IS the shield slot. This is the second
    // half of `ui/panels.md` §6.20.4's dual-wield gesture: the panel marks the drop
    // `SLOT_SIDE_LEFT`, and this line is what turns it into the `0x200000` the wire
    // carries.
    let mut candidate = valid;
    if candidate & WEAPON_LOC != 0 && side == Side::Left {
        candidate = SHIELD_LOC;
    }
    // Test 1 — the whole `WEAPON_READY_SLOT_LOC` band, as ONE element. `inventoryMask`
    // is tested against `0x3500000` exactly once and against `MELEE_WEAPON_LOC`,
    // `MISSILE_WEAPON_LOC`, `HELD_LOC` or `TWO_HANDED_LOC` NEVER — in either build.
    // That is the whole of A1 board defect 13: a client that tests the incoming item's
    // own bit finds `HELD_LOC` free while a two-hander is wielded, sends the wield bare
    // and is refused in silence. Retail takes the occupied path, nominates the wielded
    // weapon as the blocker, and swaps. (`ui/panels.md` §6.20.4 says the same thing
    // from the UI side: the four weapon locations land in one `weaponReadySlot`.)
    if candidate & WEAPON_READY_SLOT_LOC != 0 {
        if worn & WEAPON_READY_SLOT_LOC == 0 {
            // The band is free — but two other ready slots can still block it, and
            // both feed the cascade rather than refusing.
            let shield = ctx
                .blocker_in(SHIELD_LOC)
                .filter(|_| blocks_use_of_shield(ctx, item));
            let mine = ctx
                .node(item)
                .map(|n| n.weenie.ammo_type)
                .unwrap_or(AMMO_NONE);
            let ammo = (mine != AMMO_NONE)
                .then(|| ctx.blocker_in(MISSILE_AMMO_LOC))
                .flatten()
                .filter(|&a| ctx.node(a).map(|n| n.weenie.ammo_type) != Some(mine));
            match shield.or(ammo) {
                // A weapon onto a wielded shield is NOT a refusal (§3.14.7's
                // asymmetry): the shield becomes the blocker and the cascade stows it.
                Some(b) => blocking = Some(b),
                None => return wield(candidate & WEAPON_READY_SLOT_LOC),
            }
        } else if let Some(w) = ctx.blocker_in(WEAPON_READY_SLOT_LOC) {
            // Occupied: try to merge with whatever holds the band (two stacks of the
            // same throwable), else that item is the blocker — whatever it is.
            let merged = attempt_merge(ctx, item, w, true);
            if merged.gesture.is_some() {
                return merged;
            }
            blocking = Some(w);
        }
    }
    // Tests 2 and 3 — `SHIELD_LOC` then `MISSILE_AMMO_LOC`, each an ordinary one-bit
    // slot with its own single-bit test against `inventoryMask`, read off `candidate`
    // so the left-hand rewrite above reaches test 2. (A scan that stops at
    // `WEAPON_READY_SLOT_LOC` can never equip a shield or a quiver: that was A1 board
    // defect 12.)
    for slot in READY_SLOT_TAIL {
        if candidate & slot == 0 {
            continue;
        }
        if worn & slot == 0 {
            return wield(slot);
        }
        // `SHIELD_LOC` has no stack to merge into and falls straight to the blocker.
        let Some(b) = ctx.blocker_in(slot) else {
            continue;
        };
        if slot != MISSILE_AMMO_LOC {
            blocking = Some(b);
            continue;
        }
        // **The `MISSILE_AMMO_LOC` arm is NOT the weapon band's shape (§3.14.5b,
        // A·R80).** The merge runs first, as there; but when it fails the slot's
        // object is fetched and its **`_wcid`** compared with the incoming item's:
        //
        // - a **different** class (or the object does not resolve) → blocker, exactly
        //   as the band does, so the cascade stows it and re-wields;
        // - the **same** class → **no blocker is set**. Unless `quiet_gate`, the
        //   client prints *"You cannot wield more %s"* — the item's **plural** name —
        //   and falls to the tail, returning false.
        //
        // So a full quiver of the same arrows is a REFUSAL, not a swap. The old
        // reading latched a swap retail refuses: the band would have stowed the
        // quiver you were topping up.
        let merged = attempt_merge(ctx, item, b, true);
        if merged.gesture.is_some() {
            return merged;
        }
        // The `_wcid` identity is the caller's — this crate holds no directory —
        // and it is the SAME predicate `IsMergeAttemptLegal` step 6 uses, which is
        // why the merge above and this compare cannot disagree. "Or the object does
        // not resolve" folds into the different-class arm: `same_kind` answers false
        // for an id it cannot see.
        let same_class = ctx.node(b).is_some() && (ctx.facts.same_kind)(item, b);
        if same_class {
            // `quiet_gate` is argument 3, and §3.14.5's caller table sets it at
            // exactly one site — `AutoSort`'s, the same one that passes
            // `allow_swap = 0`. This crate carries the one flag for both (see the
            // `auto_wield_is_legal` note above), so a quiet refusal says nothing.
            return if allow_swap {
                Plan::refuse_plural(refusal::CANNOT_WIELD_MORE)
            } else {
                Plan::nothing()
            };
        }
        blocking = Some(b);
    }
    // The clothing tail (§3.14.1a, A·R511) — the second exception: shirt+pants can go on
    // together. Reached when nothing was sent and the item asks a `CLOTHING_LOC` bit.
    if valid & CLOTHING_LOC != 0 {
        let asks = |bit: u32| valid & bit != 0;
        let free = |bit: u32| worn & bit == 0;
        if asks(CHEST_WEAR_LOC) && asks(UPPER_LEG_WEAR_LOC) {
            if free(CHEST_WEAR_LOC) && free(UPPER_LEG_WEAR_LOC) {
                return wield(SHIRT_PANTS);
            }
            // Either taken: the line — gated by neither `quiet_gate` nor `allow_swap` —
            // and straight to the latch; this arm sets no `blockingID`.
            said.push(Plan::refuse(refusal::MUST_UNWIELD_SHIRT_PANTS));
        } else if asks(CHEST_WEAR_LOC) && free(CHEST_WEAR_LOC) {
            return wield(CHEST_WEAR_LOC);
        } else if asks(UPPER_LEG_WEAR_LOC) && free(UPPER_LEG_WEAR_LOC) {
            return wield(UPPER_LEG_WEAR_LOC);
        } else if asks(CLOAK_LOC) && free(CLOAK_LOC) {
            return wield(CLOAK_LOC);
        } else {
            // Silently: the shirt slot's item, else the pants slot's, else the cloak
            // slot's — each asked and taken. `blockingID =` is an assignment (§3.14.1a).
            let tail_blocker = [CHEST_WEAR_LOC, UPPER_LEG_WEAR_LOC, CLOAK_LOC]
                .into_iter()
                .filter(|&bit| asks(bit) && !free(bit))
                .find_map(|bit| ctx.blocker_in(bit));
            if tail_blocker.is_some() {
                blocking = tail_blocker;
            }
        }
    }

    match (blocking, allow_swap) {
        // §3.14.9 step 1: the client never stows the thing it is trying to wield. The
        // arm returns a bare `false` — no message, no gesture.
        (Some(b), true) if b == item => Plan::nothing(),
        // The unblock cascade: stow the blocker, latch, retry on the server's answer.
        (Some(b), true) => {
            // §3.14.9 step 3: `AttemptToPlaceInContainer(blockingID, playerID, 0, 1, 0)`
            // — the PLAYER is the destination, and step 4 stores that player id as
            // `blockingDestID` whichever pack the resolver actually picked.
            //
            // §3.14.1a: the cascade opens with *"Moving %s to your backpack"* (the
            // blocker). Stow accepted ⇒ that line; refused ⇒ the refusing resolver's own
            // line first, then the joined *"… - cannot unwield the %s"*, no latch
            // (`ResetUnblocking`).
            let mut plan = attempt_to_place_in_container(ctx, b, ctx.player(), 0, true, 0);
            if plan.gesture.is_some() {
                plan.blocked = Some(Blocked {
                    item,
                    blocking: b,
                    dest: ctx.player(),
                    side,
                });
                plan.message = Some(refusal::MOVING_TO_BACKPACK);
                plan.subject = Some(b);
                plan.subject_plural = false;
                plan.subject2 = None;
                plan.chat_type = Some(refusal::STRING_INFO_TYPE);
                plan
            } else {
                let first = plan.message.is_some().then_some(plan);
                Plan::refuse_naming2(refusal::MOVING_CANNOT_UNWIELD, Some(b), b)
                    .after(first.into_iter().collect())
            }
        }
        // Without `allow_swap` the occupied-slot lines already printed as the scan passed
        // each slot (`said`), and the tail's shirt+pants line where it fired; `AutoWield`
        // has no other sentence here (§3.14.1a) — the ready slots print nothing.
        (Some(_), false) | (None, _) => Plan::nothing(),
    }
}

/// `AutoSort`'s wield gate (§3.14.5): `0x7EFF8000`, which omits `HELD_LOC 0x01000000`.
pub const AUTO_SORT_WIELD_BAND: u32 = 0x7EFF_8000;

/// `CPlayerSystem::AutoSort(item, allow_wield, quiet)` @0x1609A0 (§3.14.5) — the
/// auto-equip-else-stow cascade the pick-up actions use.
pub fn auto_sort(ctx: &Ctx<'_>, item: u32, allow_wield: bool) -> Plan {
    let coverage = ctx
        .node(item)
        .map(|n| n.weenie.valid_locations)
        .unwrap_or(0);
    let mut worn_text = Plan::nothing();
    if coverage & WEAR_BAND != 0 {
        let (plan, already_worn) = auto_wear_flagged(ctx, item, false);
        // §3.14.5d: a sent wear is the answer, and a failed `AutoWear` whose flag came
        // back non-zero ends the cascade before `AutoWield` and `PlaceInBackpack`. A
        // flag-0 failure has printed its sentence and falls through.
        if plan.gesture.is_some() || already_worn {
            return plan;
        }
        worn_text = plan;
    }
    let mut next = auto_sort_tail(ctx, item, coverage, allow_wield);
    if next.message.is_none() {
        next.message = worn_text.message;
        next.subject = worn_text.subject;
    }
    next
}

/// [`auto_sort`] after the wear arm: the wield gate `_valid_locations & 0x7EFF8000` —
/// `HELD_LOC 0x01000000` excluded, so a torch or a wand is never auto-wielded — then the
/// stow of an item not already owned.
fn auto_sort_tail(ctx: &Ctx<'_>, item: u32, coverage: u32, allow_wield: bool) -> Plan {
    if allow_wield && coverage & AUTO_SORT_WIELD_BAND != 0 {
        // §3.14.5's argument table: `AutoSort` is the ONE call site that passes
        // `allow_swap = 0` — a pick-up never stows what is already on the doll, it
        // prints the "you're already wearing …" sentence and stops.
        // §3.14.5's caller table: `AutoSort` passes side 2, quiet 1, allow_swap 0,
        // allow_sort 0, **prefer_other_side 1**.
        return auto_wield(ctx, item, Side::Right, false, true);
    }
    if !ctx.owned_by_player(item) {
        return place_in_backpack(ctx, item, false);
    }
    Plan::nothing()
}

/// `ItemHolder::AttemptPlaceIn3D(item, target, allow_ground)` @0x188600 — §3.14.3, the
/// drop-onto-the-3D-view resolver, and the home of four gestures that look nothing like
/// "drop". `target` is whatever the cursor was over; 0 is empty ground.
pub fn attempt_place_in_3d(ctx: &Ctx<'_>, item: u32, target: u32, allow_ground: bool) -> Plan {
    // 1. the item must exist — no sentence of §3.14.1a's for it: nothing.
    if !ctx.exists(item) {
        return Plan::nothing();
    }
    // 2. dropping an item on your own body is "put it away", not a drop.
    if target == ctx.player() {
        return place_in_backpack(ctx, item, false);
    }
    // 3 / 4.
    if !ctx.owned_by_player(item) {
        return Plan::refuse(refusal::MUST_PICK_UP);
    }
    if ctx.trading(item) {
        return Plan::refuse(refusal::TRADING_CANNOT_DROP);
    }
    // 5. with a target, in this exact order.
    if target != 0 {
        // 5.1 a stack lands on a compatible stack.
        let merged = attempt_merge(ctx, item, target, true);
        if merged.gesture.is_some() {
            return merged;
        }
        let bitfield = ctx.bitfield(target);
        // 5.2 a vendor.
        if Flags::vendor(bitfield) {
            return if ctx.split.is_partial(item) {
                Plan::refuse(refusal::SPLIT_BEFORE_SELLING)
            } else {
                Plan::send(Gesture::SellToVendor {
                    vendor: target,
                    item,
                })
            };
        }
        // 5.3 a player, with the trade option on. A player is a creature that is not
        // the local player and is not in the player's own inventory.
        let creature = ctx.facts.is_creature(target);
        if ctx.drag_on_player_opens_trade && creature && is_player(ctx, target) {
            return Plan::send(Gesture::OfferTrade { target, item });
        }
        // 5.4 any other creature: a give.
        if creature {
            let stack = ctx.node(item).map(|n| n.weenie.stack_size).unwrap_or(1);
            return Plan::item(ItemAction::GiveObjectRequest {
                target: ObjectId(target),
                object: ObjectId(item),
                amount: ctx.split.amount_for(item, stack) as i32,
            });
        }
        // 5.5 an open ground container.
        if ctx.is_container(target) {
            // §3.14.1a: `%s` = the dropped-on container.
            if Flags::openable(bitfield) == Some(false) {
                return Plan::refuse_naming(refusal::IS_LOCKED, target);
            }
            if target != ctx.ground_object {
                return Plan::refuse_naming(refusal::MUST_OPEN_FIRST, target);
            }
            return attempt_to_place_in_container(ctx, item, target, 0, true, 0);
        }
        // 5.6 nothing matched.
        if !allow_ground {
            // The item, then the target.
            return Plan::refuse_naming2(refusal::CANNOT_GIVE, None, target);
        }
    }
    // 6. the ground drop.
    if !ctx.on_ground {
        return Plan::refuse(refusal::NOT_IN_MID_AIR);
    }
    if ctx.split.is_partial(item) {
        return Plan::item(ItemAction::StackableSplitTo3D {
            stack: ObjectId(item),
            amount: ctx.split.size as i32,
        });
    }
    // Retail refuses to re-drop an item that is already lying in the world.
    if ctx
        .node(item)
        .is_some_and(|n| n.position_state() == crate::enums::PositionState::In3dView)
    {
        return Plan::refuse(refusal::MOVE_CANCELLED);
    }
    Plan::item(ItemAction::DropItem {
        item: ObjectId(item),
    })
}

// -------------------------------------------------------------------------------------
// §3.15 — using an item: `DetermineUseResult` and the auto-equip path (A·R17)
// -------------------------------------------------------------------------------------

/// The three `ITEM_TYPE` bits §3.15 tests by value (`types/enums.md` §5.1 supplies the
/// names): a caster is code 3's second wield-on-use test, a tinkering tool is code 6,
/// and a gameboard — the enum's sign bit — is code 7.
pub const TYPE_CASTER: u32 = 0x0000_8000;
pub const TYPE_TINKERING_TOOL: u32 = 0x2000_0000;
pub const TYPE_GAMEBOARD: u32 = 0x8000_0000;

/// The three wear bands code 4 tests, in the spec's own order: `ARMOR_LOC`,
/// `CLOTHING_LOC` and `JEWELRY_LOC`.
pub const USE_WEAR_BANDS: [u32; 3] = [0x0000_7E00, CLOTHING_LOC, 0x7C0F_8000];

/// `ITEM_USEABLE`'s rungs (§3.15.4). The word is **two 16-bit bands** — the low half
/// says how the item may be used as a SOURCE, the high half as a TARGET — and the
/// enum's own composite names spell the layout out: `USEABLE_SOURCE_CONTAINED_TARGET_
/// SELF_OR_CONTAINED` is `0xA0008` = source `CONTAINED`, target `SELF | CONTAINED`.
/// That is a healing kit, and it is why `ui/panels.md` §6.23's self-target gesture
/// works at all.
pub const USEABLE_NO: u32 = 0x1;
pub const USEABLE_SELF: u32 = 0x2;
pub const USEABLE_WIELDED: u32 = 0x4;
pub const USEABLE_CONTAINED: u32 = 0x8;
pub const USEABLE_VIEWED: u32 = 0x10;
pub const USEABLE_REMOTE: u32 = 0x20;
pub const USEABLE_OBJSELF: u32 = 0x80;
/// `USEABLE_TARGET_MASK` — the whole high band.
pub const USEABLE_TARGET_MASK: u32 = 0xFFFF_0000;

/// `ItemUses` (§3.15.4) — a wrapper over `PublicWeenieDesc._useability` that is
/// nothing but bit tests.
///
/// **`IsUseable()` is `~bits & 1`**: bit 0 is `USEABLE_NO`, so an item is useable when
/// that bit is **clear**, not when the word is non-zero. This client read it the other
/// way until A10 and code 1 was therefore never reached for anything whose descriptor
/// omitted the field.
///
/// [The one thing not settled: **what `_useability` is when the PWD omits the field**.
/// `messages-inbound.md` §3.7.5 lists it as optional (`header & 0x10`) and states no
/// default; this crate stores 0, which under §3.15.4's rule reads as *useable*. That
/// matches the accessor as specced and is the harmless direction — the ladder's own
/// gates still refuse, and the server answers a use it disagrees with. Recorded as an
/// RE gap in `client/BACKLOG.md`.]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ItemUses(pub u32);

impl ItemUses {
    /// `IsUseable()` — `~bits & 1`.
    pub fn is_useable(self) -> bool {
        self.0 & USEABLE_NO == 0
    }
    /// `IsUseable_Targeted()` — `bits >> 16`, the whole target band.
    pub fn is_useable_targeted(self) -> bool {
        self.0 & USEABLE_TARGET_MASK != 0
    }
    /// `IsUseable_SelfTarget()` — `(bits >> 16) & USEABLE_SELF`.
    pub fn is_useable_self_target(self) -> bool {
        (self.0 >> 16) & USEABLE_SELF != 0
    }
    /// `GetLeastLimitedSourceUse()` — the first of `REMOTE`, `VIEWED`, `CONTAINED`,
    /// `WIELDED`, else `bits & USEABLE_SELF`.
    pub fn least_limited_source_use(self) -> u32 {
        Self::ladder(self.0 & 0xFFFF, false)
    }
    /// `GetLeastLimitedTargetUse()` — the same ladder over the shifted-down target
    /// band, with `USEABLE_OBJSELF` as the last rung.
    pub fn least_limited_target_use(self) -> u32 {
        Self::ladder(self.0 >> 16, true)
    }
    fn ladder(band: u32, objself: bool) -> u32 {
        for rung in [
            USEABLE_REMOTE,
            USEABLE_VIEWED,
            USEABLE_CONTAINED,
            USEABLE_WIELDED,
        ] {
            if band & rung != 0 {
                return rung;
            }
        }
        if objself && band & USEABLE_OBJSELF != 0 {
            return USEABLE_OBJSELF;
        }
        band & USEABLE_SELF
    }
}

/// `ItemHolder::DetermineUseResult(object)` @0x188460's domain (§3.15) — "the client's
/// whole answer to *what does double-clicking this do?*".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseResult {
    /// 0 — nothing applies.
    Nothing,
    /// 1 — the object's `_useability` says it is useable. The use itself is sent by
    /// `ItemHolder::UseObject`, not by the switch.
    Useable,
    /// 2 — **stow it** (§3.15.1): loose, or in the open ground container, or
    /// **wielded by the player**, and not a non-component container ⇒
    /// `PlaceInBackpack(item, false)`.
    ///
    /// This is the answer A·R17 read as "a loose container" and A·R21 corrected. It is
    /// not one arm of the classification at all — it is what falls out of the four
    /// gates in `DetermineUseResult`'s preamble, and the edge an ordinary weapon takes
    /// is gate 4's no-capacity fallthrough. **Retail's unequip is this code**: a
    /// wielded item answers 2, `UsingItem` stows it, and an ordinary `0x0019` goes out.
    Stow,
    /// 3 — wield it in the main hand ⇒ `AutoWield(item, RIGHT, 0, 1, 0, 1)`.
    WieldRight,
    /// 4 — wearable in a band it is not in ⇒ `AutoSort(item, allow_wield = 1)`.
    Wearable,
    /// 5 — another player ⇒ open trade negotiations.
    Player,
    /// 6 — `TYPE_TINKERING_TOOL` ⇒ the salvage panel (a **local** notice).
    Salvage,
    /// 7 — a gameboard you do not own ⇒ `BeginGame` (a local notice; `ui/panels.md`
    /// §6.12's minigame lamp lights here, before any round trip).
    MiniGame,
    /// 8 — as 3, but `BF_WIELD_LEFT` is set ⇒ the off-hand. Codes 3 and 8 are **one**
    /// branch computing `3 + (BF_WIELD_LEFT ? 5 : 0)`, which is why the off-hand
    /// answer is 8 and not 4.
    WieldLeft,
}

impl UseResult {
    /// The numeric code, so a caller can print or gate on §3.15's own domain.
    pub fn code(self) -> u8 {
        match self {
            UseResult::Nothing => 0,
            UseResult::Useable => 1,
            UseResult::Stow => 2,
            UseResult::WieldRight => 3,
            UseResult::Wearable => 4,
            UseResult::Player => 5,
            UseResult::Salvage => 6,
            UseResult::MiniGame => 7,
            UseResult::WieldLeft => 8,
        }
    }
}

/// The two **local** notices `UsingItem` raises instead of a message, plus the trade
/// open — which is a message, but `CM_Trade`'s, not `CM_Inventory`'s, so it is routed
/// by the caller exactly as [`Gesture::SellToVendor`] and [`Gesture::OfferTrade`] are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseNotice {
    /// Code 5 — `ClientTradeSystem::AttemptToOpenTradeNegotiations(target)`
    /// (`net/messages-outbound.md` §3.17: gated on peace mode, sends `0x01F6`).
    OpenTrade(u32),
    /// Code 6 — `CM_Inventory::SendNotice_OpenSalvagePanel(item)`.
    OpenSalvagePanel(u32),
    /// Code 7 — `CM_Game::SendNotice_BeginGame(item)`.
    BeginGame(u32),
}

/// `CPlayerSystem::UsingItem(object, …)` @0x162F70's whole answer: the code it
/// classified on, the §3.14 resolver plan the switch ran (codes 2/3/4/8), the local
/// notice it raised (5/6/7), and the two things §3.15 does **after** the switch
/// regardless of the code.
#[derive(Debug, Clone, PartialEq)]
pub struct UseOutcome {
    pub code: UseResult,
    pub plan: Plan,
    pub notice: Option<UseNotice>,
    /// Post-switch 1: the object is owned by the player and is a container, so
    /// `CM_UI::SendNotice_OpenContainedContainer(object)` opens its pack view.
    pub open_pack: Option<u32>,
    /// Post-switch 2: the object is useable but **not** target-useable, is a
    /// container, and is **not** owned by the player — `AttemptSetGroundObject`. This
    /// is the "double-click a chest on the floor" path.
    pub set_ground: Option<u32>,
}

impl UseOutcome {
    /// §3.15's post-switch 3: "`UsingItem` returns whether anything at all was done."
    pub fn did_something(&self) -> bool {
        !self.plan.is_empty()
            || self.notice.is_some()
            || self.open_pack.is_some()
            || self.set_ground.is_some()
    }
}

/// `DetermineUseResult`'s preamble — **§3.15.1, the stow TEST**, and the whole of it.
///
/// A·R17 read this as a filter in front of the eight-code table and gave code 2 to
/// containers; **both halves were backwards** (A·R21). The body is four gates in a row,
/// each jumping to one shared *classify* block on failure, and **falling off the end of
/// all four is `MOV AX, 2`** — so the preamble does not gate an arm of the table, it
/// *is* the answer. The edge an ordinary weapon takes is gate 4's no-capacity
/// fallthrough, which is precisely the one A·R17 missed.
///
/// | # | Gate | Falls through when |
/// |---|---|---|
/// | 1 | `_containerID != 0` **or** `BF_STUCK` | neither contained nor stuck — gate 2 is then SKIPPED |
/// | 2 | (only when 1 fired) `groundObject != 0` **and** `_containerID == groundObject` | it is inside the open ground container |
/// | 3 | `_wielderID == 0` **or** `_wielderID == player` | nobody ELSE wields it — **including the case where YOU do** |
/// | 4 | `BF_REQUIRES_PACKSLOT` or either capacity non-zero ⇒ `IsComponentPack()` | it is not a container at all, or it is a component pouch |
///
/// So the objects that answer 2 are exactly: a loose object in the world (double-click
/// to pick it up), an object inside the open ground container (double-click to take
/// it), **an object the player is wielding** (double-click to *unequip* it), and a
/// component pouch. A real container you do not have open fails gate 4; an item in one
/// of your own packs fails gate 2.
fn stow_test(ctx: &Ctx<'_>, item: u32) -> bool {
    let Some(n) = ctx.node(item) else {
        return false;
    };
    let w = n.weenie;
    // Gate 1 — and note the shape: when it does NOT fire, gate 2 is skipped entirely.
    if w.container_id != 0 || Flags::stuck(ctx.bitfield(item)) == Some(true) {
        // Gate 2.
        if !(ctx.ground_object != 0 && w.container_id == ctx.ground_object) {
            return false;
        }
    }
    // Gate 3.
    if w.wielder_id != 0 && w.wielder_id != ctx.player() {
        return false;
    }
    // Gate 4.
    if ctx.bitfield(item) & bf::REQUIRES_PACKSLOT != 0
        || w.items_capacity != 0
        || w.containers_capacity != 0
    {
        return is_component_pack(ctx, item);
    }
    true
}

/// §3.15.1 gate 4's "component pack" — **data, not a flag**:
/// `ACCWeenieObject::IsComponentPack` @0x188400 hashes the object's `_wcid` into the
/// values of `0x27000003` (`ComponentPacks`), so it is exactly `_wcid ∈ {15268, 15269,
/// 15270, 15271, 43173}` — the four school pouches and the Void pouch (item IM1).
fn is_component_pack(ctx: &Ctx<'_>, item: u32) -> bool {
    ctx.node(item)
        .is_some_and(|n| matches!(n.weenie.wcid, 15268 | 15269 | 15270 | 15271 | 43173))
}

/// `ItemHolder::DetermineUseResult(object)` @0x188460 (§3.15) — the eight-code
/// classification, and the **third** way an item gets equipped, after the paperdoll
/// drop (`ui/panels.md` §6.20.4) and the pick-up cascade (§3.14.5).
///
/// The body is [`stow_test`]'s four gates **first** — falling through all four is code
/// **2** and nothing else runs — and only a gate failure reaches the classify block
/// below. That ordering is not a choice: §3.15.1 reads it out of the branch layout of
/// both images, and it is what makes a hotbar key on a wielded item unequip it.
///
/// **The classify block's test order was a client reading; A·R80 CONFIRMED it** — §3.15's own
/// paragraph now states the body's order and the reading was right where it mattered.
/// Two of the seven overlap in practice (a wand is both `TYPE_CASTER`, code 3, and
/// `_useability`-useable, code 1), and code 1 is tested **last**, which is what makes
/// §3.15's headline hold: using a wieldable equips it rather than emitting a generic
/// use.
///
/// One refinement the spec adds and this does not take: in the body **5 comes after
/// 1**, not first — a player object that answered useable would classify 1 and never
/// open trade. §3.15 says the client's order "is observably equivalent on retail data
/// and may stay", because every one of the 3,165 player `ObjectCreate`s in the sample
/// carries `_useability = 1 USEABLE_NO`, so arm 1 cannot fire for a player. It stays,
/// and the difference is recorded rather than silently absorbed.
pub fn determine_use_result(ctx: &Ctx<'_>, item: u32) -> UseResult {
    let Some(n) = ctx.node(item) else {
        return UseResult::Nothing;
    };
    let w = n.weenie;
    let kind = (ctx.facts.item_type)(item);
    let owned = ctx.owned_by_player(item);

    // §3.15.1 — the preamble, and it comes FIRST. Four gates, and falling off the end
    // of all four is `MOV AX, 2`.
    if stow_test(ctx, item) {
        return UseResult::Stow;
    }

    // --- the classify block ------------------------------------------------------
    // 5 — another player. Tested first because a player object satisfies none of the
    // others (it is neither owned by you nor wearable) and it is the one arm keyed on
    // an identity rather than on a property.
    if is_player(ctx, item) {
        return UseResult::Player;
    }
    // 3 / 8 — one branch: `3 + (BF_WIELD_LEFT ? 5 : 0)`.
    let wields_on_use =
        w.combat_use != 0 || kind & TYPE_CASTER != 0 || ctx.bitfield(item) & bf::WIELD_ON_USE != 0;
    if owned && wields_on_use && w.wielder_id != ctx.player() {
        return if ctx.bitfield(item) & bf::WIELD_LEFT != 0 {
            UseResult::WieldLeft
        } else {
            UseResult::WieldRight
        };
    }
    // 4 — owned and wearable in a band it is not currently in.
    if owned
        && USE_WEAR_BANDS
            .iter()
            .any(|&band| w.valid_locations & band != 0 && w.location & band == 0)
    {
        return UseResult::Wearable;
    }
    // 6 — owned, a tinkering tool.
    if owned && kind & TYPE_TINKERING_TOOL != 0 {
        return UseResult::Salvage;
    }
    // 7 — not owned, and the type's sign bit (a gameboard).
    if !owned && kind & TYPE_GAMEBOARD != 0 {
        return UseResult::MiniGame;
    }
    // 1 — last: every arm above is a *specific* answer, and a great many of those
    // objects are `_useability`-useable as well.
    if ItemUses(w.useability).is_useable() {
        return UseResult::Useable;
    }
    UseResult::Nothing
}

/// `CPlayerSystem::UsingItem(object, used, suppress_classification)` @0x162F70 (§3.15) —
/// the switch over [`determine_use_result`], plus the three things that happen after it
/// regardless of the code.
///
/// **None of the eight codes sends a `CM_Inventory` message by itself**: cases 2/3/4/8
/// all go through §3.14's resolvers, which is where the wire traffic is decided. The
/// `0x0036 Use` / `0x0035 UseWithTarget` of `net/messages-outbound.md` §3.8.5 comes out
/// of `ItemHolder::UseObject`, not out of here.
///
/// `suppress_classification` is the THIRD argument, tested first (§3.15.3, A·R483):
/// non-zero jumps to the jump table's default label — the switch is skipped (codes 0 / 1
/// behaviour; `DetermineUseResult` is never consulted) and only the post-switch steps
/// run. `UseObject` passes its own `arg3` through at all three of its calls (item USE3),
/// so the two `arg3 = 1` callers of §3.15.2 never re-classify a sent use.
pub fn using_item(ctx: &Ctx<'_>, item: u32, suppress_classification: bool) -> UseOutcome {
    let (code, plan, notice) = if suppress_classification {
        (UseResult::Nothing, Plan::nothing(), None)
    } else {
        let code = determine_use_result(ctx, item);
        let (plan, notice) = match code {
            UseResult::Nothing | UseResult::Useable => (Plan::nothing(), None),
            UseResult::Stow => (place_in_backpack(ctx, item, false), None),
            // `AutoWield(item, SIDE, 0, 1, 0, 1)`. Argument **4** is the one that matters
            // and it is `allow_swap = 1` (§3.14.5's caller table, A·R19) — so a use DOES
            // arm §3.14.9's unblock cascade: using a weapon while the hand is full stows
            // the blocker and retries, which is what "using a wieldable equips it" means
            // in practice. (`allow_sort`, argument 5, is 0 at every call site in the
            // image; this crate's `auto_wield` takes the swap flag, not the sort one.)
            UseResult::WieldRight => (auto_wield(ctx, item, Side::Right, true, true), None),
            UseResult::WieldLeft => (auto_wield(ctx, item, Side::Left, true, true), None),
            UseResult::Wearable => (auto_sort(ctx, item, true), None),
            UseResult::Player => (Plan::nothing(), Some(UseNotice::OpenTrade(item))),
            UseResult::Salvage => (Plan::nothing(), Some(UseNotice::OpenSalvagePanel(item))),
            UseResult::MiniGame => (Plan::nothing(), Some(UseNotice::BeginGame(item))),
        };
        (code, plan, notice)
    };
    let w = ctx.node(item).map(|n| n.weenie).unwrap_or_default();
    let owned = ctx.owned_by_player(item);
    let is_container = ctx.is_container(item);
    UseOutcome {
        code,
        plan,
        notice,
        open_pack: (owned && is_container).then_some(item),
        // "useable but NOT target-useable" — §3.15.4's two accessors, not the raw
        // word and not `_targetType` (which is the type GATE §6.23.5 row 7 reads).
        set_ground: {
            let uses = ItemUses(w.useability);
            (uses.is_useable() && !uses.is_useable_targeted() && is_container && !owned)
                .then_some(item)
        },
    }
}

/// Is this object another *player*? §3.14.3 step 5.3 and §3.15 code 5 both say "a
/// player" and name no predicate; §3.14.10's `BitfieldIndex` table now supplies one —
/// `BF_PLAYER 0x8` is the wire's own statement that the object is a player, so the
/// creature heuristic this used to make is no longer needed.
///
/// [The bit and its name are CONFIRMED (§3.14.10); the join `IsPlayer` ⇔ `BF_PLAYER` is
/// STATED by `ui/panels.md` §6.9.4 (A·R50). The creature test is kept as a fallback for a descriptor that carries no
/// bitfield at all, which is where the old reading was right.]
fn is_player(ctx: &Ctx<'_>, target: u32) -> bool {
    if target == ctx.player() {
        return false;
    }
    match ctx.node(target) {
        Some(_) if ctx.bitfield(target) != 0 => ctx.bitfield(target) & bf::PLAYER != 0,
        _ => ctx.facts.is_creature(target),
    }
}

// --- §3.15.3 the use ladder, and §6.23's target mode ----------------------------------

/// `Target_Mode` (`ui/panels.md` §6.23) — `ClientUISystem::targetMode` `+0x2C`, the
/// one-word UI state that reinterprets the **next** object the player picks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetMode {
    #[default]
    None,
    Use,
    Examine,
    /// The mode with exactly ONE setter image-wide: `ItemHolder::UseObject` on a
    /// target-useable item used with **no selection** (§6.23.1). It also stores
    /// `ItemHolder::targetingObject` and prints *"Choose a target for the %s"*.
    UseTarget,
}

/// §3.15.3 step 7's three confirmation dialogs (`ui/panels.md` §6.19's family).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UseConfirm {
    /// `BF_PKSWITCH 0x400`.
    PkAltar,
    /// `BF_NPKSWITCH 0x800`.
    NpkAltar,
    /// `BF_VOLATILE_RARE 0x10000000`, and **only** when
    /// `PlayerModule::ConfirmVolatileRareUse` is on.
    VolatileRare,
}

/// §3.15.3 step 1's floor: `net/messages-outbound.md` §3.8.10 — `ItemHolder::UseObject`
/// "additionally enforces a **0.2 s** minimum between uses (`m_timeLastUsed`)".
pub const USE_FLOOR: f64 = 0.2;

/// `ItemHolder::m_timeLastUsed` — the ONE owner of the 0.2 s use floor (item USE2).
///
/// `net/messages-outbound.md` §3.8.10 puts the floor in `ItemHolder::UseObject` — on top of
/// the §3.8.10 send gate, which has no clock — and `world/inventory.md` §3.15.3 step 1 is
/// where the ladder reads it: *"a 0.2 s throttle on `ItemHolder::m_timeLastUsed`
/// (`Timer::cur_time`); a use inside it is dropped silently"*. [`use_object`] is its only
/// reader and its only writer; the caller holds the value across calls and nothing else
/// touches it. The stamp is written where step 1 is passed: the §'s step 6 / step 7 lists
/// every action of the two sends (the message, `IncrementBusyCount`, `UsingItem`, the line)
/// and no stamp is among them, so the write is step 1's own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UseClock {
    /// `m_timeLastUsed`: the `Timer::cur_time` of the last use that passed step 1.
    pub time_last_used: f64,
}

impl UseClock {
    /// No use yet — the floor cannot hold before the first use.
    pub const fn new() -> UseClock {
        UseClock {
            time_last_used: f64::NEG_INFINITY,
        }
    }

    /// Step 1 — `cur_time − m_timeLastUsed < 0.2` → `true` (the use is dropped, the stamp
    /// stands); otherwise the stamp is `cur_time` and the use goes on down the ladder.
    pub fn throttled(&mut self, cur_time: f64) -> bool {
        if cur_time - self.time_last_used < USE_FLOOR {
            return true;
        }
        self.time_last_used = cur_time;
        false
    }
}

impl Default for UseClock {
    fn default() -> UseClock {
        UseClock::new()
    }
}

/// Everything §3.15.3's ladder consults that is not the object model: this call's clock,
/// the send gate, the open vendor, the selection, and the one PlayerModule option.
#[derive(Debug, Clone, Copy, Default)]
pub struct UseGate {
    /// Step 1 — this call's `Timer::cur_time`, read against the caller's [`UseClock`].
    pub cur_time: f64,
    /// Step 2 — `ACCWeenieObject::IsPlayerReadyToMakeInventoryRequest(0)` said no
    /// (§3.8.10's gate), and this is the line the GATE printed for it at `0x1A` — the
    /// argument is the literal 0, §3.14.1's not-quiet value — [`refusal::ONE_AT_A_TIME`]
    /// (a request outstanding) or [`refusal::WHILE_ATTACKING`], chosen as §3.8.10 chooses.
    /// `None`: ready. The caller feeds it from the session's real gate state (item USE3).
    pub not_ready: Option<&'static str>,
    /// Step 3 — `ClientUISystem::vendorID` (`+0x20`): the open vendor, stored by every
    /// `0x0062` (`messages-inbound.md` §3.16.4 step 2) and zeroed by `CloseVendor`,
    /// `SetGroundObject`, `CleanUpGameUI` and `OnEndCharacterSession` (`panels.md`
    /// §6.6.3); an object whose `_containerID` is it is shop stock and cannot be used.
    /// 0: no vendor open, the test is skipped.
    pub open_vendor: u32,
    /// `ACCWeenieObject::selectedID` when the caller passed `use_selection = 1`
    /// (§6.21's `SelectionUseSelected`). `None` is the no-selection case, which is
    /// what enters [`TargetMode::UseTarget`].
    pub selection: Option<u32>,
    /// `PlayerModule::ConfirmVolatileRareUse` (§3.15.3 step 7).
    pub confirm_volatile_rare: bool,
}

/// `ItemHolder::UseObject(object, use_selection, suppress_classification)` @0x188A80 —
/// §3.15.2's forwarding gate and then §3.15.3's ladder, as one answer.
#[derive(Debug, Clone, PartialEq)]
pub enum UseStep {
    /// §3.15.2a — the classification answered **2…7** and `UsingItem` ran it. The
    /// local answer REPLACES the message: the forward arm is eleven instructions
    /// ending in `RET`, it contains no send, and the two senders in the function are
    /// called from code it never reaches. The range is exactly 2…7, as two compares
    /// onto one label — **code 8 is outside it** and rides after the Use instead
    /// (see [`UseStep::Send`]). The flag is computed first, but its TEST sits between
    /// refusals 3 and 4 of the ladder (§3.15.2a's first corollary): steps 1–3 — the 0.2 s
    /// floor among them — run for every code.
    Classified(UseOutcome),
    /// Step 0 / step 1 / step 3 — dropped with no sentence and no traffic.
    Dropped(&'static str),
    /// Step 2 — `IsPlayerReadyToMakeInventoryRequest(0)` refused: the GATE prints its
    /// own line (carried here; type `0x1A`, §3.8.10's two sinks) and `UseObject` returns
    /// with no line of its own and nothing sent; the step-1 stamp stands. Because this
    /// precedes steps 3–8, with a request outstanding none of the 2…7 forward, target
    /// mode, the confirmations or the refusals is reachable (A·R483).
    NotReady(&'static str),
    /// Step 4 / step 5 — a refusal the client prints itself.
    Refused { message: &'static str, subject: u32 },
    /// Step 6 with no selection — enter [`TargetMode::UseTarget`] on this object and
    /// print *"Choose a target for the %s"*. Nothing goes on the wire.
    EnterTargetMode,
    /// Step 6 **with** a selection — `UseObject` skips the mode entirely: the §6.23.5
    /// gate (its refusals and its narration), then `0x0035 UseWithTarget {item,
    /// selectedID}` on the spot (§6.23.1), `IncrementBusyCount`, and §3.15.2a's shared
    /// tail `UsingItem(object, 1, arg3)` — the targeted branch *falls through* into the
    /// forward arm (A·R483). `tail` is that call's answer, applied by the caller after
    /// the send (the post-switch steps; a code-8 targeted item wields left).
    UseWithTarget { target: u32, tail: UseOutcome },
    /// Step 7 — a confirmation stands in front of the send.
    Confirm(UseConfirm),
    /// Step 7 — `CM_Inventory::Event_UseEvent(object)` = **`0x0036`**, then
    /// `IncrementBusyCount` and **`UsingItem(object, 1, arg3)`**, whose outcome rides
    /// along here.
    ///
    /// The only codes that reach this rung are 0, 1 and 8, and **code 8 acts**:
    /// §3.15.2 CORRECTED (A·R80) — the useable arm sends the `0x0036` and then
    /// `UsingItem` re-classifies, whose entry for 8 is `AutoWield(item,
    /// SLOT_SIDE_LEFT, 0, 1, 0, 1)`. A useable `BF_WIELD_LEFT` item is used *and*
    /// wielded left in one gesture, so this outcome's **plan is carried**, not
    /// blanked. (It read "uses rather than wields" until A·R80, and blanking the
    /// plan is what made that true of this client.) Its **notice** is always `None`,
    /// by construction: codes 5/6/7 are the only ones that raise one and all three
    /// are inside the 2…7 gate above. What the outcome also carries is §3.15's two
    /// POST-SWITCH actions, which happen "regardless of the code": a useable
    /// container the player owns opens its pack view (`OpenContainedContainer`), and
    /// a useable container they do not own becomes the open ground container.
    ///
    /// [CORRECTED 2026-09-06 (A14). This rung previously carried nothing, on the
    /// reading that "the trailing `UsingItem` produces nothing". That is true of the
    /// switch and false of the post-switch: live on ace-vanilla a side pack
    /// classifies **code 1**, so dropping the post-switch here meant double-clicking
    /// a pack sent the `0x0036` and never opened it — A1 board defect 23's real
    /// cause.]
    Send(UseOutcome),
    /// Step 8 — not useable: `UsingItem(object, 0, arg3)` (which is how a
    /// `BF_WIELD_LEFT` item reaches `AutoWield(…, SLOT_SIDE_LEFT, …)` at all) and a
    /// refusal naming the object.
    NotUseable(UseOutcome),
}

/// §3.15.3 step 5's refusal — `ui/panels.md` §6.23.7 row 2 (A·R280): the literal
/// `UseObject` prints, type `0x1A`.
pub const USE_REQUIRES_WIELDING: &str = "You must wield the %s to use it";
/// §3.15.3 step 4's literal.
pub const USE_WHILE_TRADING: &str = "You cannot use the %s because you are trading it";
/// §3.15.3 item 8 (e) — `ui/panels.md` §6.23.7 row 8 (A·R280).
pub const CANNOT_USE: &str = "The %s cannot be used";
/// §3.15.3 item 8 (b) — a `BF_DOOR` object (§6.23.7 row 6).
pub const USE_DOOR_THAT_WAY: &str = "You can't open or close this %s that way";
/// §3.15.3 item 8 (c) — attackable while `NONCOMBAT` (§6.23.7 row 7).
pub const USE_DOVE_FIRST: &str = "To attack %s, click on the dove icon first";
/// §3.15.3 item 6 — `use_selection = 1` with no selection (§6.23.7 row 3).
pub const SELECT_TARGET_FIRST: &str = "Select your target before using the %s";

/// `ItemHolder::UseObject(object, use_selection, suppress_classification)` @0x188A80
/// (`world/inventory.md` §3.15.2 / §3.15.3).
///
/// `suppress_classification` is the third argument — the one that skips
/// `DetermineUseResult` entirely. Exactly two of the fifteen call sites in the image
/// pass a literal 1 (`gmSpellcastingUI::Cast` and the plugin API's `UseEquippedItem`),
/// which is the door that lets a wielded item be the source of a `0x0035`; every
/// ordinary surface passes 0.
///
/// `clock` is `ItemHolder::m_timeLastUsed` (item USE2) — read and stamped at step 1, here
/// and nowhere else.
pub fn use_object(
    ctx: &Ctx<'_>,
    object: u32,
    gate: &UseGate,
    clock: &mut UseClock,
    suppress_classification: bool,
) -> UseStep {
    let Some(n) = ctx.node(object) else {
        return UseStep::Dropped("the client has no descriptor for it");
    };
    let w = n.weenie;

    // §3.15.2a — the forward flag `arg3 == 0 && 2 <= DetermineUseResult <= 7` is computed
    // before anything else; its TEST sits between refusals 3 and 4 (the §'s first
    // corollary), so steps 1–3 below run for every code.
    let forward = !suppress_classification && {
        let code = determine_use_result(ctx, object).code();
        (2..=7).contains(&code)
    };

    // 1 — the 0.2 s floor (§3.8.10 / §3.15.3 step 1): a use inside it is dropped silently.
    if clock.throttled(gate.cur_time) {
        return UseStep::Dropped("inside the 0.2 s use throttle");
    }
    // 2 — `IsPlayerReadyToMakeInventoryRequest(0)`: the gate's own line, no line of ours,
    // nothing sent; the stamp above stands.
    if let Some(line) = gate.not_ready {
        return UseStep::NotReady(line);
    }
    // 3 — shop stock, refused SILENTLY.
    if gate.open_vendor != 0 && w.container_id == gate.open_vendor {
        return UseStep::Dropped("it is the open vendor's stock");
    }
    // §3.15.2 — the forwarding gate is `2 <= r <= 7`, as two compares onto one label.
    // **Code 8 is excluded**, so a `BF_WIELD_LEFT` item falls into the ladder below and
    // reaches its off-hand wield only through step 8's re-classification. An item in the
    // trade window that classifies 2…7 is stowed / wielded / sorted without step 4's line.
    if forward {
        // `arg3` is necessarily 0 here (the flag requires it); passed through all the same.
        return UseStep::Classified(using_item(ctx, object, suppress_classification));
    }
    // 4 — in the trade window.
    if ctx.trading(object) {
        return UseStep::Refused {
            message: USE_WHILE_TRADING,
            subject: object,
        };
    }
    let uses = ItemUses(w.useability);
    // 5 — the must-be-wielding refusal.
    if w.location == 0 && uses.least_limited_source_use() == USEABLE_WIELDED {
        return UseStep::Refused {
            message: USE_REQUIRES_WIELDING,
            subject: object,
        };
    }
    // 6 — target-useable (A·R280): `use_selection = 0` → the mode; `use_selection = 1`
    // with a selection → the §6.23.5 gate then `0x0035`; with none (`Some(0)`) → nothing
    // sent, *"Select your target before using the %s"*.
    if uses.is_useable_targeted() {
        return match gate.selection {
            Some(t) if t != 0 => UseStep::UseWithTarget {
                target: t,
                tail: using_item(ctx, object, suppress_classification),
            },
            Some(_) => UseStep::Refused {
                message: SELECT_TARGET_FIRST,
                subject: object,
            },
            None => UseStep::EnterTargetMode,
        };
    }
    // 7 — useable: the three confirmations, else the 0x0036.
    if uses.is_useable() {
        if ctx.bitfield(object) & bf::PKSWITCH != 0 {
            return UseStep::Confirm(UseConfirm::PkAltar);
        }
        if ctx.bitfield(object) & bf::NPKSWITCH != 0 {
            return UseStep::Confirm(UseConfirm::NpkAltar);
        }
        if ctx.bitfield(object) & bf::VOLATILE_RARE != 0 && gate.confirm_volatile_rare {
            return UseStep::Confirm(UseConfirm::VolatileRare);
        }
        // …and the `UsingItem(object, 1, arg3)` that rides with it — **whole**.
        //
        // §3.15.2 CORRECTED (A·R80): a useable `BF_WIELD_LEFT` item is used *and*
        // wielded left in one gesture. The useable arm sends `Event_UseEvent`
        // (`0x0036`) and THEN calls `UsingItem(item, 1, arg3)`, which re-classifies —
        // and its jump-table entry for code 8 is `AutoWield(item, SLOT_SIDE_LEFT, 0,
        // 1, 0, 1)`. Code 8 replaces nothing; it rides after the Use. (Only codes
        // 2…7 replace it, and those never reach this rung — the forward gate above
        // took them.) So the outcome's plan is carried rather than blanked: blanking
        // it was the whole of the old reading, and it dropped the off-hand wield.
        //
        // The notice stays whatever `UsingItem` produced, which is `None` here by
        // construction: codes 5/6/7 are the only ones that raise one and all three
        // are inside the 2…7 gate.
        return UseStep::Send(using_item(ctx, object, suppress_classification));
    }
    // 8 — otherwise.
    UseStep::NotUseable(using_item(ctx, object, suppress_classification))
}

/// `ItemHolder::TargetCompatibleWithObject(target, source, quiet, narrate)` @0x187520 —
/// `ui/panels.md` §6.23.5's seven refusals in order, plus §6.23.4's narration.
///
/// **Note the argument order: target first, source second.** Every refusal's first
/// `%s` is the SOURCE; only row 7 carries a second, which is the target.
#[derive(Debug, Clone, PartialEq)]
pub enum TargetGate {
    /// Row 0 — either id is 0 or unknown to the object cache. Silent.
    Silent,
    Refused {
        message: &'static str,
        source: u32,
        target: Option<u32>,
    },
    /// Passed. The narration is the success path's only output; the `0x0035` is sent
    /// by the caller.
    Ok {
        /// True when the target answers the is-creature virtual: *"Using the %s on
        /// %s"*. False is *"Using the %s with the %s"*.
        on_creature: bool,
    },
}

/// §6.23.5's seven lines, verbatim.
pub mod target_refusal {
    pub const MUST_OWN_SOURCE: &str = "You must own the %s to use it";
    pub const MUST_WIELD_SOURCE: &str = "You must wield the %s to use it";
    pub const TARGET_IS_TRADED: &str = "You can't use the %s on an item you are trading";
    pub const TARGET_NOT_OWNED: &str = "You can't use the %s on what you don't own";
    pub const TARGET_NOT_WIELDED: &str = "You can't use the %s on what you aren't wielding";
    pub const NOT_ON_YOURSELF: &str = "Cannot use the %s on yourself";
    pub const TYPE_MISMATCH: &str = "Cannot use the %s with the %s";
}

/// `ItemHolder::TargetCompatibleWithObject(target, source, …)` — §6.23.5.
pub fn target_compatible_with_object(ctx: &Ctx<'_>, target: u32, source: u32) -> TargetGate {
    // 0 — either id is 0, or either object is unknown to the object cache.
    if target == 0 || source == 0 {
        return TargetGate::Silent;
    }
    let (Some(src), true) = (ctx.node(source), ctx.exists(target)) else {
        return TargetGate::Silent;
    };
    let refuse = |m: &'static str| TargetGate::Refused {
        message: m,
        source,
        target: None,
    };
    let uses = ItemUses(src.weenie.useability);
    let me = ctx.player();
    // 1 / 2 — the source's own possession requirement. A source whose least-limited
    // source use is VIEWED, REMOTE or SELF skips both: those do not require possession.
    if !ctx.owned_by_player(source) {
        match uses.least_limited_source_use() {
            USEABLE_CONTAINED => return refuse(target_refusal::MUST_OWN_SOURCE),
            USEABLE_WIELDED => return refuse(target_refusal::MUST_WIELD_SOURCE),
            _ => {}
        }
    }
    // 3 — the target is in the trade window.
    if ctx.trading(target) {
        return refuse(target_refusal::TARGET_IS_TRADED);
    }
    // 4 / 5 — the target's possession requirement, with the self-target exemption.
    if !ctx.owned_by_player(target) {
        let self_exempt = target == me && uses.is_useable_self_target();
        match uses.least_limited_target_use() {
            USEABLE_CONTAINED if !self_exempt => {
                return refuse(target_refusal::TARGET_NOT_OWNED);
            }
            USEABLE_WIELDED if !self_exempt => {
                return refuse(target_refusal::TARGET_NOT_WIELDED);
            }
            _ => {}
        }
    }
    // 6 — the target IS the player and the source may not be applied to yourself.
    if target == me && !uses.is_useable_self_target() {
        return refuse(target_refusal::NOT_ON_YOURSELF);
    }
    // 7 — the type gate.
    if src.weenie.target_type & (ctx.facts.item_type)(target) == 0 {
        return TargetGate::Refused {
            message: target_refusal::TYPE_MISMATCH,
            source,
            target: Some(target),
        };
    }
    TargetGate::Ok {
        on_creature: ctx.facts.is_creature(target),
    }
}

/// §6.23.4 step 3/4's two targeted-usage confirmations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetConfirm {
    /// A **mana stone** (`ITEM_TYPE` bit `0x80000`) that is not already charged.
    ManaStone,
    /// A **salvage bag** (`ITEM_TYPE` bit `0x40000000`) with
    /// `PlayerModule::UseCraftSuccessDialog` off.
    Salvage,
}

/// `ItemHolder::TargetAcquired(target)` @0x188EF0 — §6.23.4, whole.
#[derive(Debug, Clone, PartialEq)]
pub enum TargetStep {
    /// Step 2's gate refused (or was silent).
    Gate(TargetGate),
    /// Step 3's *"You cannot drain the mana of this item because it is Retained."*
    Retained,
    /// Step 3 / step 4 — a confirmation dialog stands in front of the send.
    Confirm(TargetConfirm),
    /// Step 5 — `CM_Inventory::Event_UseWithTargetEvent(source, target)` = **`0x0035`**,
    /// then `IncrementBusyCount` and `UsingItem(source, 1, 0)`.
    Send {
        /// §6.23.5's narration, the success path's only output.
        on_creature: bool,
        /// `UsingItem(source, 1, 0)`'s answer — the step's tail after the `0x0035` and the
        /// busy count (item PICK2): `arg3 = 0`, so the switch classifies.
        tail: UseOutcome,
    },
}

/// `ITEM_TYPE`'s two bits §6.23.4 reads.
pub const TYPE_MANA_STONE: u32 = 0x0008_0000;
pub const TYPE_SALVAGE_BAG: u32 = 0x4000_0000;

/// §6.23.4 step 3's mana-stone refusal, verbatim.
pub const MANA_STONE_RETAINED: &str =
    "You cannot drain the mana of this item because it is \"Retained\".";

/// `ItemHolder::TargetAcquired(target)` @0x188EF0 (§6.23.4) with `source` the consumed
/// `ItemHolder::targetingObject`.
///
/// `targetingObject` is cleared by the caller **before** anything here can refuse: it
/// is consumed even if everything below says no.
pub fn target_acquired(
    ctx: &Ctx<'_>,
    source: u32,
    target: u32,
    use_craft_success_dialog: bool,
) -> TargetStep {
    let gate = target_compatible_with_object(ctx, target, source);
    let on_creature = match gate {
        TargetGate::Ok { on_creature } => on_creature,
        other => return TargetStep::Gate(other),
    };
    let kind = (ctx.facts.item_type)(source);
    let src = ctx.node(source).map(|n| n.weenie).unwrap_or_default();
    // 3 — a mana stone that is not already charged (`_effects` bit 0 clear).
    if kind & TYPE_MANA_STONE != 0 && src.effects & 1 == 0 {
        let retained = ctx.bitfield(target) & bf::RETAINED != 0;
        return if retained {
            TargetStep::Retained
        } else {
            TargetStep::Confirm(TargetConfirm::ManaStone)
        };
    }
    // 4 — salvage.
    if !use_craft_success_dialog && kind & TYPE_SALVAGE_BAG != 0 {
        return TargetStep::Confirm(TargetConfirm::Salvage);
    }
    TargetStep::Send {
        on_creature,
        tail: using_item(ctx, source, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::WeenieDesc;

    /// A model with the player and a few objects filed under it.
    struct Rig {
        model: InventoryModel,
        types: std::collections::HashMap<u32, u32>,
    }

    const ME: u32 = 0x5000_0000;

    impl Rig {
        fn new() -> Rig {
            let mut model = InventoryModel::new(ME);
            let mut me = ObjectNode::new(ME);
            me.created = true;
            me.weenie.items_capacity = 0xFF;
            me.weenie.containers_capacity = 7;
            model.insert_for_test(me);
            Rig {
                model,
                types: std::collections::HashMap::new(),
            }
        }

        /// [`Self::add`] with the object's `_bitfield` word in the model's table (BF2).
        fn add_word(&mut self, id: u32, w: WeenieDesc, item_type: u32, word: u32) {
            self.model.set_bitfield(id, word);
            self.add(id, w, item_type);
        }

        fn add(&mut self, id: u32, w: WeenieDesc, item_type: u32) {
            let mut n = ObjectNode::new(id);
            n.created = true;
            n.weenie = w;
            let word = self.model.bitfield(id).unwrap_or(0);
            if w.container_id != 0 {
                if let Some(c) = self.model.get_mut_for_test(w.container_id) {
                    if w.is_container_with(word) {
                        c.containers.push(id);
                    } else {
                        c.items.push(id);
                    }
                }
            }
            self.model.insert_for_test(n);
            // §3.14.5c: an item the player wields joins `_invPlacement` at the
            // HEAD, which is the order `GetObjectAtLocation` walks. The rig adds in
            // arrival order, so the LAST wielded item added is the newest -- exactly
            // what the live path produces.
            self.model
                .set_player_wield_location(id, w.wielder_id, w.location);
            self.types.insert(id, item_type);
        }
    }

    /// The test rig's kind identity: objects created with the same ITEM_TYPE
    /// stand in for the same `_wcid`.
    const SAME_KIND: &dyn Fn(u32, u32) -> bool = &|a: u32, b: u32| a / 16 == b / 16;

    fn ctx<'a>(
        rig: &'a Rig,
        item_type: &'a dyn Fn(u32) -> u32,
        trade: &'a dyn Fn(u32) -> u32,
        hook: &'a dyn Fn(u32) -> Hook,
        split: Split,
    ) -> Ctx<'a> {
        let same_kind: &'a dyn Fn(u32, u32) -> bool = SAME_KIND;
        Ctx {
            model: &rig.model,
            facts: Facts {
                item_type,
                trade_state: trade,
                hook,
                same_kind,
            },
            open_container: 0,
            ground_object: 0,
            main_pack_preferred: false,
            drag_on_player_opens_trade: false,
            on_ground: true,
            // The rig fights in peace unless a test says otherwise: §3.14.7's third
            // refusal is the only reader.
            combat_mode: NONCOMBAT_COMBAT_MODE,
            split,
        }
    }

    fn ctx_in_combat<'a>(
        rig: &'a Rig,
        item_type: &'a dyn Fn(u32) -> u32,
        trade: &'a dyn Fn(u32) -> u32,
        hook: &'a dyn Fn(u32) -> Hook,
    ) -> Ctx<'a> {
        let mut c = ctx(rig, item_type, trade, hook, Split::default());
        c.combat_mode = 2; // MELEE_COMBAT_MODE
        c
    }

    fn contained(container: u32) -> WeenieDesc {
        WeenieDesc {
            container_id: container,
            ..WeenieDesc::default()
        }
    }

    #[test]
    fn the_merge_probe_runs_before_a_slot_is_picked() {
        let mut rig = Rig::new();
        // Two compatible stacks in the main pack.
        let a = 0x6000_0001;
        let b = 0x6000_0002;
        for id in [a, b] {
            rig.add(
                id,
                WeenieDesc {
                    container_id: ME,
                    stack_size: 10,
                    max_stack_size: 100,
                    ..WeenieDesc::default()
                },
                0x0100,
            );
        }
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        // A plain move of `a` into the player: the auto-merge finds `b` and the gesture
        // ENDS as a 0x0054 — no PutItemInContainer.
        let p = attempt_to_place_in_container(&c, a, ME, 0, true, 3);
        assert!(matches!(
            p.gesture,
            Some(Gesture::Item(ItemAction::StackableMerge { .. }))
        ));
        // With the merge probe off, the same drop is a put at the named placement.
        let p = attempt_to_place_in_container(&c, a, ME, 0, false, 3);
        assert!(matches!(
            p.gesture,
            Some(Gesture::Item(ItemAction::PutItemInContainer {
                placement: 3,
                ..
            }))
        ));
    }

    #[test]
    fn the_probe_is_gated_on_the_argument_and_nothing_else() {
        // Board defect 40, re-aimed by A·R35. The repro is still the test — split a
        // stack, then split what is left, and retail gives you THREE partials — but the
        // suppression is the CALL SITE's `merge = 0` (§6.20.3), not a split guard inside
        // this resolver. §3.14.4a: the probe has exactly one call site, so the argument
        // is the only way to arm it; and the four stow paths pass a literal 1, which is
        // why the same partial split DOES auto-merge when it arrives through **F**.
        let mut rig = Rig::new();
        let source = 0x6000_0001;
        let first_split = 0x6000_0002;
        rig.add(
            source,
            WeenieDesc {
                container_id: ME,
                stack_size: 90,
                max_stack_size: 25_000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        rig.add(
            first_split,
            WeenieDesc {
                container_id: ME,
                stack_size: 10,
                max_stack_size: 25_000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let split = Split {
            object: Some(source),
            size: 10,
            max: 90,
        };
        let c = ctx(&rig, &it, &no_trade, &no_hook, split);
        // The drag (`merge = 0`): the second split takes the cell it was dropped on.
        assert!(
            matches!(
                attempt_to_place_in_container(&c, source, ME, 0, false, 4).gesture,
                Some(Gesture::Item(ItemAction::StackableSplitToContainer {
                    placement: 4,
                    amount: 10,
                    ..
                }))
            ),
            "a drop on a cell must not consult the probe"
        );
        // A WHOLE stack dragged onto an empty cell is the same law and the half that
        // separates A·R35's answer from the guard this client used to carry: it MOVES.
        let whole = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert!(
            matches!(
                attempt_to_place_in_container(&whole, source, ME, 0, false, 4).gesture,
                Some(Gesture::Item(ItemAction::PutItemInContainer {
                    placement: 4,
                    ..
                }))
            ),
            "a whole stack dragged onto an empty cell must not consolidate either"
        );
        // The stow (`merge = 1`) arms the probe for BOTH — partial included.
        for c in [&c, &whole] {
            assert!(matches!(
                attempt_to_place_in_container(c, source, ME, 0, true, 4).gesture,
                Some(Gesture::Item(ItemAction::StackableMerge { .. }))
            ));
        }
    }

    #[test]
    fn the_auto_merge_probe_needs_room_for_the_whole_amount() {
        // Board defect 29. A FULL stack dragged onto an empty slot must MOVE: the
        // §3.14.4 probe takes only a candidate that can swallow the whole amount, and
        // a 90-unit stack cannot take 100. Without that clause the drop came back as a
        // 0x0054 into the partial stack and the move never happened.
        let mut rig = Rig::new();
        let full = 0x6000_0001;
        let partial = 0x6000_0002;
        rig.add(
            full,
            WeenieDesc {
                container_id: ME,
                stack_size: 100,
                max_stack_size: 100,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        rig.add(
            partial,
            WeenieDesc {
                container_id: ME,
                stack_size: 90,
                max_stack_size: 100,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        // The full stack onto slot 7: a plain put, at the slot the player named.
        assert!(
            matches!(
                attempt_to_place_in_container(&c, full, ME, 0, true, 7).gesture,
                Some(Gesture::Item(ItemAction::PutItemInContainer {
                    placement: 7,
                    ..
                }))
            ),
            "a full stack must move, not merge"
        );
        // …and the partial still merges where the room IS there: 90 into the
        // 100-of-100 stack has nowhere to go, so give it a candidate that fits.
        let room = 0x6000_0003;
        rig.add(
            room,
            WeenieDesc {
                container_id: ME,
                stack_size: 5,
                max_stack_size: 1000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        match attempt_to_place_in_container(&c, partial, ME, 0, true, 7).gesture {
            Some(Gesture::Item(ItemAction::StackableMerge {
                merge_to, amount, ..
            })) => {
                assert_eq!(merge_to.0, room);
                assert_eq!(amount, 90);
            }
            g => panic!("a partial stack with room must still merge, got {g:?}"),
        }
    }

    #[test]
    fn an_explicit_drop_clamps_to_headroom_while_the_probe_still_refuses() {
        // Board defect 37, and the half of §3.14.4 defect 29's clause must not eat.
        // 25,000 Pyreals dropped ON a 5,235 stack (max 25,000, so 19,765 free) is
        // a partial fill: 19,765 units move and 5,235 stay home. The same pair
        // through the auto-merge PROBE is refused, because the probe's candidate
        // search needs room for the whole amount.
        let mut rig = Rig::new();
        let big = 0x8000_0001;
        let small = 0x8000_0002;
        rig.add(
            big,
            WeenieDesc {
                container_id: ME,
                stack_size: 25_000,
                max_stack_size: 25_000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        rig.add(
            small,
            WeenieDesc {
                container_id: ME,
                stack_size: 5_235,
                max_stack_size: 25_000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        // The EXPLICIT drop: legal, and clamped to the destination's headroom.
        match attempt_merge(&c, big, small, false).gesture {
            Some(Gesture::Item(ItemAction::StackableMerge {
                merge_from,
                merge_to,
                amount,
            })) => {
                assert_eq!((merge_from.0, merge_to.0), (big, small));
                assert_eq!(amount, 19_765, "min(25000, 25000 - 5235)");
            }
            g => panic!("an explicit drop must top the destination up, got {g:?}"),
        }
        // The PROBE: same pair, and it must still refuse — defect 29's law.
        assert!(
            matches!(
                attempt_to_place_in_container(&c, big, ME, 0, true, 7).gesture,
                Some(Gesture::Item(ItemAction::PutItemInContainer {
                    placement: 7,
                    ..
                }))
            ),
            "the auto-merge probe never produces a partial fill"
        );
        // Two partials that BOTH fit: the clamp is inert and the whole source moves.
        let other = 0x8000_0003;
        rig.add(
            other,
            WeenieDesc {
                container_id: ME,
                stack_size: 10,
                max_stack_size: 25_000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        match attempt_merge(&c, other, small, false).gesture {
            Some(Gesture::Item(ItemAction::StackableMerge { amount, .. })) => {
                assert_eq!(amount, 10, "the whole source fits, so nothing is clamped")
            }
            g => panic!("a fitting partial must merge whole, got {g:?}"),
        }
        // …and a FULL destination is still refused outright (test 7), not clamped
        // to zero.
        let full = 0x8000_0004;
        rig.add(
            full,
            WeenieDesc {
                container_id: ME,
                stack_size: 25_000,
                max_stack_size: 25_000,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert_eq!(
            attempt_merge(&c, other, full, false).message,
            Some(refusal::MERGE_DEST_FULL)
        );
    }

    #[test]
    fn the_auto_merge_walk_reaches_a_side_packs_items_list() {
        // §3.14.4: `GetExhaustiveContainedItemsList(top)` is TWO levels — top's own
        // items, then each side container's, in `_containersList` order.
        let mut rig = Rig::new();
        let pack = 0x7000_0001;
        rig.add(
            pack,
            WeenieDesc {
                container_id: ME,
                items_capacity: 24,
                ..WeenieDesc::default()
            },
            0x0000,
        );
        let loose = 0x6000_0001;
        rig.add(
            loose,
            WeenieDesc {
                container_id: ME,
                stack_size: 10,
                max_stack_size: 100,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        // The only compatible stack lives one level down, inside the side pack.
        let inside = 0x6000_0002;
        rig.add(
            inside,
            WeenieDesc {
                container_id: pack,
                stack_size: 10,
                max_stack_size: 100,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        match attempt_to_place_in_container(&c, loose, ME, 0, true, 0).gesture {
            Some(Gesture::Item(ItemAction::StackableMerge { merge_to, .. })) => {
                assert_eq!(merge_to.0, inside, "the walk must descend one level");
            }
            g => panic!("expected a merge into the side pack's stack, got {g:?}"),
        }
    }

    #[test]
    fn the_merge_probe_refuses_a_different_kind_at_the_same_item_type() {
        // Two arrow stacks of the same ITEM_TYPE but different weenie classes:
        // the auto-merge must NOT fire, and the drop must be a plain put. (A
        // merge probe keyed on ITEM_TYPE alone merges Blunt Arrows into
        // Arrows, which is what the live run caught.)
        let mut rig = Rig::new();
        let a = 0x6000_0001;
        let b = 0x6010_0002; // a different kind under SAME_KIND's `/16` rule
        for id in [a, b] {
            rig.add(
                id,
                WeenieDesc {
                    container_id: ME,
                    stack_size: 10,
                    max_stack_size: 100,
                    ..WeenieDesc::default()
                },
                0x0100,
            );
        }
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert_eq!(
            attempt_merge(&c, a, b, false).message,
            Some(refusal::MERGE_DIFFERENT_TYPES)
        );
        assert!(matches!(
            attempt_to_place_in_container(&c, a, ME, 0, true, 5).gesture,
            Some(Gesture::Item(ItemAction::PutItemInContainer {
                placement: 5,
                ..
            }))
        ));
    }

    #[test]
    fn the_destination_walk_falls_through_to_the_first_side_pack_that_fits() {
        let mut rig = Rig::new();
        // The player's main list holds one, and its capacity is one.
        if let Some(me) = rig.model.get_mut_for_test(ME) {
            me.weenie.items_capacity = 1;
        }
        let filler = 0x6000_0010;
        rig.add(filler, contained(ME), 0x0100);
        // A side pack with room.
        let pack = 0x6000_0020;
        rig.add(
            pack,
            WeenieDesc {
                container_id: ME,
                items_capacity: 0xFF,
                ..WeenieDesc::default()
            },
            0x0200,
        );
        let loose = 0x6000_0030;
        rig.add(loose, WeenieDesc::default(), 0x0100);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        let p = attempt_to_place_in_container(&c, loose, ME, 0, false, 0);
        match p.gesture {
            Some(Gesture::Item(ItemAction::PutItemInContainer { container, .. })) => {
                assert_eq!(
                    container.0, pack,
                    "the full top fell through to the side pack"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn wear_sends_the_whole_coverage_and_wield_sends_one_bit() {
        let mut rig = Rig::new();
        // A robe covering four wear slots.
        let robe = 0x6000_0040;
        rig.add(
            robe,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x1E,
                ..WeenieDesc::default()
            },
            0x0004,
        );
        // A sword valid in melee | two-handed.
        let sword = 0x6000_0041;
        rig.add(
            sword,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x0210_0000,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        match auto_wear(&c, robe).gesture {
            Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                assert_eq!(location, 0x1E, "the item's ENTIRE coverage, verbatim")
            }
            other => panic!("{other:?}"),
        }
        // The ready branch is the multi-bit exception, and it is the whole
        // `_valid_locations & 0x3500000` — not one bit.
        match auto_wield(&c, sword, Side::Right, true, true).gesture {
            Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                assert_eq!(location as u32, 0x0210_0000 & WEAPON_READY_SLOT_LOC)
            }
            other => panic!("{other:?}"),
        }
    }

    /// The whole ready band is scanned, not just the weapon sub-band: a shield and a
    /// quiver of arrows are ready slots too (`READY_SLOT_LOC 0x3F00000`, §3.12), and
    /// each sends its own single bit. A1 board defect 12.
    #[test]
    fn the_shield_and_ammo_ready_slots_wield_one_bit_each() {
        let mut rig = Rig::new();
        let arrows = 0x6000_0070;
        rig.add(
            arrows,
            WeenieDesc {
                container_id: ME,
                valid_locations: MISSILE_AMMO_LOC,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let shield = 0x6000_0071;
        rig.add(
            shield,
            WeenieDesc {
                container_id: ME,
                valid_locations: SHIELD_LOC,
                ..WeenieDesc::default()
            },
            0x0002,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        for (item, bit) in [(arrows, MISSILE_AMMO_LOC), (shield, SHIELD_LOC)] {
            match auto_wield(&c, item, Side::Right, true, true).gesture {
                Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                    assert_eq!(location as u32, bit, "one bit, the slot's own")
                }
                other => panic!("{item:#x}: {other:?}"),
            }
        }
    }

    /// **§3.14.5b's ammo arm is NOT the weapon band's shape (A·R80).** On an
    /// occupied `MISSILE_AMMO_LOC` the merge runs first, as in the band; when it
    /// fails the two `_wcid`s decide, and the two answers are opposite:
    ///
    /// - **same class** → *no blocker*, *"You cannot wield more %s"* (the item's
    ///   **plural**), and false. A full quiver of the same arrows is a REFUSAL.
    /// - **different class** → the blocker, exactly as the band does, so §3.14.9's
    ///   cascade stows the quiver and re-wields.
    ///
    /// This client latched the swap in BOTH cases, which is a gesture retail
    /// refuses: it would stow the very quiver you were topping up.
    #[test]
    fn a_full_ammo_slot_refuses_its_own_class_and_swaps_a_different_one() {
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let quiver = 0x6000_0072;
        let wielded = WeenieDesc {
            wielder_id: ME,
            location: MISSILE_AMMO_LOC,
            valid_locations: MISSILE_AMMO_LOC,
            ..WeenieDesc::default()
        };
        let incoming = WeenieDesc {
            container_id: ME,
            valid_locations: MISSILE_AMMO_LOC,
            ..WeenieDesc::default()
        };

        // Same class (the rig's `SAME_KIND` is `id / 16`, so these two agree), and
        // neither stacks — `_maxStackSize` 0 — so the merge cannot take it.
        let mut rig = Rig::new();
        rig.add(quiver, wielded, 0x0100);
        let more = 0x6000_0073;
        rig.add(more, incoming, 0x0100);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        let p = auto_wield(&c, more, Side::Right, true, true);
        assert_eq!(p.message, Some(refusal::CANNOT_WIELD_MORE), "{p:?}");
        assert!(p.subject_plural, "the %s is the PLURAL name: {p:?}");
        assert!(p.blocked.is_none(), "no blocker, so no swap: {p:?}");
        assert!(p.gesture.is_none(), "and nothing on the wire: {p:?}");

        // Different class → the band's shape after all: blocker, stow, retry.
        let mut rig2 = Rig::new();
        rig2.add(quiver, wielded, 0x0100);
        let other = 0x6000_0080;
        rig2.add(other, incoming, 0x0100);
        let types2 = rig2.types.clone();
        let it2 = move |id: u32| types2.get(&id).copied().unwrap_or(0);
        let c2 = ctx(&rig2, &it2, &no_trade, &no_hook, Split::default());
        let p = auto_wield(&c2, other, Side::Right, true, true);
        assert_eq!(p.blocked.map(|b| b.blocking), Some(quiver), "{p:?}");
        // §3.14.1a: the cascade's one line, naming the blocker.
        assert_eq!(p.message, Some(refusal::MOVING_TO_BACKPACK), "{p:?}");
        assert_eq!(p.subject, Some(quiver), "{p:?}");
    }

    #[test]
    fn a_full_hand_stows_the_blocker_and_latches_the_retry() {
        let mut rig = Rig::new();
        let held = 0x6000_0050;
        rig.add(
            held,
            WeenieDesc {
                wielder_id: ME,
                location: MELEE_WEAPON_LOC,
                valid_locations: MELEE_WEAPON_LOC,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let fresh = 0x6000_0051;
        rig.add(
            fresh,
            WeenieDesc {
                container_id: ME,
                valid_locations: MELEE_WEAPON_LOC,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        let p = auto_wield(&c, fresh, Side::Right, true, true);
        // Round trip one: the blocker is stowed.
        assert!(matches!(
            p.gesture,
            Some(Gesture::Item(ItemAction::PutItemInContainer { item, .. })) if item.0 == held
        ));
        assert_eq!(
            p.blocked,
            Some(Blocked {
                item: fresh,
                blocking: held,
                // §3.14.9: `blockingDestID` is the PLAYER the stow named, not the pack
                // `AttemptToPlaceInContainer` resolved to.
                dest: ME,
                side: Side::Right
            })
        );
        // Without the cascade it just refuses.
        assert!(auto_wield(&c, fresh, Side::Right, false, true)
            .gesture
            .is_none());
        // §3.14.9 step 1: the blocker being the item itself arms nothing and says
        // nothing — the client never stows the thing it is trying to wield.
        let self_block = auto_wield(&c, held, Side::Right, true, true);
        assert!(self_block.is_empty(), "{self_block:?}");
    }

    /// **§3.14.5b — the four weapon bits are ONE element, and that is A1 board defect
    /// 13.** `inventoryMask` is tested against `WEAPON_READY_SLOT_LOC 0x3500000` exactly
    /// once and against `MELEE_WEAPON_LOC` / `MISSILE_WEAPON_LOC` / `HELD_LOC` /
    /// `TWO_HANDED_LOC` never, in either build. A client that tests the incoming item's
    /// own bit finds `HELD_LOC` free while a two-hander is wielded, sends the wield bare
    /// and is refused in silence — which is exactly what ace-vanilla did to an Academy
    /// Wand dropped on a wielded Tetsubo. Retail swaps.
    #[test]
    fn a_cross_sub_band_wield_takes_the_occupied_path_and_swaps() {
        let mut rig = Rig::new();
        let tetsubo = 0x6000_0100;
        rig.add(
            tetsubo,
            WeenieDesc {
                wielder_id: ME,
                location: 0x0200_0000, // TWO_HANDED_LOC
                valid_locations: 0x0200_0000,
                combat_use: COMBAT_USE_TWO_HANDED,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let wand = 0x6000_0200;
        rig.add(
            wand,
            WeenieDesc {
                container_id: ME,
                valid_locations: HELD_LOC,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        // The mask really does read the way A·R19 says it does: only the two-hander's
        // own bit is set, so a per-bit test WOULD find `HELD_LOC` free.
        assert_eq!(c.inventory_mask(), 0x0200_0000);
        assert_eq!(
            c.inventory_mask() & HELD_LOC,
            0,
            "the trap this test exists for"
        );
        let p = auto_wield(&c, wand, Side::Right, true, true);
        assert!(
            !matches!(
                p.gesture,
                Some(Gesture::Item(ItemAction::GetAndWieldItem { .. }))
            ),
            "the wield must NOT be sent bare: {p:?}"
        );
        assert!(matches!(
            p.gesture,
            Some(Gesture::Item(ItemAction::PutItemInContainer { item, .. })) if item.0 == tetsubo
        ));
        assert_eq!(p.blocked.map(|b| b.blocking), Some(tetsubo), "{p:?}");
    }

    /// **§3.14.7's asymmetry, both ways.** A weapon onto a wielded shield is not a
    /// refusal at all — the shield becomes the `blockingID` and the cascade stows it —
    /// while a shield onto a wielded two-hander, loaded launcher or caster is a LOCAL
    /// hard refusal naming the weapon.
    #[test]
    fn a_weapon_stows_a_wielded_shield_but_a_shield_onto_a_weapon_is_refused() {
        // Direction 1: a two-hander onto the wielded shield.
        let mut rig = Rig::new();
        let buckler = 0x6000_0300;
        rig.add(
            buckler,
            WeenieDesc {
                wielder_id: ME,
                location: SHIELD_LOC,
                valid_locations: SHIELD_LOC,
                ..WeenieDesc::default()
            },
            0x0002,
        );
        let tetsubo = 0x6000_0400;
        rig.add(
            tetsubo,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x0200_0000,
                combat_use: COMBAT_USE_TWO_HANDED,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        let p = auto_wield(&c, tetsubo, Side::Right, true, true);
        // The mirror case refuses nothing: only the cascade's own line (§3.14.1a).
        assert_eq!(p.message, Some(refusal::MOVING_TO_BACKPACK), "{p:?}");
        assert_eq!(p.blocked.map(|b| b.blocking), Some(buckler), "{p:?}");

        // Direction 2: a shield onto a wielded caster. A wand blocks a shield exactly
        // as a two-hander does — `BlocksUseOfShield`'s third clause.
        let mut rig2 = Rig::new();
        let wand = 0x6000_0500;
        rig2.add(
            wand,
            WeenieDesc {
                wielder_id: ME,
                location: HELD_LOC,
                valid_locations: HELD_LOC,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        let shield = 0x6000_0600;
        rig2.add(
            shield,
            WeenieDesc {
                container_id: ME,
                valid_locations: SHIELD_LOC,
                ..WeenieDesc::default()
            },
            0x0002,
        );
        let types2 = rig2.types.clone();
        let it2 = move |id: u32| types2.get(&id).copied().unwrap_or(0);
        let c2 = ctx(&rig2, &it2, &no_trade, &no_hook, Split::default());
        assert!(blocks_use_of_shield(&c2, wand), "clause 3: TYPE_CASTER");
        let p2 = auto_wield(&c2, shield, Side::Right, true, true);
        assert_eq!(p2.message, Some(refusal::SHIELD_WITH_WEAPON));
        assert_eq!(p2.subject, Some(wand), "the sentence names the WEAPON");
        assert!(p2.gesture.is_none() && p2.blocked.is_none(), "{p2:?}");
    }

    /// `BlocksUseOfShield`'s three clauses, and the one that is a conjunction: a
    /// launcher blocks only when it takes ammunition.
    #[test]
    fn blocks_use_of_shield_reads_three_kinds_of_weapon() {
        let mut rig = Rig::new();
        let loaded_bow = 0x6000_0700;
        rig.add(
            loaded_bow,
            WeenieDesc {
                container_id: ME,
                combat_use: COMBAT_USE_MISSILE,
                ammo_type: 1,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let bare_launcher = 0x6000_0800;
        rig.add(
            bare_launcher,
            WeenieDesc {
                container_id: ME,
                combat_use: COMBAT_USE_MISSILE,
                ammo_type: AMMO_NONE,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let dagger = 0x6000_0900;
        rig.add(
            dagger,
            WeenieDesc {
                container_id: ME,
                combat_use: 1, // COMBAT_USE_MELEE
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let orb = 0x6000_0A00;
        rig.add(orb, contained(ME), TYPE_CASTER);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert!(blocks_use_of_shield(&c, loaded_bow));
        assert!(
            !blocks_use_of_shield(&c, bare_launcher),
            "clause 1 is an AND"
        );
        assert!(!blocks_use_of_shield(&c, dagger));
        assert!(blocks_use_of_shield(&c, orb));
    }

    /// §3.14.7's refusals 1 and 3: incompatible ammunition, and a held item in combat.
    #[test]
    fn the_ammo_and_in_combat_refusals_run_before_the_slot_scan() {
        let mut rig = Rig::new();
        let bow = 0x6000_0B00;
        rig.add(
            bow,
            WeenieDesc {
                wielder_id: ME,
                location: MISSILE_WEAPON_LOC,
                valid_locations: MISSILE_WEAPON_LOC,
                combat_use: COMBAT_USE_MISSILE,
                ammo_type: 2, // bolts
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let arrows = 0x6000_0C00;
        rig.add(
            arrows,
            WeenieDesc {
                container_id: ME,
                valid_locations: MISSILE_AMMO_LOC,
                ammo_type: 1, // arrows
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let torch = 0x6000_0D00;
        rig.add(
            torch,
            WeenieDesc {
                container_id: ME,
                valid_locations: HELD_LOC,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let wand = 0x6000_0E00;
        rig.add(
            wand,
            WeenieDesc {
                container_id: ME,
                valid_locations: HELD_LOC,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();

        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        let p = auto_wield(&c, arrows, Side::Right, true, true);
        assert_eq!(p.message, Some(refusal::AMMO_INCOMPATIBLE));
        assert_eq!(p.subject, Some(bow), "the sentence names the LAUNCHER");
        assert!(p.gesture.is_none());

        // In peace a torch goes in the hand; in combat it does not, and the wand still
        // does — refusal 3's `TYPE_CASTER` exemption is why a war wand can be swapped
        // in mid-fight and a torch cannot.
        assert!(auto_wield(&c, torch, Side::Right, true, true)
            .gesture
            .is_some());
        let f = ctx_in_combat(&rig, &it, &no_trade, &no_hook);
        let p = auto_wield(&f, torch, Side::Right, true, true);
        assert_eq!(p.message, Some(refusal::CANNOT_HOLD_IN_COMBAT));
        assert_eq!(p.subject, None, "this one names the ITEM");
        assert!(auto_wield(&f, wand, Side::Right, true, true)
            .gesture
            .is_some());

        // All three are silenced by `quiet_gate`, which is set exactly where
        // `allow_swap` is clear — `AutoSort`'s call.
        assert_ne!(
            auto_wield(&f, torch, Side::Right, false, true).message,
            Some(refusal::CANNOT_HOLD_IN_COMBAT)
        );
    }

    /// §3.14.5b's left-hand rewrite: a `WEAPON_LOC` candidate dropped on
    /// `SLOT_SIDE_LEFT` becomes `SHIELD_LOC` — and `HELD_LOC` is deliberately not in
    /// `WEAPON_LOC`, so a wand dropped left stays held.
    #[test]
    fn the_left_hand_rewrite_turns_a_weapon_into_a_shield_candidate() {
        let mut rig = Rig::new();
        let sword = 0x6000_0F00;
        rig.add(
            sword,
            WeenieDesc {
                container_id: ME,
                valid_locations: MELEE_WEAPON_LOC,
                combat_use: 1,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let wand = 0x6000_1000;
        rig.add(
            wand,
            WeenieDesc {
                container_id: ME,
                valid_locations: HELD_LOC,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        for (item, side, bits) in [
            (sword, Side::Right, MELEE_WEAPON_LOC),
            (sword, Side::Left, SHIELD_LOC),
            (wand, Side::Left, HELD_LOC),
        ] {
            match auto_wield(&c, item, side, true, true).gesture {
                Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                    assert_eq!(location as u32, bits, "{item:#x} on {side:?}")
                }
                other => panic!("{item:#x} on {side:?}: {other:?}"),
            }
        }
    }

    /// **§3.14.9, CORRECTED by A·R19: a wield is retried once PER BLOCKER.** The retry
    /// passes `allow_swap = 1` (argument 4), so a second blocker arms the latch again.
    /// Dropping a two-hander while both a one-hander and a shield are wielded is the
    /// two-round case A·R17's "retried exactly once" reading loses.
    #[test]
    fn the_retry_arms_the_latch_again_for_a_second_blocker() {
        let mut rig = Rig::new();
        let sword = 0x6000_1100;
        rig.add(
            sword,
            WeenieDesc {
                wielder_id: ME,
                location: MELEE_WEAPON_LOC,
                valid_locations: MELEE_WEAPON_LOC,
                combat_use: 1,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let buckler = 0x6000_1200;
        rig.add(
            buckler,
            WeenieDesc {
                wielder_id: ME,
                location: SHIELD_LOC,
                valid_locations: SHIELD_LOC,
                ..WeenieDesc::default()
            },
            0x0002,
        );
        let tetsubo = 0x6000_1300;
        rig.add(
            tetsubo,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x0200_0000,
                combat_use: COMBAT_USE_TWO_HANDED,
                ..WeenieDesc::default()
            },
            0x0001,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        // Round one: the band is occupied, so the WEAPON is the blocker.
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        let first = auto_wield(&c, tetsubo, Side::Right, true, true);
        assert_eq!(first.blocked.map(|b| b.blocking), Some(sword), "{first:?}");
        // The server confirms the stow: the sword is in the pack now.
        if let Some(n) = rig.model.get_mut_for_test(sword) {
            n.weenie.wielder_id = 0;
            n.weenie.location = 0;
            n.weenie.container_id = ME;
        }
        // Round two — the retry, with `allow_swap = 1`. The band is free now, but the
        // shield blocks a two-hander, so the latch arms a SECOND time.
        let types2 = rig.types.clone();
        let it2 = move |id: u32| types2.get(&id).copied().unwrap_or(0);
        let c2 = ctx(&rig, &it2, &no_trade, &no_hook, Split::default());
        let second = auto_wield(&c2, tetsubo, Side::Right, true, true);
        assert_eq!(
            second.blocked.map(|b| b.blocking),
            Some(buckler),
            "the retry must be able to arm again: {second:?}"
        );
        // With A·R17's reading (`allow_swap = 0` on the retry) round two refuses
        // instead, and the gesture is lost.
        let lost = auto_wield(&c2, tetsubo, Side::Right, false, true);
        assert!(lost.blocked.is_none() && lost.gesture.is_none(), "{lost:?}");
    }

    #[test]
    fn the_3d_path_routes_the_four_gestures_and_refuses_a_re_drop() {
        let mut rig = Rig::new();
        let item = 0x6000_0060;
        rig.add(item, contained(ME), 0x0100);
        let vendor = 0x6000_0061;
        rig.add_word(vendor, WeenieDesc::default(), TYPE_CREATURE, bf::VENDOR);
        let npc = 0x6000_0062;
        rig.add(npc, WeenieDesc::default(), TYPE_CREATURE);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert!(matches!(
            attempt_place_in_3d(&c, item, vendor, false).gesture,
            Some(Gesture::SellToVendor { .. })
        ));
        assert!(matches!(
            attempt_place_in_3d(&c, item, npc, false).gesture,
            Some(Gesture::Item(ItemAction::GiveObjectRequest { .. }))
        ));
        // Dropping on your own body is "put it away", not a drop.
        assert!(matches!(
            attempt_place_in_3d(&c, item, ME, true).gesture,
            Some(Gesture::Item(ItemAction::PutItemInContainer { .. }))
        ));
        // The empty ground.
        assert!(matches!(
            attempt_place_in_3d(&c, item, 0, true).gesture,
            Some(Gesture::Item(ItemAction::DropItem { .. }))
        ));
        // Mid-air refuses.
        let mut air = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        air.on_ground = false;
        assert_eq!(
            attempt_place_in_3d(&air, item, 0, true).message,
            Some(refusal::NOT_IN_MID_AIR)
        );
    }

    #[test]
    fn burden_is_never_consulted() {
        // §3.14.8: no resolver reads the load. The rig has no load at all, and every
        // path above still resolves — this test exists to keep it that way.
        let mut rig = Rig::new();
        let item = 0x6000_0070;
        rig.add(item, contained(ME), 0x0100);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert!(place_in_backpack(&c, item, true).gesture.is_some());
    }

    #[test]
    fn a_partial_stack_splits_and_cannot_be_sold() {
        let mut rig = Rig::new();
        let stack = 0x6000_0080;
        rig.add(
            stack,
            WeenieDesc {
                container_id: ME,
                stack_size: 40,
                max_stack_size: 100,
                ..WeenieDesc::default()
            },
            0x0100,
        );
        let vendor = 0x6000_0081;
        rig.add_word(vendor, WeenieDesc::default(), TYPE_CREATURE, bf::VENDOR);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let split = Split {
            object: Some(stack),
            size: 5,
            max: 40,
        };
        let c = ctx(&rig, &it, &no_trade, &no_hook, split);
        assert!(matches!(
            attempt_to_place_in_container(&c, stack, ME, 0, false, 2).gesture,
            Some(Gesture::Item(ItemAction::StackableSplitToContainer {
                amount: 5,
                ..
            }))
        ));
        assert!(matches!(
            attempt_place_in_3d(&c, stack, 0, true).gesture,
            Some(Gesture::Item(ItemAction::StackableSplitTo3D {
                amount: 5,
                ..
            }))
        ));
        assert_eq!(
            attempt_place_in_3d(&c, stack, vendor, false).message,
            Some(refusal::SPLIT_BEFORE_SELLING)
        );
    }
    /// §3.15's classification, one arm at a time — the domain A·R17 read whole.
    #[test]
    fn determine_use_result_classifies_the_whole_eight_code_domain() {
        let mut rig = Rig::new();
        // A wand in the player's pack: `TYPE_CASTER` (0x8000) is code 3's second
        // wield-on-use test, and it is ALSO `_useability`-useable — which is exactly
        // the overlap that decides the arm order. Code 3 must win, or "use a
        // wieldable" degenerates into a generic `0x0036`.
        let wand = 0x6000_0001;
        rig.add(
            wand,
            WeenieDesc {
                container_id: ME,
                valid_locations: HELD_LOC,
                useability: 0x40,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        // …the same wand once WIELDED answers **2**, and that is retail's unequip
        // (§3.15.1 gate 3 passes for YOUR OWN wield; gate 4's no-capacity edge is the
        // fallthrough). This is the A1 board's defect 18: it is not "nothing applies",
        // and it is not the `_useability` fallback A·R17's reading gave it.
        let wielded_wand = 0x6000_0002;
        rig.add(
            wielded_wand,
            WeenieDesc {
                wielder_id: ME,
                location: HELD_LOC,
                valid_locations: HELD_LOC,
                useability: 0x40,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        // A sword: no caster bit, but a non-zero `_combatUse` — code 3's FIRST test.
        let sword = 0x6000_0003;
        rig.add(
            sword,
            WeenieDesc {
                container_id: ME,
                valid_locations: MELEE_WEAPON_LOC,
                combat_use: 1,
                ..WeenieDesc::default()
            },
            0x1,
        );
        // An off-hand item: `BF_WIELD_LEFT` turns code 3 into code 8 (`3 + 5`).
        let offhand = 0x6000_0004;
        rig.add_word(
            offhand,
            WeenieDesc {
                container_id: ME,
                valid_locations: MELEE_WEAPON_LOC,
                ..WeenieDesc::default()
            },
            0x1,
            bf::WIELD_ON_USE | bf::WIELD_LEFT,
        );
        // A helmet in the pack: wearable in a band it is not in — code 4.
        let helm = 0x6000_0005;
        rig.add(
            helm,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x1,
                ..WeenieDesc::default()
            },
            0x2,
        );
        // A pack lying loose on the ground — §3.15.1 gate 4 FIRES (it has capacity and
        // is not a component pouch), so it is classified instead of stowed, and the
        // "open it" path gets it: code 1 plus post-switch 2's `AttemptSetGroundObject`.
        let loose_pack = 0x6000_0006;
        rig.add(
            loose_pack,
            WeenieDesc {
                items_capacity: 24,
                ..WeenieDesc::default()
            },
            0x200,
        );
        // Another player — code 5, keyed on `BF_PLAYER` (§3.14.10). A player carries
        // packs, so §3.15.1 gate 4 fires and the classify block gets them; without a
        // capacity a player would fall through all four gates and answer 2.
        let other = 0x6000_0007;
        rig.add_word(
            other,
            WeenieDesc {
                items_capacity: 102,
                containers_capacity: 7,
                ..WeenieDesc::default()
            },
            TYPE_CREATURE,
            bf::PLAYER,
        );
        // A tinkering tool you own — code 6.
        let tool = 0x6000_0008;
        rig.add(
            tool,
            WeenieDesc {
                container_id: ME,
                ..WeenieDesc::default()
            },
            TYPE_TINKERING_TOOL,
        );
        // A gameboard you do not own — code 7, the enum's sign bit. Stuck, like every
        // chess table in the world, so §3.15.1 gate 1 fires and the classify block
        // gets it.
        let board = 0x6000_0009;
        rig.add_word(board, WeenieDesc::default(), TYPE_GAMEBOARD, bf::STUCK);
        // A door: useable, nothing else — code 1. It is `BF_STUCK`, which is what
        // makes §3.15.1 gate 1 fire and gate 2 refuse: a door is not stowable.
        let door = 0x6000_000A;
        rig.add_word(
            door,
            WeenieDesc {
                useability: 0x8,
                ..WeenieDesc::default()
            },
            0x80,
            bf::STUCK,
        );
        // A stuck object that says `USEABLE_NO` — the only way to reach code 0 now
        // that the stow test runs first: it must fail a gate AND match no arm.
        let rock = 0x6000_000B;
        rig.add_word(
            rock,
            WeenieDesc {
                useability: USEABLE_NO,
                ..WeenieDesc::default()
            },
            0x80,
            bf::STUCK,
        );
        // A loose object in the world — the plain code-2 case: double-click to pick up.
        let loose_rock = 0x6000_000C;
        rig.add(loose_rock, WeenieDesc::default(), 0x80);

        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        for (id, want) in [
            (wand, UseResult::WieldRight),
            (wielded_wand, UseResult::Stow),
            (sword, UseResult::WieldRight),
            (offhand, UseResult::WieldLeft),
            (helm, UseResult::Wearable),
            (loose_pack, UseResult::Useable),
            (loose_rock, UseResult::Stow),
            (other, UseResult::Player),
            (tool, UseResult::Salvage),
            (board, UseResult::MiniGame),
            (door, UseResult::Useable),
            (rock, UseResult::Nothing),
        ] {
            assert_eq!(determine_use_result(&c, id), want, "object {id:#010x}");
        }
        // The codes really are §3.15's numbers, including the `3 + 5` that makes the
        // off-hand answer 8 rather than 4.
        assert_eq!(UseResult::WieldRight.code(), 3);
        assert_eq!(UseResult::WieldLeft.code(), 8);
        assert_eq!(UseResult::Wearable.code(), 4);
    }

    /// `UsingItem`'s switch: codes 2/3/4/8 run a §3.14 resolver, 5/6/7 raise a notice,
    /// and 0/1 do nothing at all — the use message is `UseObject`'s, not the switch's.
    #[test]
    fn using_item_switches_a_wieldable_into_an_auto_wield_and_never_into_a_use() {
        let mut rig = Rig::new();
        let wand = 0x6000_0021;
        rig.add(
            wand,
            WeenieDesc {
                container_id: ME,
                valid_locations: HELD_LOC,
                useability: 0x40,
                ..WeenieDesc::default()
            },
            TYPE_CASTER,
        );
        let door = 0x6000_0022;
        rig.add_word(
            door,
            WeenieDesc {
                useability: 0x8,
                ..WeenieDesc::default()
            },
            0x80,
            bf::STUCK,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        // Code 3 ⇒ `AutoWield(item, RIGHT, …)` ⇒ `0x001A GetAndWieldItem`, in the
        // ready band's own multi-bit form. Board defect 15 was this arm never running.
        let out = using_item(&c, wand, false);
        assert_eq!(out.code, UseResult::WieldRight);
        assert!(out.did_something());
        assert!(matches!(
            out.plan.gesture,
            Some(Gesture::Item(ItemAction::GetAndWieldItem { item, location }))
                if item.0 == wand && location as u32 & WEAPON_READY_SLOT_LOC != 0
        ));
        // The hand is empty here, so there is nothing to swap and no latch.
        assert!(out.plan.blocked.is_none());

        // Code 1 ⇒ the switch does nothing; the caller sends §3.8.5's `0x0036`.
        let out = using_item(&c, door, false);
        assert_eq!(out.code, UseResult::Useable);
        assert!(!out.did_something());
        assert!(out.plan.gesture.is_none());
    }

    /// §3.14.5a (A·R19 / A9): `AutoWearIsLegal` collides the item's **`_priority`**
    /// against `clothingPriorityMask` — coverage against coverage, *not* the item's
    /// `_valid_locations` against `inventoryMask`. The two disagree in both directions,
    /// which is why the old test was not merely a paraphrase:
    ///
    /// - a garment whose coverage OVERLAPS a worn piece but whose `_priority` does not
    ///   is legal (retail layers a shirt under a breastplate);
    /// - a garment whose `_priority` collides is refused even where the granted
    ///   `location` words do not meet.
    #[test]
    fn auto_wear_collides_priority_against_the_clothing_mask() {
        let mut rig = Rig::new();
        // Worn: a breastplate covering chest+abdomen, priority 0x200.
        let plate = 0x6000_0031;
        rig.add(
            plate,
            WeenieDesc {
                wielder_id: ME,
                location: 0x600,
                valid_locations: 0x600,
                priority: 0x200,
                ..WeenieDesc::default()
            },
            0x2,
        );
        // A shirt UNDER it: the same coverage, a different layer.
        let shirt = 0x6000_0032;
        rig.add(
            shirt,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x600,
                priority: 0x2,
                ..WeenieDesc::default()
            },
            0x2,
        );
        // A second breastplate: the same layer.
        let plate2 = 0x6000_0033;
        rig.add(
            plate2,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x600,
                priority: 0x200,
                ..WeenieDesc::default()
            },
            0x2,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        assert_eq!(c.clothing_priority_mask(), 0x200);
        assert_eq!(c.inventory_mask(), 0x600);

        // The shirt's coverage collides with `inventoryMask` and its priority does
        // not — the OLD test refused this, retail wears it.
        let p = auto_wear(&c, shirt);
        assert_eq!(p.message, None, "a different layer is legal: {p:?}");
        assert!(matches!(
            p.gesture,
            Some(Gesture::Item(ItemAction::GetAndWieldItem { item, location }))
                if item.0 == shirt && location as u32 == 0x600
        ));
        // The second plate collides on `_priority` and is refused, NAMING the piece
        // in the way — `GetObjectAtLocation(inventoryMask & _valid_locations,
        // _priority)`.
        let p = auto_wear(&c, plate2);
        assert_eq!(p.message, Some(refusal::MUST_REMOVE));
        assert_eq!(p.subject, Some(plate));
        assert!(p.gesture.is_none());
    }

    /// **§3.14.5d — `AutoWearIsLegal` complete (A·R167)**, on the section's own worked
    /// triple and its two-hander row, plus another player's equipment and the two
    /// `AutoSort` laws: a non-zero flag ends the cascade, and `HELD_LOC` is outside the
    /// wield gate.
    #[test]
    fn auto_wear_is_legal_is_the_worked_triple() {
        const OTHER: u32 = 0x5000_0099;
        let mut rig = Rig::new();
        let shirt = 0x6000_0101;
        rig.add(
            shirt,
            WeenieDesc {
                wielder_id: ME,
                location: 0x2,
                valid_locations: 0x2,
                priority: 0x78,
                ..WeenieDesc::default()
            },
            0x2,
        );
        let shield = 0x6000_0102;
        rig.add(
            shield,
            WeenieDesc {
                wielder_id: ME,
                location: 0x0020_0000,
                valid_locations: 0x0020_0000,
                ..WeenieDesc::default()
            },
            0x2,
        );
        let in_pack = |valid: u32, priority: u32| WeenieDesc {
            container_id: ME,
            valid_locations: valid,
            priority,
            ..WeenieDesc::default()
        };
        let (plate, shirt2, sword2h, torch) = (0x6000_0103, 0x6000_0104, 0x6000_0105, 0x6000_0106);
        rig.add(plate, in_pack(0x200, 0x400), 0x2);
        rig.add(shirt2, in_pack(0x2, 0x78), 0x2);
        rig.add(sword2h, in_pack(0x0200_0000, 0), 0x1);
        rig.add(torch, in_pack(0x0100_0000, 0), 0x1);
        // Another player's breastplate: `_location` non-zero, but not on MY list.
        let theirs = 0x6000_0107;
        rig.add(
            theirs,
            WeenieDesc {
                wielder_id: OTHER,
                location: 0x200,
                valid_locations: 0x200,
                priority: 0x400,
                ..WeenieDesc::default()
            },
            0x2,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert_eq!(c.clothing_priority_mask(), 0x78);
        let ask = |item: u32, quiet: bool| auto_wear_is_legal(&c, item, Ok(()), quiet);

        let v = ask(plate, false);
        assert!(
            v.legal && !v.already_worn && v.text.message.is_none(),
            "{v:?}"
        );
        let v = ask(shirt2, false);
        assert!(!v.legal && !v.already_worn, "{v:?}");
        assert_eq!(
            (v.text.message, v.text.subject),
            (Some(refusal::MUST_REMOVE), Some(shirt))
        );
        let v = ask(shirt, false);
        assert!(!v.legal && v.already_worn, "{v:?}");
        assert_eq!(
            (v.text.message, v.text.subject),
            (Some(refusal::ALREADY_WORN), Some(shirt))
        );
        let v = ask(shirt, true);
        assert!(
            !v.legal && v.already_worn && v.text.message.is_none(),
            "quiet: {v:?}"
        );
        let v = ask(sword2h, false);
        assert!(
            !v.legal && !v.already_worn && v.text.message.is_none(),
            "silent: {v:?}"
        );
        // Trap (b): step 6 asks MY list, so someone else's equipment is legal here.
        let v = ask(theirs, false);
        assert!(v.legal && !v.already_worn, "{v:?}");
        // Step 1 is asked with 0: the serialiser's sentence survives `quiet`.
        let v = auto_wear_is_legal(&c, plate, Err(refusal::ONE_AT_A_TIME), true);
        assert!(!v.legal && !v.already_worn);
        assert_eq!(v.text.message, Some(refusal::ONE_AT_A_TIME));

        // `AutoSort` on the worn shirt: the flag ends the cascade with its sentence.
        let p = auto_sort(&c, shirt, true);
        assert!(p.gesture.is_none(), "{p:?}");
        assert_eq!(p.message, Some(refusal::ALREADY_WORN));
        // `AutoSort` never auto-wields a torch: `HELD_LOC` is outside `0x7EFF8000`, and
        // an owned item is not stowed again.
        let p = auto_sort(&c, torch, true);
        assert!(p.gesture.is_none() && p.message.is_none(), "{p:?}");
    }

    /// **§3.14.5c — `GetObjectAtLocation` is a first-match walk of `_invPlacement`,
    /// not a priority contest (A·R80).** Three things follow, and this pins all
    /// three, because the old "highest priority first" reading gets each one wrong:
    ///
    /// 1. `priority` is a **FILTER**. A worn piece covering a bit of `mask` but
    ///    sharing no priority bit is SKIPPED, not ranked below.
    /// 2. between two qualifying nodes the **list order** decides, and the list is
    ///    login-blob order with every later wield at the HEAD — so the **newest**
    ///    wins, which is not a function of priority at all.
    /// 3. when the filter lets nothing through, the walk returns 0 and
    ///    `AutoWearIsLegal` returns false **with NO sentence** — a branch an
    ///    ordering rule cannot produce, since it always has a winner to name.
    #[test]
    fn get_object_at_location_filters_on_priority_and_takes_the_newest() {
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();

        // Two worn pieces on the SAME layer (priority 0x200) covering the same slot,
        // added oldest-first — so the second is at the head of `_invPlacement`.
        let mut rig = Rig::new();
        let old_plate = 0x6000_0090;
        let new_plate = 0x6000_0091;
        for id in [old_plate, new_plate] {
            rig.add(
                id,
                WeenieDesc {
                    wielder_id: ME,
                    location: 0x200,
                    valid_locations: 0x200,
                    priority: 0x200,
                    ..WeenieDesc::default()
                },
                0x2,
            );
        }
        // A third piece on a DIFFERENT layer, covering the same slot and added last —
        // so it is at the very head, and an "any bit of `mask`" reading names it.
        let underlayer = 0x6000_0092;
        rig.add(
            underlayer,
            WeenieDesc {
                wielder_id: ME,
                location: 0x200,
                valid_locations: 0x200,
                priority: 0x1,
                ..WeenieDesc::default()
            },
            0x2,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        // Asking on layer 0x200 skips the head (its priority does not intersect) and
        // takes the NEWEST of the two that do.
        assert_eq!(c.object_at_location(0x200, 0x200), Some(new_plate));
        // A priority of 0 is the no-op filter the five single-slot call sites pass —
        // then the head really is the answer.
        assert_eq!(c.object_at_location(0x200, 0), Some(underlayer));
        // And a mask the head does not cover falls through it either way.
        assert_eq!(c.object_at_location(0x400, 0), None);

        // The silent refusal. The incoming piece's `_priority` collides with
        // `clothingPriorityMask` — so `AutoWearIsLegal`'s FIRST test fails — while
        // the colliding piece's `loc_` lies OUTSIDE
        // `inventoryMask & _valid_locations`, so the walk finds nobody to name.
        let mut rig2 = Rig::new();
        rig2.add(
            0x6000_00A0,
            WeenieDesc {
                wielder_id: ME,
                location: 0x200, // worn on the chest…
                valid_locations: 0x200,
                priority: 0x40, // …but on the layer the incoming item wants.
                ..WeenieDesc::default()
            },
            0x2,
        );
        let incoming = 0x6000_00A1;
        rig2.add(
            incoming,
            WeenieDesc {
                container_id: ME,
                valid_locations: 0x400, // the ABDOMEN — a slot nothing occupies.
                priority: 0x40,
                ..WeenieDesc::default()
            },
            0x2,
        );
        let types2 = rig2.types.clone();
        let it2 = move |id: u32| types2.get(&id).copied().unwrap_or(0);
        let c2 = ctx(&rig2, &it2, &no_trade, &no_hook, Split::default());
        assert_eq!(
            c2.clothing_priority_mask() & 0x40,
            0x40,
            "the layer collides"
        );
        assert_eq!(
            c2.inventory_mask() & 0x400,
            0,
            "…and the mask the walk gets is empty"
        );
        let p = auto_wear(&c2, incoming);
        assert_eq!(p.message, None, "no sentence at all: {p:?}");
        assert!(p.gesture.is_none(), "and still refused: {p:?}");
    }

    /// **§3.14.5's pair bits (A·R80): the LOW bit of each pair is LEFT**, the branch
    /// is keyed on the SLOT rather than on the item's bits, and the other side is
    /// tried only when `prefer_other_side` is set and the primary holds a *different*
    /// item. The old reading called the low bit RIGHT, which puts every left-side
    /// drop on the right hand.
    #[test]
    fn a_slot_pairs_low_bit_is_left_and_the_other_side_needs_the_flag() {
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let bracelet = |valid: u32| WeenieDesc {
            container_id: ME,
            valid_locations: valid,
            ..WeenieDesc::default()
        };

        // Nothing worn: the side picks the bit, low for LEFT and high for RIGHT.
        let mut rig = Rig::new();
        let band = 0x6000_00B0;
        rig.add(band, bracelet(WRIST_PAIR), 0x8);
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        for (side, want) in [(Side::Left, 0x10000u32), (Side::Right, 0x20000)] {
            match auto_wield(&c, band, side, true, true).gesture {
                Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                    assert_eq!(location as u32, want, "{side:?} takes its own bit")
                }
                other => panic!("{side:?}: {other:?}"),
            }
        }

        // **Keyed on the SLOT.** A one-sided bracelet carrying only the LEFT bit,
        // dropped on the RIGHT side, is still asked for 0x20000 — the side's own
        // `m_invLoc`, not the intersection with the item's word.
        let mut rig2 = Rig::new();
        let one_sided = 0x6000_00B1;
        rig2.add(one_sided, bracelet(0x10000), 0x8);
        let types2 = rig2.types.clone();
        let it2 = move |id: u32| types2.get(&id).copied().unwrap_or(0);
        let c2 = ctx(&rig2, &it2, &no_trade, &no_hook, Split::default());
        match auto_wield(&c2, one_sided, Side::Right, true, true).gesture {
            Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                assert_eq!(location as u32, 0x20000)
            }
            other => panic!("{other:?}"),
        }

        // The occupied path. Left wrist taken by something else:
        //   with `prefer_other_side` → the right wrist;
        //   without it → the PRIMARY's item is the blocker, and the cascade stows it.
        let mut rig3 = Rig::new();
        let worn = 0x6000_00B2;
        rig3.add(
            worn,
            WeenieDesc {
                wielder_id: ME,
                location: 0x10000,
                valid_locations: WRIST_PAIR,
                ..WeenieDesc::default()
            },
            0x8,
        );
        let fresh = 0x6000_00B3;
        rig3.add(fresh, bracelet(WRIST_PAIR), 0x8);
        let types3 = rig3.types.clone();
        let it3 = move |id: u32| types3.get(&id).copied().unwrap_or(0);
        let c3 = ctx(&rig3, &it3, &no_trade, &no_hook, Split::default());
        match auto_wield(&c3, fresh, Side::Left, true, true).gesture {
            Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. })) => {
                assert_eq!(location as u32, 0x20000, "the other side")
            }
            other => panic!("{other:?}"),
        }
        let p = auto_wield(&c3, fresh, Side::Left, true, false);
        assert_eq!(
            p.blocked.map(|b| b.blocking),
            Some(worn),
            "the PRIMARY's item is the blocker: {p:?}"
        );
    }

    /// §3.15.4: **`IsUseable()` is `~bits & 1`.** Bit 0 is `USEABLE_NO`, so an item is
    /// useable when that bit is CLEAR — not when the word is non-zero, which is how
    /// this client read it until A10 and why code 1 was unreachable for anything whose
    /// descriptor omitted the field.
    #[test]
    fn item_uses_reads_bit_zero_as_useable_no() {
        assert!(ItemUses(0).is_useable());
        assert!(!ItemUses(USEABLE_NO).is_useable());
        assert!(ItemUses(0x8).is_useable());
        // `USEABLE_SOURCE_CONTAINED_TARGET_SELF_OR_CONTAINED` = 0xA0008 — a healing
        // kit: source CONTAINED, target SELF | CONTAINED.
        let kit = ItemUses(0x000A_0008);
        assert!(kit.is_useable());
        assert!(kit.is_useable_targeted());
        assert!(kit.is_useable_self_target());
        assert_eq!(kit.least_limited_source_use(), USEABLE_CONTAINED);
        assert_eq!(kit.least_limited_target_use(), USEABLE_CONTAINED);
        // A wield-only source: `USEABLE_SOURCE_WIELDED_TARGET_REMOTE_NEVER_WALK`.
        assert_eq!(
            ItemUses(0x0060_0004).least_limited_source_use(),
            USEABLE_WIELDED
        );
    }

    /// **A1 board defect 18, end to end.** §3.15.1's four gates put a wielded item on
    /// code **2**, §3.15.2 forwards 2…7 into `UsingItem`, and case 2 is
    /// `PlaceInBackpack` — so a hotbar key on something you are already wielding sends
    /// an ordinary `0x0019 PutItemInContainer` and that is retail's unequip. There is
    /// no unwield path and no toggle state: the *classification* changes once
    /// `_wielderID` is yours.
    #[test]
    fn a_hotbar_key_on_a_wielded_item_unequips_it() {
        let mut rig = Rig::new();
        let sword = 0x6000_0041;
        rig.add(
            sword,
            WeenieDesc {
                wielder_id: ME,
                location: MELEE_WEAPON_LOC,
                valid_locations: MELEE_WEAPON_LOC,
                combat_use: 1,
                ..WeenieDesc::default()
            },
            0x1,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        assert_eq!(determine_use_result(&c, sword), UseResult::Stow);
        let step = use_object(&c, sword, &UseGate::default(), &mut UseClock::new(), false);
        let UseStep::Classified(out) = step else {
            panic!("a wielded item forwards through the 2..=7 gate: {step:?}");
        };
        assert_eq!(out.code, UseResult::Stow);
        assert!(
            matches!(
                out.plan.gesture,
                Some(Gesture::Item(ItemAction::PutItemInContainer { item, container, .. }))
                    if item.0 == sword && container.0 == ME
            ),
            "an ordinary 0x0019, not an unwield: {:?}",
            out.plan.gesture
        );
        // The same sword in the pack is code 3 again — one key, both halves, and
        // nothing remembers a toggle.
        rig.model.get_mut_for_test(sword).unwrap().weenie.wielder_id = 0;
        rig.model.get_mut_for_test(sword).unwrap().weenie.location = 0;
        rig.model
            .get_mut_for_test(sword)
            .unwrap()
            .weenie
            .container_id = ME;
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert_eq!(determine_use_result(&c, sword), UseResult::WieldRight);
    }

    /// §3.15.2's forwarding gate is `2 <= r <= 7`, so **code 8 is excluded** and a
    /// `BF_WIELD_LEFT` item falls into §3.15.3's ladder.
    ///
    /// **CORRECTED (A·R80): it does BOTH.** The useable arm sends `Event_UseEvent`
    /// (`0x0036`) and THEN calls `UsingItem(item, 1, 0)`, which re-classifies -- and
    /// the jump table's entry for 8 is `AutoWield(item, SLOT_SIDE_LEFT, 0, 1, 0, 1)`.
    /// So an item that is both left-wieldable and useable is **used *and* wielded
    /// left in one gesture**; it does not "use rather than wield", which is what this
    /// pinned before. Code 8 replaces nothing -- it rides after the Use. (Codes 2..7
    /// still replace it, and this test pins that half unchanged through `offhand`'s
    /// not-useable arm reaching step 8 with no send.)
    #[test]
    fn a_useable_left_wieldable_item_is_used_and_wielded_left() {
        let mut rig = Rig::new();
        // Left-wieldable and NOT useable (`USEABLE_NO`): step 8's arm.
        let offhand = 0x6000_0051;
        rig.add_word(
            offhand,
            WeenieDesc {
                container_id: ME,
                valid_locations: MELEE_WEAPON_LOC,
                useability: USEABLE_NO,
                ..WeenieDesc::default()
            },
            0x1,
            bf::WIELD_ON_USE | bf::WIELD_LEFT,
        );
        // Left-wieldable AND useable: step 7 wins, so it uses.
        let useable_offhand = 0x6000_0052;
        rig.add_word(
            useable_offhand,
            WeenieDesc {
                container_id: ME,
                valid_locations: MELEE_WEAPON_LOC,
                useability: 0x8,
                ..WeenieDesc::default()
            },
            0x1,
            bf::WIELD_ON_USE | bf::WIELD_LEFT,
        );
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        assert_eq!(determine_use_result(&c, offhand), UseResult::WieldLeft);
        let step = use_object(
            &c,
            offhand,
            &UseGate::default(),
            &mut UseClock::new(),
            false,
        );
        let UseStep::NotUseable(out) = step else {
            panic!("code 8 falls into the ladder and lands on step 8: {step:?}");
        };
        assert_eq!(out.code, UseResult::WieldLeft);
        assert!(matches!(
            out.plan.gesture,
            Some(Gesture::Item(ItemAction::GetAndWieldItem { location, .. }))
                if location as u32 & SHIELD_LOC != 0
        ));
        let step = use_object(
            &c,
            useable_offhand,
            &UseGate::default(),
            &mut UseClock::new(),
            false,
        );
        let UseStep::Send(out) = step else {
            panic!("both left-wieldable and useable: it uses ({step:?})");
        };
        // The `0x0036` goes out (that is what the `Send` rung IS) **and** the
        // trailing `UsingItem` re-classifies to 8, whose plan wields left. The
        // left-hand rewrite of §3.14.5b turns a melee weapon's `SLOT_SIDE_LEFT`
        // into `SHIELD_LOC`, so the wield asks for the same bit the not-useable
        // arm above does -- the two paths differ only in the send that precedes it.
        assert_eq!(out.code, UseResult::WieldLeft);
        assert!(
            matches!(
                out.plan.gesture,
                Some(Gesture::Item(ItemAction::GetAndWieldItem { item, location }))
                    if item.0 == useable_offhand && location as u32 & SHIELD_LOC != 0
            ),
            "the send rung carries the code-8 wield: {:?}",
            out.plan
        );
        // Codes 5/6/7 are the only ones that raise a notice and all three are inside
        // the 2..7 gate, so this rung's notice is None by construction.
        assert!(out.notice.is_none());
    }

    /// §6.23: the self-target gesture, whole. A target-useable item used with no
    /// selection enters `TARGET_MODE_USE_TARGET`; a completion naming the player's own
    /// id passes §6.23.5 because the item's target band carries `USEABLE_SELF`; and
    /// **a hotbar well holding the Main Pack names the player**, which is why kit → pack
    /// heals you.
    #[test]
    fn a_target_useable_item_enters_the_mode_and_completes_on_the_player() {
        let mut rig = Rig::new();
        // A healing kit: `USEABLE_SOURCE_CONTAINED_TARGET_SELF_OR_CONTAINED`, target
        // type = creature.
        let kit = 0x6000_0061;
        rig.add(
            kit,
            WeenieDesc {
                container_id: ME,
                useability: 0x000A_0008,
                target_type: TYPE_CREATURE,
                ..WeenieDesc::default()
            },
            0x100,
        );
        // A lockpick: target-useable, but NOT self-targetable.
        let pick = 0x6000_0062;
        rig.add(
            pick,
            WeenieDesc {
                container_id: ME,
                useability: 0x0008_0008,
                target_type: 0x40,
                ..WeenieDesc::default()
            },
            0x100,
        );
        let types = rig.types.clone();
        let it = move |id: u32| {
            // The player answers the is-creature virtual; the items do not.
            if id == ME {
                TYPE_CREATURE
            } else {
                types.get(&id).copied().unwrap_or(0)
            }
        };
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());

        // §6.23.1's ONE setter: target-useable, no selection.
        assert_eq!(
            use_object(&c, kit, &UseGate::default(), &mut UseClock::new(), false),
            UseStep::EnterTargetMode
        );
        // …and WITH a selection the mode is skipped and the 0x0035 goes out at once.
        let gate = UseGate {
            selection: Some(ME),
            ..UseGate::default()
        };
        assert!(matches!(
            use_object(&c, kit, &gate, &mut UseClock::new(), false),
            UseStep::UseWithTarget { target: ME, .. }
        ));
        // §6.23.4: the completion. The target IS the player, `IsUseable_SelfTarget`
        // is set, and the type gate passes → send, narrated "on" (a creature).
        assert!(matches!(
            target_acquired(&c, kit, ME, false),
            TargetStep::Send {
                on_creature: true,
                ..
            }
        ));
        // The lockpick refuses on row 6 — the target is the player and the source may
        // not be applied to yourself.
        assert_eq!(
            target_acquired(&c, pick, ME, false),
            TargetStep::Gate(TargetGate::Refused {
                message: target_refusal::NOT_ON_YOURSELF,
                source: pick,
                target: None,
            })
        );
    }

    /// §6.22.8's `IsOwnedByObject` domain, first clause: **the player owns itself**.
    /// Without it the toolbar's own pack cell — which IS the player object — takes
    /// §6.22.4's "not yet owned" branch, tries to stow the player, and is refused by
    /// §3.14.2 with *"You cannot place yourself in your inventory!"*. Board defect
    /// 16(b).
    #[test]
    fn the_player_object_is_owned_by_the_player() {
        let rig = Rig::new();
        let types = rig.types.clone();
        let it = move |id: u32| types.get(&id).copied().unwrap_or(0);
        let no_trade = |_: u32| 0u32;
        let no_hook = |_: u32| Hook::default();
        let c = ctx(&rig, &it, &no_trade, &no_hook, Split::default());
        assert!(c.owned_by_player(ME));
        // …and it is still not a legal thing to put IN a container (§3.14.2 step 2
        // keeps its own `item == player` test, which is where the sentence comes from).
        assert_eq!(
            is_item_legal(&c, ME).map_err(|p| p.message),
            Err(Some(refusal::SELF_IN_CONTAINER))
        );
    }

    /// §3.14.10's `BF_*` table is consumed: the two bits that used to answer
    /// "cannot judge" now answer.
    #[test]
    fn the_bitfield_table_is_read_rather_than_guessed() {
        assert_eq!(Flags::stuck(bf::STUCK), Some(true));
        assert_eq!(Flags::stuck(0), Some(false));
        assert_eq!(Flags::openable(bf::OPENABLE), Some(true));
        assert_eq!(Flags::openable(0), Some(false));
        // The three §3.15 reads, by value.
        assert_eq!(bf::REQUIRES_PACKSLOT, 0x0080_0000);
        assert_eq!(bf::WIELD_ON_USE, 0x2000_0000);
        assert_eq!(bf::WIELD_LEFT, 0x4000_0000);
        // …and the one the wire parser also acts on.
        assert_eq!(bf::INCLUDES_SECOND_HEADER, 0x0400_0000);
    }
}

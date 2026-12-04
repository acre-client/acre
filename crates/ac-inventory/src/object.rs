//! One object, in both trees — `specs/world/inventory.md` §3.7, §3.8, §3.11, §3.12.
//!
//! The client keeps *two* trees over the same objects and they are not the same tree
//! (§1). This type carries both halves side by side, because that is the only place
//! their disagreements are visible:
//!
//! - the **physical** half ([`ObjectNode::parent`] / [`ObjectNode::children`]) — which
//!   model is drawn attached to which, at which `CSetup` holding location;
//! - the **logical** half ([`ObjectNode::weenie`]) — who owns the item and which
//!   equipment slots it covers.

use crate::enums::{ts, PositionState, BF_REQUIRES_PACKSLOT, READY_SLOT_LOC};

/// One entry of a parent's `CHILDLIST`: the child and the holding location it hangs
/// from. Retail's list also stores the resolved part number and frame; those come out
/// of the parent's Setup record, which this crate does not read (see
/// [`crate::model::InventoryModel::accept_holding_location`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChildLink {
    pub id: u32,
    /// The `CSetup` holding-location key (§3.8) — **not** an `INVENTORY_LOC` mask.
    pub location_id: u32,
}

/// The logical half of a `PublicWeenieDesc` (§3.10/§3.11/§3.12) — the five fields the
/// inventory tree is built from, plus the three `IsContainer` inputs.
///
/// Absent and zero are the same thing here on purpose: §3.7's classification tests
/// `_containerID != 0` and `_location != 0`, so a descriptor that omits the field and
/// one that sends zero mean the same to the client. The *presence* of a field is a
/// wire fact and stays in `ac_proto::PublicWeenieDesc`, where the parity census reads
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WeenieDesc {
    pub container_id: u32,
    pub wielder_id: u32,
    /// `INVENTORY_LOC` coverage — the slots the item currently occupies.
    pub location: u32,
    /// `INVENTORY_LOC` — every slot it *may* occupy. §4: advisory. `location` is not
    /// always a subset of it (3,333 retail creates say otherwise).
    pub valid_locations: u32,
    /// The paperdoll layering key. §5 leaves its exact semantics UNKNOWN.
    pub priority: u32,
    // `_bitfield` is not here: the object's one word lives in the model's id-keyed
    // table, [`crate::InventoryModel::bitfield`] (item BF2, `world/inventory.md` §3.14.10).
    pub items_capacity: u8,
    pub containers_capacity: u8,
    /// `_stackSize` and `_value` — rewritten by `0x0197 SetStackSize`
    /// (`messages-inbound.md` §3.8.3).
    pub stack_size: u32,
    pub value: u32,
    /// `_maxStackSize` — the ceiling `0x0197` is filtered against. A message asking
    /// for more is **dropped**, and does not clear the send gate.
    pub max_stack_size: u32,
    /// `_useability` — the `ITEM_USEABLE` word §3.15.4 wraps as `ItemUses`. It is
    /// code 1's whole test, and the test is **`~bits & 1`**: bit 0 is `USEABLE_NO`,
    /// so an item is useable when that bit is CLEAR, not when the word is non-zero.
    /// `_combatUse` below is the first of code 3's three.
    pub useability: u32,
    pub combat_use: u8,
    /// `_ammoType` — `AMMO_TYPE`, 0 = `AMMO_NONE` (`types/appraisal.md`). Read by
    /// `BlocksUseOfShield`'s launcher clause and `AutoWieldIsLegal`'s ammunition
    /// refusal (§3.14.7), and by §3.14.5b's ready-band ammo blocker.
    pub ammo_type: u16,
    /// `_targetType` — `ui/panels.md` §6.23.5 row 7's type gate: a targeted use is
    /// refused unless `source._targetType & target.ITEM_TYPE()` is non-zero.
    pub target_type: u32,
    /// `_effects` (`UIEffects`, PWD field 9). §6.23.4 step 3 reads **bit 0** — a
    /// mana stone whose bit is set is already charged and is simply used.
    pub effects: u32,
    /// `_structure` / `_maxStructure` — the item's condition, and the whole input
    /// to `ui/widgets.md` §4.2's **structure bar** (cell element `0x10000348`):
    /// `_structure / _maxStructure`, hidden when `_maxStructure` is 0 and hidden
    /// again at a ratio of exactly 1.0, so only a DAMAGED item wears one. It
    /// shares its pixels with the capacity bar, which is why a client must
    /// implement both rules or the two collide.
    pub structure: u32,
    /// `_workmanship` in hundredths (the descriptor's float; `Eq` kept) — a salvage bag's
    /// average workmanship (item EXT14).
    pub workmanship_centi: u32,
    pub max_structure: u32,
    /// `_material_type` — `ui/panels.md` §6.34.3's `IsValidMaterialType` input and the
    /// Salvage Multiple clause's operand (item SV1); 0 when the descriptor carries none.
    pub material_type: u32,
    /// `_wcid` — §3.15.1 gate 4's `IsComponentPack` membership key (item IM1).
    pub wcid: u32,
}

impl WeenieDesc {
    /// `ACCWeenieObject::IsContainer` (§3.11) — which of `CObjectInventory`'s two
    /// lists this object files *into* when it is the container, and which list it
    /// files *under* when it is the content.
    /// `_itemsCapacity` as retail holds it (`ui/panels.md` §6.26.2, A·R289): the wire byte
    /// **sign-extended** (`MOVSX`), so `0xFF` is −1 (growable) and `0x80`–`0xFE` are −128 … −2;
    /// an absent header bit 0x2 reads 0 (`PublicWeenieDesc::Reset` runs first).
    pub fn items_capacity_signed(&self) -> i32 {
        i32::from(self.items_capacity as i8)
    }

    /// `_containersCapacity`, sign-extended the same way (header bit 0x4).
    pub fn containers_capacity_signed(&self) -> i32 {
        i32::from(self.containers_capacity as i8)
    }

    /// `ACCWeenieObject::IsContainer` (§3.11) over this descriptor and the object's
    /// `_bitfield` word (item BF2: the word is read from the one table, so it is passed in).
    pub fn is_container_with(&self, bitfield: u32) -> bool {
        bitfield & BF_REQUIRES_PACKSLOT != 0
            || self.items_capacity != 0
            || self.containers_capacity != 0
    }

    /// §3.12's join: a wielded item is a model child iff its coverage lands in the
    /// six held slots.
    pub fn is_held(&self) -> bool {
        self.location & READY_SLOT_LOC != 0
    }

    /// Wielded but not held — armour, clothing, jewellery. Drawn by changing the
    /// wielder's own `ObjDesc`; it never gets a physical parent (§3.12, and 45,854
    /// retail creates with no exception).
    pub fn is_worn(&self) -> bool {
        self.location != 0 && !self.is_held()
    }
}

/// One object as both trees see it.
#[derive(Debug, Clone, Default)]
pub struct ObjectNode {
    pub id: u32,
    /// `false` while this is only a placeholder — `CObjectMaint::GetNullObject` makes
    /// one when a `CHILDREN` list names an object the client has not been told about
    /// (§3.9). A stub is *in* the object table, so §3.6's dispatch gate finds it and
    /// compares against its zeroed `update_times`, exactly as retail does.
    pub created: bool,

    // --- the physical tree (§3.8) ---
    pub parent: Option<u32>,
    pub children: Vec<ChildLink>,
    /// The whole `PhysicsState` word. `SetState` replaces it; §3.8's `HIDDEN_PS` rule
    /// sets and clears `NODRAW_PS` in it.
    pub state: u32,
    /// The placement-frame key last applied to the part array (§3.2 step 4).
    pub placement_id: Option<u32>,
    /// `objcell_id`. `0` means "not in a cell" — which for a contained item is not an
    /// accident but a rule (§4: 1,145,891 contained creates, every one with `0`).
    pub cell: u32,
    pub in_world: bool,
    /// `CPhysicsObj::update_times[9]` (§3.1/§3.6).
    pub update_times: [u16; ts::COUNT],
    /// `CPhysicsObj::m_velocityVector` — what `0xF74E VectorUpdate` pushes
    /// (`net/messages-inbound.md` §3.7.10), already through `set_velocity`'s
    /// `max_velocity` clamp. Zero until one arrives.
    ///
    /// Nothing integrates it yet: only the local player has a `Sim`, and the
    /// player is exactly the object §3.7.10 vetoes. The three other states that
    /// section says `set_velocity` touches — `jumped_this_frame`, `update_time`
    /// and the `0x80` transient bit — belong to a `CPhysicsObj` this client does
    /// not instantiate for a remote object, and are NOT modelled here rather than
    /// modelled unread (filed in `client/BACKLOG.md`).
    pub velocity: [f32; 3],
    /// `CPhysicsObj::m_omegaVector` (§3.7.10) — a bare store, no clamp. The
    /// retail server sets it in 16 of 394,077 messages.
    pub omega: [f32; 3],

    // --- the logical tree (§3.10) ---
    pub weenie: WeenieDesc,
    /// `CObjectInventory::_itemsList` — the "main pack".
    pub items: Vec<u32>,
    /// `CObjectInventory::_containersList` — the pack slots.
    pub containers: Vec<u32>,
    /// §3.10 step 3: the client tracks wielding **only for the local player**. A sword
    /// held by an NPC has a `_wielderID` in its descriptor and is entered into no
    /// inventory list at all.
    pub player_wielded: bool,
    /// §3.10's resend latch (the object's `+0x58`, separate from its `+0x50`
    /// `CObjectInventory` binding): set when a notify-flagged descriptor tried to
    /// move the object and the client asked for `0xF6EA ForceObjdesc` instead;
    /// the next notify-flagged descriptor clears it and applies in full.
    pub resend_latch: bool,
    /// The `WTimeStamper` stamp for key `0x1000C` (`StatType::Int << 16 | StackSize`),
    /// the one key this crate needs — `types/updates.md` §3.5.2's rule, applied to
    /// `0x0197 SetStackSize`.
    ///
    /// **A deliberate, marked duplication.** `ac-object::TimeStamper` implements the
    /// same law over the whole key space, but `ac-inventory` sits beside `ac-object`
    /// on `ac-proto` and may not depend on it (`client/CLAUDE.md`'s dependency
    /// direction). One key's worth is inlined here rather than adding that edge;
    /// recorded in `client/BACKLOG.md`.
    pub stack_stamp: Option<u8>,
}

impl ObjectNode {
    pub fn new(id: u32) -> ObjectNode {
        ObjectNode {
            id,
            created: true,
            ..ObjectNode::default()
        }
    }

    /// A placeholder for an object a `CHILDREN` list named first (§3.9).
    pub fn stub(id: u32) -> ObjectNode {
        ObjectNode {
            id,
            created: false,
            ..ObjectNode::default()
        }
    }

    /// `ACCWeenieObject::DeterminePositionState` (§3.7), verbatim: two tests, in this
    /// order. A container id wins over everything, and "wielded" is decided by
    /// `location`, not by `wielder_id`.
    ///
    /// `BEING_REMOVED` is a local flag with no wire form, so it is the caller's to
    /// pass — this crate never sets it.
    pub fn position_state(&self) -> PositionState {
        if self.weenie.container_id != 0 {
            PositionState::InContainer
        } else if self.weenie.location != 0 {
            PositionState::Wielded
        } else {
            PositionState::In3dView
        }
    }

    pub fn instance_ts(&self) -> u16 {
        self.update_times[ts::INSTANCE]
    }

    pub fn child_index(&self, id: u32) -> Option<usize> {
        self.children.iter().position(|c| c.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enums::inventory_loc::*;

    #[test]
    fn container_id_wins_over_location() {
        // §3.7's two consequences, both of which a client gets wrong by writing the
        // tests in the other order or by keying on wielder_id.
        let mut o = ObjectNode::new(1);
        o.weenie.location = MELEE_WEAPON_LOC;
        o.weenie.wielder_id = 0x5000_0001;
        assert_eq!(o.position_state(), PositionState::Wielded);
        o.weenie.container_id = 0x5000_0002;
        assert_eq!(o.position_state(), PositionState::InContainer);
        // §4: rare (3 creates in the whole retail corpus) but real -- which is what
        // makes the ordering load-bearing rather than theoretical.
        o.weenie.container_id = 0;
        o.weenie.location = 0;
        assert_eq!(o.position_state(), PositionState::In3dView);
        // A wielder with no location is still not "wielded".
        assert_eq!(o.weenie.wielder_id, 0x5000_0001);
    }

    #[test]
    fn held_versus_worn_is_the_ready_slot_band() {
        let mut w = WeenieDesc::default();
        for loc in [
            MELEE_WEAPON_LOC,
            SHIELD_LOC,
            MISSILE_WEAPON_LOC,
            MISSILE_AMMO_LOC,
            HELD_LOC,
            TWO_HANDED_LOC,
        ] {
            w.location = loc;
            assert!(w.is_held(), "{loc:#010x} is a ready slot");
            assert!(!w.is_worn());
        }
        for loc in [ARMOR_LOC, CLOTHING_LOC & 0x1FF, JEWELRY_LOC & 0x8000] {
            w.location = loc;
            assert!(!w.is_held(), "{loc:#010x} is worn, not held");
            assert!(w.is_worn());
        }
        w.location = 0;
        assert!(!w.is_held() && !w.is_worn());
    }

    #[test]
    fn is_container_is_a_three_way_or() {
        let mut w = WeenieDesc::default();
        assert!(!w.is_container_with(0));
        assert!(w.is_container_with(BF_REQUIRES_PACKSLOT));
        w.items_capacity = 1;
        assert!(w.is_container_with(0));
        w.items_capacity = 0;
        w.containers_capacity = 1;
        assert!(w.is_container_with(0));
    }
}

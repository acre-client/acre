//! The vocabularies the two trees are keyed by — `specs/world/inventory.md` §3.4,
//! §3.7, §3.8 and §3.12.
//!
//! Three unrelated kinds of "location" live within a few bytes of each other in the
//! same messages and are the easiest thing in M6 to confuse:
//!
//! - **`location_id`** (`ParentEvent` +12, `PhysicsDesc` PARENT's second word) is a
//!   `CSetup` **holding-location key** — a small integer looked up in the *parent's*
//!   Setup record. Retail sends five of them. [`ParentLocation`].
//! - **`placement_id`** (`ParentEvent` +16, `PhysicsDesc.ANIMFRAME_ID`) is a
//!   placement-frame key applied to the *child's* own part array, and §4 shows it is a
//!   function of `location_id`.
//! - **`location` / `valid_locations` / `priority`** (PublicWeenieDesc) are
//!   `INVENTORY_LOC` **bitmasks** — equipment coverage, not attachment points.

/// `INVENTORY_LOC` — the equip/coverage bitmask (§3.12). Only the bands the spec
/// names are defined here; the individual clothing/armour slot bits are M12's
/// paperdoll problem, not M6's.
pub mod inventory_loc {
    pub const CLOTHING_LOC: u32 = 0x0800_01FF;
    pub const ARMOR_LOC: u32 = 0x0000_7E00;
    pub const JEWELRY_LOC: u32 = 0x7C0F_8000;

    pub const MELEE_WEAPON_LOC: u32 = 0x0010_0000;
    pub const SHIELD_LOC: u32 = 0x0020_0000;
    pub const MISSILE_WEAPON_LOC: u32 = 0x0040_0000;
    pub const MISSILE_AMMO_LOC: u32 = 0x0080_0000;
    pub const HELD_LOC: u32 = 0x0100_0000;
    pub const TWO_HANDED_LOC: u32 = 0x0200_0000;
}

/// `READY_SLOT_LOC` — the union of the six held slots, and **the join between the two
/// trees** (§1/§3.12). A wielded item is a model child iff its `location` lands here;
/// anything else wielded is *worn*, drawn through the wielder's own `ObjDesc`, and
/// never gets a physical parent.
pub const READY_SLOT_LOC: u32 = inventory_loc::MELEE_WEAPON_LOC
    | inventory_loc::SHIELD_LOC
    | inventory_loc::MISSILE_WEAPON_LOC
    | inventory_loc::MISSILE_AMMO_LOC
    | inventory_loc::HELD_LOC
    | inventory_loc::TWO_HANDED_LOC;

/// The `CSetup` holding-location keys retail actually sends — §4: exactly five, out of
/// 495,567 captured `ParentEvent`s. The names are DERIVED (`xref:ParentLocation.cs`,
/// corroborated by `dat/setup.md`'s independent finding that retail Setups define keys
/// 0–9); the *value set* is CONFIRMED from the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ParentLocation {
    RightHand,
    LeftHand,
    Shield,
    LeftWeapon,
    LeftUnarmed,
}

impl ParentLocation {
    pub fn from_id(id: u32) -> Option<ParentLocation> {
        Some(match id {
            1 => ParentLocation::RightHand,
            2 => ParentLocation::LeftHand,
            3 => ParentLocation::Shield,
            8 => ParentLocation::LeftWeapon,
            9 => ParentLocation::LeftUnarmed,
            _ => return None,
        })
    }

    pub fn id(self) -> u32 {
        match self {
            ParentLocation::RightHand => 1,
            ParentLocation::LeftHand => 2,
            ParentLocation::Shield => 3,
            ParentLocation::LeftWeapon => 8,
            ParentLocation::LeftUnarmed => 9,
        }
    }

    /// §4: `placement_id` is a **function** of `location_id` — `{1→1, 2→3, 3→6, 8→1,
    /// 9→1}`, with no exception in any of the 495,567 captured events. A client that
    /// sends or expects anything else is inventing.
    pub fn placement_id(self) -> u32 {
        match self {
            ParentLocation::RightHand => 1,
            ParentLocation::LeftHand => 3,
            ParentLocation::Shield => 6,
            ParentLocation::LeftWeapon => 1,
            ParentLocation::LeftUnarmed => 1,
        }
    }
}

/// `PhysicsTimeStamp` — the nine slots of `CPhysicsObj::update_times`, in the wire
/// order `PhysicsDesc` sends them (`messages-inbound.md` §3.7.4 row 20).
///
/// Three of them matter to M6, and **which one gates what is the whole of §3.6**: the
/// dispatch gate reads `INSTANCE`, and the mutation gate inside each `Do*` reads
/// `POSITION` (parent/pickup) or `STATE` (setstate). A single "last timestamp" per
/// object is not enough.
pub mod ts {
    pub const POSITION: usize = 0;
    pub const MOVEMENT: usize = 1;
    pub const STATE: usize = 2;
    pub const VECTOR: usize = 3;
    pub const TELEPORT: usize = 4;
    pub const SERVER_CONTROLLED_MOVE: usize = 5;
    pub const FORCE_POSITION: usize = 6;
    pub const OBJDESC: usize = 7;
    pub const INSTANCE: usize = 8;
    pub const COUNT: usize = 9;
}

/// The two `PhysicsState` bits §3.8's inheritance rule names, and the mask of the
/// enum's 25 named bits.
///
/// `SetState` replaces the whole word — it is not a set/clear delta (§3.4/§4) — so the
/// rest of the enum needs no names here: the client stores the word and the render
/// lane reads the bits it cares about. Retail uses 15 of the 25 and 20 distinct whole
/// words (§6).
pub const NODRAW_PS: u32 = 0x0000_0020;
pub const HIDDEN_PS: u32 = 0x0000_4000;
/// `STATIC_PS` — bit 0 (`render/lighting.md` §3.2.1/§3.1): a light-bearing object
/// whose state has this bit tags its `LIGHTLIST` entries STATIC, so they are offered
/// to the STATIC world-light list (the cell burn, §3.4.2) and NOT to the per-frame
/// dynamic list. A creature or a wielded item has it CLEAR — its light is dynamic.
pub const STATIC_PS: u32 = 0x0000_0001;
/// `LIGHTING_ON_PS` — bit 0x800 (`render/lighting.md` §3.2.1(b)): the object emits its
/// `CSetup`'s `LIGHTINFO`s. It arrives only in the server's `PhysicsState` word (a
/// create's `PhysicsDesc.state` or a `0xF74B SetState`) or from a `SetLightHook`; a
/// player object never carries it. A change of this bit builds/destroys the LIGHTLIST.
pub const LIGHTING_ON_PS: u32 = 0x0000_0800;
/// The two collision bits `set_hidden` swaps (`world/portalspace.md` §8.1.2 step 4;
/// values `physics/collision.md` §3.1's enum line): a bubbly character clears
/// `REPORT_COLLISIONS_PS` and sets `IGNORE_COLLISIONS_PS` — it is intangible — and
/// the way out mirrors it. `ac_physics::object::state_bits` names the same two for
/// the collision walk; these are the tree's copy, because the tree owns the word.
pub const REPORT_COLLISIONS_PS: u32 = 0x0000_0008;
pub const IGNORE_COLLISIONS_PS: u32 = 0x0000_0010;
/// `CLOAKED_PS` — bit 0x100000 (`physics/collision.md` §3.14.5's impact word): an owner
/// with it set skips every `CPhysicsPart::SetTranslucency` (`render/sky.md` §3.6.1 gate
/// (a), `render/camera.md` §3.7.1 item 2, `render/particles.md` §3.6).
pub const CLOAKED_PS: u32 = 0x0010_0000;
/// Bits 0..=24 — the named half of `PhysicsState`. §6 gates every captured `state`
/// word against this.
pub const PHYSICS_STATE_NAMED: u32 = 0x01FF_FFFF;

/// `PositionState` (§3.7) — where an object is, as
/// `ACCWeenieObject::DeterminePositionState` decides it. Two tests, and the order is
/// load-bearing: a container id wins over everything, and "wielded" is decided by
/// `_location`, **not** by `_wielderID`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionState {
    In3dView = 0,
    Wielded = 1,
    InContainer = 2,
    BeingRemoved = 3,
}

/// `PublicWeenieDesc::BitfieldIndex::BF_REQUIRES_PACKSLOT` — one of the three tests
/// `ACCWeenieObject::IsContainer` makes (§3.11). Note this is a bit of the PWD's
/// `bitfield` **field**, not of its flag header.
pub const BF_REQUIRES_PACKSLOT: u32 = 0x0080_0000;
/// `BF_INCLUDES_SECOND_HEADER` — recorded next to its sibling because §3.11 names it
/// and because it is what `messages-inbound.md` §3.7.5 calls "a second header word
/// follows".
pub const BF_INCLUDES_SECOND_HEADER: u32 = 0x0400_0000;

/// `max_velocity` (`physics/movement.md` §3.4's table, `.rdata` 0x3c6b04) — the
/// hard clamp inside `CPhysicsObj::set_velocity`.
///
/// **A third copy of a constant `ac-physics` already holds twice**
/// (`collide::MAX_VELOCITY`, `state::MAX_VELOCITY`), and deliberate: this crate
/// sits on `ac-proto` + `ac-types` and may not depend on `ac-physics`
/// (`client/CLAUDE.md`'s dependency direction), while `net/messages-inbound.md`
/// §3.7.10 makes the clamp part of what a `0xF74E` *writes*. Same reason
/// [`is_newer`] — `CPhysicsObj::is_newer` — lives here. Recorded in `03-CANON.md`.
pub const MAX_VELOCITY: f32 = 50.0;

/// The clamp `CPhysicsObj::set_velocity` applies: normalise and scale to
/// [`MAX_VELOCITY`], leaving anything at or under it untouched.
pub fn cap_velocity(v: [f32; 3]) -> [f32; 3] {
    let s2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if s2 <= MAX_VELOCITY * MAX_VELOCITY {
        return v;
    }
    let k = MAX_VELOCITY / s2.sqrt();
    [v[0] * k, v[1] * k, v[2] * k]
}

/// `CPhysicsObj::is_newer(a, b)` — *b is newer than a* on a wrapping 16-bit counter,
/// taking the shorter way round the circle (§3.6). Equality is **not** "newer", which
/// is the difference between §3.6's middle case and its first one.
pub fn is_newer(a: u16, b: u16) -> bool {
    let d = (i32::from(a) - i32::from(b)).abs();
    if d < 0x8000 {
        a < b
    } else {
        b < a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_slot_is_the_union_of_the_six_held_slots() {
        // §3.12 states the band as a literal; this asserts the union agrees with it,
        // so a typo in either half cannot pass unnoticed.
        assert_eq!(READY_SLOT_LOC, 0x03F0_0000);
    }

    #[test]
    fn the_five_holding_keys_and_their_placement_function() {
        // §4's table, both directions.
        for (id, place) in [(1u32, 1u32), (2, 3), (3, 6), (8, 1), (9, 1)] {
            let l = ParentLocation::from_id(id).expect("retail key");
            assert_eq!(l.id(), id);
            assert_eq!(l.placement_id(), place, "location_id {id}");
        }
        // Everything else is outside the observed set -- including 0, which retail
        // Setups define but never send.
        for id in [0u32, 4, 5, 6, 7, 10, 0xFFFF_FFFF] {
            assert!(ParentLocation::from_id(id).is_none(), "{id}");
        }
    }

    #[test]
    fn is_newer_wraps_the_short_way_and_equality_is_not_newer() {
        assert!(is_newer(1, 2));
        assert!(!is_newer(2, 1));
        // Equality: the case §3.6 turns into "apply", not "queue".
        assert!(!is_newer(7, 7));
        // Across the wrap: 0xFFFF -> 1 is forward by 2.
        assert!(is_newer(0xFFFF, 1));
        assert!(!is_newer(1, 0xFFFF));
        // Exactly half a circle apart is "the long way round" by the |d| < 0x8000
        // test, so the comparison inverts.
        assert!(!is_newer(0, 0x8000));
        assert!(is_newer(0x8000, 0));
    }

    #[test]
    fn physics_state_named_mask_covers_bits_0_to_24() {
        assert_eq!(PHYSICS_STATE_NAMED.count_ones(), 25);
        assert_eq!(PHYSICS_STATE_NAMED & NODRAW_PS, NODRAW_PS);
        assert_eq!(PHYSICS_STATE_NAMED & HIDDEN_PS, HIDDEN_PS);
    }
}

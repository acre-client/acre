//! The inventory tree — the client's first stateful game model.
//!
//! Implemented strictly from `../specs/world/inventory.md` (roadmap 6.1), which builds
//! on WE·R3 (`net/messages-inbound.md` §3.7) and M5. Everything M6's inbound half
//! needs and nothing else: the container/wield model, the four item-state events, and
//! the mutation each one performs. The client→server inventory GameActions are C6.2
//! and are not here.
//!
//! ## The one thing to understand first
//!
//! **There are two trees over the same objects, and they are not the same tree.**
//!
//! - The **physical** tree ([`ObjectNode::parent`] / [`ObjectNode::children`]) says
//!   which *model* is drawn attached to which, at which attachment point. Its slot key
//!   is a `CSetup` **holding location** — a small integer (retail sends five of them:
//!   [`ParentLocation`]) looked up in the *parent's* Setup record. It is carried by
//!   `PhysicsDesc`'s PARENT/CHILDREN and mutated by `ParentEvent` and `PickupEvent`.
//! - The **logical** tree ([`WeenieDesc`]) says who *owns* the item and which
//!   equipment slots it covers. It is `container_id` / `wielder_id` plus the
//!   `INVENTORY_LOC` bitmasks, and it arrives only on ObjectCreate/UpdateObject.
//!
//! **They join at `location`, not at the ids.** A wielded item is a model child iff its
//! `location` lands in [`READY_SLOT_LOC`]; worn armour and clothing have a wielder and
//! a location but *never* a physical parent — they are drawn by changing the wielder's
//! own appearance. Over 45,854 worn creates in the retail corpus there is not one
//! exception.
//!
//! ## What the spec makes non-obvious, and this crate therefore makes explicit
//!
//! - **`ParentEvent`'s ids are `{parent, child}`, in that order**, and the instance
//!   stamp belongs to the *parent* while the position stamp belongs to the *child*.
//!   Reading them the other way round builds the tree upside down and every subsequent
//!   check still "works".
//! - **The dispatch gate is three-way.** Only an *equal* instance stamp applies; a
//!   *newer* one queues the message until the create it belongs to arrives, and an
//!   older one is dropped. "Newer wins" is the natural implementation and it is wrong.
//! - **Each message runs two gates on two different stamps** — `INSTANCE` for
//!   dispatch, then `POSITION` or `STATE` for the mutation. One "last timestamp" per
//!   object is not enough.
//! - **`location_id` (a Setup key) and `location` (an `INVENTORY_LOC` mask) are
//!   different kinds of thing** and travel a few bytes apart. See [`enums`].
//! - **`CHILDREN` is authoritative, not additive**: it detaches everything first, so a
//!   create that omits a child detaches it.
//! - **`SetState` replaces the whole state word**; it is not a set/clear delta.
//! - **Invisibility is inherited on attach and released on detach** — skip it and a
//!   hidden wielder leaves a floating sword behind.
//! - **`ObjectDelete` is 12 bytes on the wire and 10 to the client.** The sender
//!   aligns, the receiver does not; a decoder that holds it to the client's own rule
//!   rejects all of retail's traffic.
//! - **A contained item has no position, and a contained item can also be wielded.**
//!   The second is rare (3 creates in the whole retail corpus) and is exactly what
//!   makes §3.7's "container wins" ordering load-bearing.
//!
//! ## Verified by
//!
//! `cargo xtask parity inv-state` — every item-state event, delete, create and update
//! in the corpus' retail partition decoded to exact consumption *and applied*, with
//! `inventory.md` §6's run of record reproduced and the object graph held to §6 `[C]`'s
//! invariants at the end of every capture.

pub mod enums;
pub mod model;
pub mod name;
pub mod nodes;
pub mod object;
pub mod place;

#[cfg(test)]
mod tests;

pub use enums::{
    cap_velocity, inventory_loc, is_newer, ts, ParentLocation, PositionState,
    BF_INCLUDES_SECOND_HEADER, BF_REQUIRES_PACKSLOT, HIDDEN_PS, IGNORE_COLLISIONS_PS, MAX_VELOCITY,
    NODRAW_PS, PHYSICS_STATE_NAMED, READY_SLOT_LOC, REPORT_COLLISIONS_PS,
};
pub use model::{
    AnswerOutcome, CensusCompat, Consistency, CreateRoute, Dispatch, InventoryModel, SlotEvent,
    AUTONOMY_DEFAULT, FORCE_OBJDESC_TIMEOUT, NONVISIBLE_OBJECT_DESTRUCTION_TIME,
    SPLIT_LATCH_TIMEOUT,
};
pub use name::{object_name, pluralise, NameParts, NameType, BF_STRIP_LEADING_PLUS};
pub use object::{ChildLink, ObjectNode, WeenieDesc};
pub use place::{
    attempt_merge, attempt_place_in_3d, attempt_to_place_in_container, auto_sort, auto_wear,
    auto_wield, is_drag_into_container_legal, place_in_backpack, will_item_fit_in_container,
    Blocked, Ctx as PlaceCtx, Facts, Gesture, Hook, Plan, Side, Split,
};

//! The mutation law, message by message — `specs/world/inventory.md` §3.2–§3.11.
//!
//! Ordering is what these test. Every one of the traps §4 names is a *sequence* of two
//! or three messages that individually look fine: a stamp arriving out of order, a
//! child named before its parent exists, a `CHILDREN` list that omits somebody, an
//! attach that has to undo a previous one. A decoder test cannot see any of them.

use ac_proto::objects::{
    ObjDesc, ObjectCreate, ObjectMessage, PhysicsDesc, PhysicsTimestampPack, Position,
    PositionPack, PublicWeenieDesc,
};
use ac_types::ObjectId;

use crate::enums::inventory_loc::*;
use crate::enums::{ts, HIDDEN_PS, IGNORE_COLLISIONS_PS, NODRAW_PS, REPORT_COLLISIONS_PS};
use crate::model::{Dispatch, InventoryModel};

// --- builders ------------------------------------------------------------------------

const PLAYER: u32 = 0x5000_0001;

/// PWD header bits (`messages-inbound.md` §3.7.5) for the five logical-tree fields.
struct Pwd(PublicWeenieDesc);

impl Pwd {
    fn new() -> Pwd {
        Pwd(PublicWeenieDesc::default())
    }
    fn container(mut self, id: u32) -> Pwd {
        self.0.container_id = Some(id);
        self
    }
    fn wielder(mut self, id: u32) -> Pwd {
        self.0.wielder_id = Some(id);
        self
    }
    fn location(mut self, loc: u32) -> Pwd {
        self.0.location = Some(loc);
        self
    }
    fn items_capacity(mut self, n: u8) -> Pwd {
        self.0.items_capacity = Some(n);
        self
    }
}

/// An ObjectCreate carrying only the physics the tree reads.
fn create(gid: u32) -> ObjectCreate {
    ObjectCreate {
        gid: ObjectId(gid),
        obj_desc: ObjDesc::default(),
        physics: PhysicsDesc::default(),
        weenie: PublicWeenieDesc::default(),
    }
}

fn at_cell(mut oc: ObjectCreate, cell: u32) -> ObjectCreate {
    oc.physics.pos = Some(Position {
        objcell_id: cell,
        origin: [0.0; 3],
        quat: [1.0, 0.0, 0.0, 0.0],
    });
    oc
}

fn with_instance(mut oc: ObjectCreate, inst: u16) -> ObjectCreate {
    oc.physics.timestamps[ts::INSTANCE] = inst;
    oc
}

fn msg(oc: ObjectCreate) -> ObjectMessage {
    ObjectMessage::ObjectCreate(Box::new(oc))
}

fn parent_event(parent: u32, child: u32, location_id: u32, inst: u16, pos: u16) -> ObjectMessage {
    ObjectMessage::ParentEvent {
        parent_id: ObjectId(parent),
        child_id: ObjectId(child),
        location_id,
        placement_id: crate::ParentLocation::from_id(location_id).map_or(0, |l| l.placement_id()),
        ts: PhysicsTimestampPack {
            instance_ts: inst,
            kind_ts: pos,
        },
    }
}

fn pickup(object: u32, inst: u16, pos: u16) -> ObjectMessage {
    ObjectMessage::PickupEvent {
        object_id: ObjectId(object),
        ts: PhysicsTimestampPack {
            instance_ts: inst,
            kind_ts: pos,
        },
    }
}

fn set_state(object: u32, state: u32, inst: u16, st: u16) -> ObjectMessage {
    ObjectMessage::SetState {
        object_id: ObjectId(object),
        state,
        ts: PhysicsTimestampPack {
            instance_ts: inst,
            kind_ts: st,
        },
    }
}

fn delete(object: u32, inst: u16) -> ObjectMessage {
    ObjectMessage::ObjectDelete {
        object_id: ObjectId(object),
        instance_ts: inst,
        pad: 0,
    }
}

/// A model holding a player and a sword, both at instance stamp `inst`.
fn player_and_sword(inst: u16) -> InventoryModel {
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(
        at_cell(create(PLAYER), 0x00AB_0100),
        inst,
    )));
    m.apply(&msg(with_instance(create(0x5000_0002), inst)));
    m
}

fn ok(m: &InventoryModel) {
    m.check_consistency().expect("model stayed consistent");
}

// --- §3.6: the three-way dispatch gate -----------------------------------------------

#[test]
fn equal_instance_applies_newer_queues_older_drops() {
    let mut m = player_and_sword(7);

    // Older: dropped outright. Nothing changes.
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 6, 1)),
        Dispatch::OldInstance
    );
    assert_eq!(m.parent_of(0x5000_0002), None);

    // Newer: **queued, not applied**. This is the case a "newest wins" implementation
    // gets wrong -- it would attach the sword to an instance of the player the server
    // has not described yet.
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 9, 1)),
        Dispatch::Queued
    );
    assert_eq!(m.parent_of(0x5000_0002), None);
    assert_eq!(m.queued_on(), Some(PLAYER));

    // Equal: applied.
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1)),
        Dispatch::Processed { mutated: true }
    );
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    ok(&m);
}

#[test]
fn the_mutation_gate_is_a_second_stamp_and_equal_is_a_no_op() {
    let mut m = player_and_sword(7);
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 5)),
        Dispatch::Processed { mutated: true }
    );

    // Same position stamp: passes dispatch, changes nothing (`is_newer` is strict).
    assert_eq!(
        m.apply(&pickup(0x5000_0002, 7, 5)),
        Dispatch::Processed { mutated: false }
    );
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));

    // One tick newer: now it acts.
    assert_eq!(
        m.apply(&pickup(0x5000_0002, 7, 6)),
        Dispatch::Processed { mutated: true }
    );
    assert_eq!(m.parent_of(0x5000_0002), None);
    ok(&m);
}

#[test]
fn position_and_state_stamps_are_independent_slots() {
    // §4: "a single last-timestamp field per object is not enough". Drive the position
    // stamp far ahead and a SetState with a small *state* stamp must still apply.
    let mut m = player_and_sword(7);
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 900));
    assert_eq!(
        m.apply(&set_state(0x5000_0002, 0x400, 7, 3)),
        Dispatch::Processed { mutated: true }
    );
    assert_eq!(m.get(0x5000_0002).unwrap().state, 0x400);
    ok(&m);
}

#[test]
fn instance_stamps_wrap_the_short_way() {
    // 0xFFFF is "one before" 0x0001, so an event stamped 0xFFFF against a stored
    // 0x0001 is OLD, not newer -- a naive `<` gets this backwards at the wrap.
    let mut m = player_and_sword(1);
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 0xFFFF, 1)),
        Dispatch::OldInstance
    );
    let mut m = player_and_sword(0xFFFF);
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 1, 1)),
        Dispatch::Queued
    );
}

// --- §3.2: the id order ---------------------------------------------------------------

#[test]
fn parent_event_ids_are_parent_then_child() {
    // §4's first gotcha. Reading them the other way round builds the tree upside down
    // and every later check still "works", so this asserts the direction explicitly.
    let mut m = player_and_sword(7);
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    assert_eq!(m.parent_of(PLAYER), None);
    let kids = &m.get(PLAYER).unwrap().children;
    assert_eq!(kids.len(), 1);
    assert_eq!(kids[0].id, 0x5000_0002);
    assert_eq!(kids[0].location_id, 1);
    // §3.2 step 4: the placement frame comes from the message, not from the location.
    assert_eq!(m.get(0x5000_0002).unwrap().placement_id, Some(1));
    ok(&m);
}

fn received_position(
    object: u32,
    cell: u32,
    placement: Option<u32>,
    inst: u16,
    pos: u16,
) -> ObjectMessage {
    ObjectMessage::UpdatePosition {
        gid: ObjectId(object),
        pos: PositionPack {
            flags: if placement.is_some() { 0x2 } else { 0 },
            objcell_id: cell,
            origin: [1.0, 2.0, 0.5],
            quat: [1.0, 0.0, 0.0, 0.0],
            velocity: None,
            placement_id: placement,
            has_contact: true,
            instance_ts: inst,
            position_ts: pos,
            teleport_ts: 0,
            force_position_ts: 0,
        },
    }
}

#[test]
fn a_position_to_a_parented_object_is_the_second_detach() {
    // `physics/animation.md` §3.14 "Detach": `HandleReceivedPosition` on a parented
    // object = `unset_parent`, `SetPlacementFrame(animframe_id)`, then the ordinary
    // position path. A dropped weapon comes off the hand and stands in the sent
    // cell at the sent placement — and NODRAW inherited from a hidden wielder is
    // undone with it (§3.8 step 4's inverse, inside `unset_parent`).
    let mut m = player_and_sword(7);
    m.apply(&set_state(PLAYER, HIDDEN_PS, 7, 1));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    assert_ne!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, 0);
    // Stale position stamp: gated off, nothing moves.
    assert_eq!(
        m.apply(&received_position(
            0x5000_0002,
            0x00AB_0101,
            Some(0x65),
            7,
            1
        )),
        Dispatch::Processed { mutated: false }
    );
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    // Newer: detached, re-posed, in the sent cell.
    assert_eq!(
        m.apply(&received_position(
            0x5000_0002,
            0x00AB_0101,
            Some(0x65),
            7,
            2
        )),
        Dispatch::Processed { mutated: true }
    );
    let sword = m.get(0x5000_0002).unwrap();
    assert_eq!(sword.parent, None);
    assert!(m.get(PLAYER).unwrap().children.is_empty());
    assert_eq!(sword.placement_id, Some(0x65));
    assert_eq!(sword.cell, 0x00AB_0101);
    assert!(sword.in_world);
    assert_eq!(sword.state & NODRAW_PS, 0);
    // A position with no placement keeps the key it had; an unknown object is
    // left alone, not stubbed.
    m.apply(&received_position(0x5000_0002, 0x00AB_0102, None, 7, 3));
    assert_eq!(m.get(0x5000_0002).unwrap().placement_id, Some(0x65));
    assert_eq!(
        m.apply(&received_position(0x5000_00FF, 0x00AB_0102, None, 7, 3)),
        Dispatch::Ignored
    );
    assert!(m.get(0x5000_00FF).is_none());
    ok(&m);
}

#[test]
fn a_hidden_change_on_the_parent_walks_the_children_both_ways() {
    // `portalspace.md` §8.1.2 / `inventory.md` §3.8 step 4: the arriving character
    // is HIDDEN until its un-bubble `SetState`; a weapon attached meanwhile is
    // NODRAW and ONLY `set_hidden`'s walk on the way out draws it. This is the
    // live shape of 2026-09-11: the tachi was in the tree, attached, and never
    // drawn, because nothing cleared the bit when the bubble ended.
    let mut m = player_and_sword(7);
    m.apply(&set_state(PLAYER, HIDDEN_PS, 7, 1));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    assert_ne!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, 0);
    // A re-sent identical word walks nothing (the XOR is empty).
    m.apply(&set_state(PLAYER, HIDDEN_PS, 7, 2));
    assert_ne!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, 0);
    // A change to another bit only: still no walk.
    m.apply(&set_state(PLAYER, HIDDEN_PS | 0x1, 7, 3));
    assert_ne!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, 0);
    // The un-bubble: HIDDEN cleared, the child draws again.
    m.apply(&set_state(PLAYER, 0x1, 7, 4));
    assert_eq!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, 0);
    // And back in: hidden again, the child goes with the body.
    m.apply(&set_state(PLAYER, HIDDEN_PS | 0x1, 7, 5));
    assert_ne!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, 0);
    ok(&m);
}

#[test]
fn the_instance_stamp_belongs_to_the_parent_not_the_child() {
    // Parent at 7, child at 300. The event carries ts1 = 7 -- the *parent's* stamp --
    // and must apply. An implementation that gated on the child would drop it.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7)));
    m.apply(&msg(with_instance(create(0x5000_0002), 300)));
    assert_eq!(
        m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1)),
        Dispatch::Processed { mutated: true }
    );
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    ok(&m);
}

#[test]
fn a_parent_can_hold_several_children_at_different_slots() {
    let mut m = player_and_sword(7);
    m.apply(&msg(with_instance(create(0x5000_0003), 7)));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1)); // right hand
    m.apply(&parent_event(PLAYER, 0x5000_0003, 3, 7, 1)); // shield
    assert_eq!(m.get(PLAYER).unwrap().children.len(), 2);
    ok(&m);
}

#[test]
fn re_attaching_to_the_same_parent_leaves_one_link() {
    // The corpus holds 2 re-parents; this is the shape that would otherwise leave the
    // parent listing a child it no longer has (see `set_parent`'s reordering note).
    let mut m = player_and_sword(7);
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 2, 7, 2));
    let kids = &m.get(PLAYER).unwrap().children;
    assert_eq!(kids.len(), 1);
    assert_eq!(kids[0].location_id, 2);
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    ok(&m);
}

#[test]
fn an_attach_is_always_a_move() {
    // §3.8 step 2: set_parent unsets first, so a child cannot end up in two lists.
    let mut m = player_and_sword(7);
    m.apply(&msg(with_instance(
        at_cell(create(0x5000_0009), 0x00AB_0100),
        7,
    )));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    m.apply(&parent_event(0x5000_0009, 0x5000_0002, 1, 7, 2));
    assert!(m.get(PLAYER).unwrap().children.is_empty());
    assert_eq!(m.get(0x5000_0009).unwrap().children.len(), 1);
    assert_eq!(m.parent_of(0x5000_0002), Some(0x5000_0009));
    ok(&m);
}

// --- §3.8: the HIDDEN rule -------------------------------------------------------------

#[test]
fn invisibility_is_inherited_on_attach_and_released_on_detach() {
    // Skip this and a hidden wielder leaves a floating sword behind.
    let mut m = player_and_sword(7);
    m.apply(&set_state(PLAYER, HIDDEN_PS, 7, 1));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    assert_eq!(
        m.get(0x5000_0002).unwrap().state & NODRAW_PS,
        NODRAW_PS,
        "§3.8 step 4: HIDDEN parent -> NODRAW child"
    );
    m.apply(&pickup(0x5000_0002, 7, 2));
    assert_eq!(
        m.get(0x5000_0002).unwrap().state & NODRAW_PS,
        0,
        "unset_parent performs the exact inverse"
    );
    ok(&m);
}

#[test]
fn a_visible_parent_leaves_the_childs_state_alone() {
    let mut m = player_and_sword(7);
    m.apply(&set_state(0x5000_0002, NODRAW_PS, 7, 1));
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    m.apply(&pickup(0x5000_0002, 7, 2));
    // The parent was never hidden, so detaching must not clear a NODRAW the object
    // set for its own reasons.
    assert_eq!(m.get(0x5000_0002).unwrap().state & NODRAW_PS, NODRAW_PS);
}

// --- §3.3 / §3.4 -----------------------------------------------------------------------

#[test]
fn pickup_detaches_and_leaves_the_world_and_touches_nothing_logical() {
    // The item is created FRESH inside the bag: §3.10's fresh-create path passes
    // notify = 0, so the descriptor's container applies at once. (A second create at
    // an equal stamp would be the notify-flagged delta, whose changed placement
    // triple is held back one round trip by the resend latch.)
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7)));
    let bag = 0x5000_0004;
    m.apply(&msg(with_instance(create(bag), 7)));
    let mut item = with_instance(at_cell(create(0x5000_0002), 0x00AB_0100), 7);
    item.weenie = Pwd::new().container(bag).0;
    m.apply(&msg(item));
    assert_eq!(m.get(0x5000_0002).unwrap().weenie.container_id, bag);

    m.apply(&pickup(0x5000_0002, 7, 9));
    let o = m.get(0x5000_0002).unwrap();
    assert_eq!(o.parent, None);
    assert!(!o.in_world);
    assert_eq!(o.cell, 0);
    // "PickupEvent touches nothing in the logical tree" (§3.3/§4).
    assert_eq!(o.weenie.container_id, bag);
    assert_eq!(m.get(bag).unwrap().items, vec![0x5000_0002]);
    ok(&m);
}

#[test]
fn set_state_replaces_the_word_wholesale() {
    let mut m = player_and_sword(7);
    m.apply(&set_state(0x5000_0002, HIDDEN_PS | NODRAW_PS, 7, 1));
    // The word the server sent, plus `set_hidden`'s step 4 on the way IN:
    // `REPORT_COLLISIONS_PS` cleared (it was already) and `IGNORE_COLLISIONS_PS`
    // set — a bubbly object is intangible (`world/portalspace.md` §8.1.2).
    assert_eq!(
        m.get(0x5000_0002).unwrap().state,
        HIDDEN_PS | NODRAW_PS | IGNORE_COLLISIONS_PS
    );
    m.apply(&set_state(0x5000_0002, 0x0000_0400, 7, 2));
    // Not a set/clear delta: the old bits are gone, not merged — neither HIDDEN
    // nor NODRAW survives. What sits beside `0x400` is step 4's mirror on the way
    // OUT, not a merge: IGNORE cleared, REPORT re-armed *because it was still
    // clear*.
    assert_eq!(
        m.get(0x5000_0002).unwrap().state,
        0x0000_0400 | REPORT_COLLISIONS_PS
    );
    assert_eq!(
        m.get(0x5000_0002).unwrap().state & (HIDDEN_PS | NODRAW_PS),
        0,
        "the replaced bits are gone"
    );
}

// --- §3.5: delete ----------------------------------------------------------------------

#[test]
fn delete_leaves_no_dangling_link_in_either_tree() {
    let mut m = player_and_sword(7);
    let bag = 0x5000_0004;
    m.apply(&msg(with_instance(create(bag), 7)));
    let mut item = with_instance(create(0x5000_0002), 7);
    item.weenie = Pwd::new().container(bag).0;
    m.apply(&msg(item));
    m.apply(&msg(with_instance(create(0x5000_0005), 7)));
    m.apply(&parent_event(0x5000_0002, 0x5000_0005, 1, 7, 1));

    assert_eq!(
        m.apply(&delete(0x5000_0002, 7)),
        Dispatch::Processed { mutated: true }
    );
    assert!(!m.contains(0x5000_0002));
    assert!(m.get(bag).unwrap().items.is_empty());
    assert_eq!(m.parent_of(0x5000_0005), None);
    ok(&m);
}

#[test]
fn delete_obeys_the_same_instance_gate() {
    let mut m = player_and_sword(7);
    assert_eq!(m.apply(&delete(0x5000_0002, 6)), Dispatch::OldInstance);
    assert!(m.contains(0x5000_0002));
    assert_eq!(m.apply(&delete(0x5000_0002, 8)), Dispatch::Queued);
    assert!(m.contains(0x5000_0002));
}

// --- §3.9: creates as tree mutations ----------------------------------------------------

#[test]
fn an_equal_instance_create_is_a_delta_through_the_same_do_routines() {
    // §3.9: `0xF749` and `0xF74A` are the two branches of a create sent alone. A create
    // carrying PARENT attaches; one with no parent and objcell_id == 0 picks up.
    let mut m = player_and_sword(7);
    let mut oc = with_instance(create(0x5000_0002), 7);
    oc.physics.parent = Some((PLAYER, 2));
    oc.physics.animframe_id = Some(3); // ANIMFRAME_ID doubles as the placement id here
    oc.physics.timestamps[ts::POSITION] = 5;
    m.apply(&msg(oc));
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    assert_eq!(m.get(0x5000_0002).unwrap().placement_id, Some(3));

    let mut gone = with_instance(create(0x5000_0002), 7);
    gone.physics.timestamps[ts::POSITION] = 6;
    m.apply(&msg(gone));
    assert_eq!(
        m.parent_of(0x5000_0002),
        None,
        "no parent + no cell -> pickup"
    );
    ok(&m);
}

#[test]
fn children_is_authoritative_not_additive() {
    // §3.9/§4: SetChildren drops *every* current child first, so a create that omits a
    // child detaches it. An "add these" implementation silently accumulates.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7)));
    m.apply(&msg(with_instance(create(0x5000_0002), 7)));
    m.apply(&msg(with_instance(create(0x5000_0003), 7)));

    let mut oc = with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7);
    oc.physics.children = vec![(0x5000_0002, 1), (0x5000_0003, 3)];
    m.apply(&msg(oc));
    assert_eq!(m.get(PLAYER).unwrap().children.len(), 2);

    let mut fewer = with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7);
    fewer.physics.children = vec![(0x5000_0002, 1)];
    m.apply(&msg(fewer));
    assert_eq!(m.get(PLAYER).unwrap().children.len(), 1);
    assert_eq!(m.parent_of(0x5000_0003), None);
    ok(&m);
}

#[test]
fn children_stubs_an_object_the_client_has_not_seen() {
    // `GetNullObject`: the link is real even though the descriptor has not arrived.
    let mut m = InventoryModel::new(PLAYER);
    let mut oc = with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7);
    oc.physics.children = vec![(0x5000_00FF, 1)];
    m.apply(&msg(oc));
    assert_eq!(m.parent_of(0x5000_00FF), Some(PLAYER));
    let stub = m.get(0x5000_00FF).unwrap();
    assert!(!stub.created);
    // A stub is in the table, so §3.6's gate finds it and compares against its zeroed
    // stamps -- exactly as retail does.
    assert_eq!(stub.instance_ts(), 0);
    ok(&m);
}

#[test]
fn a_create_naming_an_unknown_parent_is_queued_under_it() {
    let mut m = InventoryModel::new(PLAYER);
    let mut oc = with_instance(create(0x5000_0002), 7);
    oc.physics.parent = Some((PLAYER, 1));
    assert_eq!(m.apply(&msg(oc)), Dispatch::Queued);
    assert_eq!(m.queued_on(), Some(PLAYER));
    assert!(!m.contains(0x5000_0002));
}

#[test]
fn update_object_is_the_same_payload_and_the_same_handler() {
    let mut m = player_and_sword(7);
    let mut oc = with_instance(create(0x5000_0002), 7);
    oc.physics.parent = Some((PLAYER, 1));
    oc.physics.timestamps[ts::POSITION] = 5;
    m.apply(&ObjectMessage::UpdateObject(Box::new(oc)));
    assert_eq!(m.parent_of(0x5000_0002), Some(PLAYER));
    ok(&m);
}

// --- §3.10 / §3.11: the logical tree -----------------------------------------------------

#[test]
fn an_item_has_exactly_one_home_across_a_move() {
    let mut m = InventoryModel::new(PLAYER);
    let (pack_a, pack_b, item) = (0x5000_0010, 0x5000_0011, 0x5000_0012);
    for id in [PLAYER, pack_a, pack_b] {
        m.apply(&msg(with_instance(create(id), 7)));
    }
    let mut oc = with_instance(create(item), 7);
    oc.weenie = Pwd::new().container(pack_a).0;
    m.apply(&msg(oc));
    assert_eq!(m.get(pack_a).unwrap().items, vec![item]);

    let mut moved = with_instance(create(item), 7);
    moved.weenie = Pwd::new().container(pack_b).0;
    // §3.10: an equal-stamp create is §3.9's delta — the notify-flagged path. A
    // placement triple that differs from the stored one, latch clear: `0xF6EA` for
    // the object's own id, the latch set, the OLD triple written back.
    m.apply(&msg(moved.clone()));
    assert_eq!(m.take_force_resends(), vec![item]);
    assert_eq!(m.get(item).unwrap().weenie.container_id, pack_a);
    assert_eq!(m.get(pack_a).unwrap().items, vec![item]);
    assert!(m.get(pack_b).unwrap().items.is_empty());
    ok(&m);
    // "The next notify-flagged descriptor for the object clears the latch and
    // applies fully, answer or not."
    m.apply(&msg(moved));
    assert!(m.take_force_resends().is_empty());
    assert!(m.get(pack_a).unwrap().items.is_empty(), "left the old list");
    assert_eq!(m.get(pack_b).unwrap().items, vec![item]);
    ok(&m);
}

#[test]
fn is_container_decides_which_of_the_two_lists_an_item_joins() {
    let mut m = InventoryModel::new(PLAYER);
    let (pack, item, subpack) = (0x5000_0010, 0x5000_0012, 0x5000_0013);
    for id in [PLAYER, pack] {
        m.apply(&msg(with_instance(create(id), 7)));
    }
    let mut plain = with_instance(create(item), 7);
    plain.weenie = Pwd::new().container(pack).0;
    m.apply(&msg(plain));
    let mut nested = with_instance(create(subpack), 7);
    nested.weenie = Pwd::new().container(pack).items_capacity(10).0;
    m.apply(&msg(nested));

    let p = m.get(pack).unwrap();
    assert_eq!(p.items, vec![item], "§3.11: the main pack");
    assert_eq!(p.containers, vec![subpack], "§3.11: the pack slots");
    ok(&m);
}

#[test]
fn a_create_naming_an_uncreated_container_applies_and_is_filed_when_it_arrives() {
    // §3.10 (CORRECTED 2026-09-04): the login-order case. Two of a character's items
    // arrive BEFORE the player's own create. Retail applies the descriptor in full
    // and files the item under a null weenie object for the container; the
    // container's create inherits the filing. The old "keep the old triple until the
    // container exists" reading held them back forever.
    let mut m = InventoryModel::new(PLAYER);
    let (item, pack, inner) = (0x5000_0012, 0x5000_0010, 0x5000_0013);
    let mut early = with_instance(create(item), 7);
    early.weenie = Pwd::new().container(PLAYER).0;
    assert_eq!(m.apply(&msg(early)), Dispatch::Processed { mutated: true });
    let mut early_pack = with_instance(create(pack), 7);
    early_pack.weenie = Pwd::new().container(PLAYER).items_capacity(10).0;
    m.apply(&msg(early_pack));
    // Applied, not deferred: the descriptor's own container id stands at once.
    assert_eq!(m.get(item).unwrap().weenie.container_id, PLAYER);
    assert_eq!(m.filed_ahead(), 2);
    assert_eq!(m.null_weenies_len(), 1, "one stand-in for the player");
    assert_eq!(
        m.stubs_live(),
        1,
        "…and it is a stub the sweep would ask for"
    );
    assert!(
        !m.contains(PLAYER),
        "a null weenie is NOT in the object table (§3.6's gate never sees it)"
    );

    // The player's create lands: it inherits both lists, in the §3.11 split.
    m.apply(&msg(with_instance(create(PLAYER), 7)));
    let p = m.get(PLAYER).unwrap();
    assert_eq!(p.items, vec![item]);
    assert_eq!(p.containers, vec![pack]);
    assert_eq!(m.null_weenies_len(), 0);
    assert_eq!(m.stubs_live(), 0, "the create promoted the stub");

    // And one level down: an item inside the pack, arriving before the pack, is
    // filed the same way — the "placement machinery catches up".
    let mut m2 = InventoryModel::new(PLAYER);
    m2.apply(&msg(with_instance(create(PLAYER), 7)));
    let mut deep = with_instance(create(inner), 7);
    deep.weenie = Pwd::new().container(pack).0;
    m2.apply(&msg(deep));
    let mut late_pack = with_instance(create(pack), 7);
    late_pack.weenie = Pwd::new().container(PLAYER).items_capacity(10).0;
    m2.apply(&msg(late_pack));
    assert_eq!(m2.get(pack).unwrap().items, vec![inner]);
    assert_eq!(m2.get(PLAYER).unwrap().containers, vec![pack]);
    ok(&m);
    ok(&m2);
}

#[test]
fn a_move_out_of_an_uncreated_container_leaves_its_stand_in() {
    // Filed ahead under P, then moved to a known container before P's create: P's
    // stand-in must not still list the item when P finally lands.
    let mut m = InventoryModel::new(PLAYER);
    let (item, p_late, q) = (0x5000_0012, 0x5000_0020, 0x5000_0021);
    for id in [PLAYER, q] {
        m.apply(&msg(with_instance(create(id), 7)));
    }
    let mut a = with_instance(create(item), 7);
    a.weenie = Pwd::new().container(p_late).0;
    m.apply(&msg(a));
    let mut b = with_instance(create(item), 7);
    b.weenie = Pwd::new().container(q).0;
    // §3.10's resend latch: the equal-stamp create is the notify-flagged delta, so
    // the changed triple is first answered with `0xF6EA` and the old placement kept;
    // the next descriptor clears the latch and applies in full.
    m.apply(&msg(b.clone()));
    assert_eq!(m.take_force_resends(), vec![item]);
    assert_eq!(m.get(item).unwrap().weenie.container_id, p_late);
    assert!(m.get(q).unwrap().items.is_empty());
    m.apply(&msg(b));
    assert!(m.take_force_resends().is_empty());
    assert_eq!(m.get(q).unwrap().items, vec![item]);
    m.apply(&msg(with_instance(create(p_late), 7)));
    assert!(m.get(p_late).unwrap().items.is_empty());
    ok(&m);
}

#[test]
fn a_create_with_an_unknown_physics_parent_is_still_deferred_and_the_stub_is_asked_for() {
    // §3.9 / §3.6: THIS is the deferral that survives the correction — an unknown
    // physics PARENT queues the create under that parent. §3.18: the parent is a
    // stub, swept at 20 s (re-stamped), and reaped at 25 s with its blobs.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(create(PLAYER), 7)));
    let (parent, child) = (0x5000_0030, 0x5000_0031);
    assert!(m.use_time(0.0).is_empty());
    let mut oc = with_instance(create(child), 7);
    oc.physics.parent = Some((parent, 1));
    assert_eq!(m.apply(&msg(oc.clone())), Dispatch::Queued);
    assert_eq!(m.queued_on(), Some(parent));
    assert_eq!(m.stubs_live(), 1);

    // Under 20 s: nothing asked.
    assert!(m.use_time(19.9).is_empty());
    // At 20 s: asked once, and re-stamped so it is not asked again at 20.5.
    assert_eq!(m.use_time(20.0), vec![parent]);
    assert!(m.use_time(20.5).is_empty());
    assert_eq!(m.force_requests(), 1);
    // At 25 s (creation + NONVISIBLE_OBJECT_DESTRUCTION_TIME): reaped — the queued
    // create goes with it; a later create for the parent replays nothing.
    assert!(m.use_time(25.0).is_empty());
    assert_eq!(m.stubs_live(), 0);
    assert_eq!(m.stubs_reaped(), 1);
    m.apply(&msg(with_instance(create(parent), 7)));
    assert!(
        !m.contains(child),
        "the reaped stub's blob was dropped, not replayed"
    );

    // A blob queued onto the stub re-files the deadline: created at 30, re-queued at
    // 40 → asked at 50, reaped at 65 not 55.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(create(PLAYER), 7)));
    m.use_time(30.0);
    m.apply(&msg(oc.clone()));
    m.use_time(40.0);
    let mut second = with_instance(create(0x5000_0032), 7);
    second.physics.parent = Some((parent, 1));
    m.apply(&msg(second));
    assert_eq!(m.use_time(50.0), vec![parent]);
    assert_eq!(m.stubs_live(), 1, "deadline moved to 65 by the second blob");
    assert!(m.use_time(64.9).is_empty());
    assert_eq!(m.stubs_live(), 1);
    m.use_time(65.0);
    assert_eq!(m.stubs_live(), 0);

    // And the good path: the parent's create promotes the stub, nothing ever asked.
    // The blob is the CALLER's (item UQ2, `world/objects.md` §3.8.1: the create
    // "re-dispatches every blob in arrival order"), so the model alone makes no
    // child; the re-dispatched create then finds its parent and attaches.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(create(PLAYER), 7)));
    assert_eq!(m.apply(&msg(oc.clone())), Dispatch::Queued);
    assert_eq!(m.queued_on(), Some(parent));
    m.apply(&msg(with_instance(create(parent), 7)));
    assert_eq!(m.stubs_live(), 0);
    assert!(!m.contains(child), "nothing is replayed inside the model");
    assert_eq!(
        m.apply(&msg(oc)),
        Dispatch::Processed { mutated: true },
        "the caller's replay of the queued create"
    );
    assert!(m.is_created(child));
    assert_eq!(m.parent_of(child), Some(parent));
    assert_eq!(m.stubs_live(), 0);
    assert!(m.use_time(100.0).is_empty());
    assert_eq!(m.force_requests(), 0);
    ok(&m);
}

#[test]
fn a_children_placeholder_is_asked_for_and_reaped_like_any_stub() {
    // §3.9's `GetNullObject` stub sits in the same null table (§3.18): swept at 20 s,
    // reaped at 25 s — the placeholder leaves the table and the parent's child list.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(create(PLAYER), 7)));
    let (parent, child) = (0x5000_0040, 0x5000_0041);
    let mut oc = with_instance(create(parent), 7);
    oc.physics.children = vec![(child, 1)];
    m.apply(&msg(oc));
    assert!(m.contains(child) && !m.is_created(child));
    assert_eq!(m.check_consistency().unwrap().stubs, 1);
    assert_eq!(m.use_time(20.0), vec![child]);
    m.use_time(25.0);
    assert!(!m.contains(child));
    assert!(m.get(parent).unwrap().children.is_empty());
    assert_eq!(m.check_consistency().unwrap().stubs, 0);
    ok(&m);
}

#[test]
fn wielding_is_tracked_only_for_the_local_player() {
    // §3.10: a sword held by an NPC has a wielder_id and is in no inventory list; it
    // exists for the client only in the physical tree.
    let mut m = InventoryModel::new(PLAYER);
    let (npc, npc_sword, my_sword) = (0x5000_0020, 0x5000_0021, 0x5000_0022);
    for id in [PLAYER, npc] {
        m.apply(&msg(with_instance(create(id), 7)));
    }
    let mut theirs = with_instance(create(npc_sword), 7);
    theirs.weenie = Pwd::new().wielder(npc).location(MELEE_WEAPON_LOC).0;
    m.apply(&msg(theirs));
    assert!(!m.get(npc_sword).unwrap().player_wielded);

    let mut mine = with_instance(create(my_sword), 7);
    mine.weenie = Pwd::new().wielder(PLAYER).location(MELEE_WEAPON_LOC).0;
    m.apply(&msg(mine));
    assert!(m.get(my_sword).unwrap().player_wielded);
    ok(&m);
}

#[test]
fn worn_items_never_get_a_physical_parent_but_held_ones_do() {
    // §3.12's join, from the client side: the READY_SLOT band, not the ids.
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(with_instance(at_cell(create(PLAYER), 0x00AB_0100), 7)));
    let (tunic, sword) = (0x5000_0030, 0x5000_0031);

    let mut worn = with_instance(create(tunic), 7);
    worn.weenie = Pwd::new().wielder(PLAYER).location(ARMOR_LOC).0;
    m.apply(&msg(worn));
    assert!(m.get(tunic).unwrap().weenie.is_worn());
    assert_eq!(m.parent_of(tunic), None);

    let mut held = with_instance(create(sword), 7);
    held.weenie = Pwd::new().wielder(PLAYER).location(MELEE_WEAPON_LOC).0;
    held.physics.parent = Some((PLAYER, 1));
    held.physics.timestamps[ts::POSITION] = 1;
    m.apply(&msg(held));
    assert!(m.get(sword).unwrap().weenie.is_held());
    assert_eq!(m.parent_of(sword), Some(PLAYER));
    ok(&m);
}

// --- the structural invariants -----------------------------------------------------------

#[test]
fn a_cycle_is_counted_rather_than_hidden() {
    // The corpus has none, so the check gates zero -- but the walk has to be able to
    // find one, or "0 cycles" proves nothing.
    let mut m = InventoryModel::new(0);
    let (a, b) = (0x5000_0040, 0x5000_0041);
    m.apply(&msg(with_instance(create(a), 7)));
    m.apply(&msg(with_instance(create(b), 7)));
    m.apply(&parent_event(a, b, 1, 7, 1));
    m.apply(&parent_event(b, a, 1, 7, 1));
    let c = m.check_consistency().expect("links still agree both ways");
    assert_eq!(c.cycles, 1);
    assert_eq!(c.roots, 0);

    // And an acyclic model reports none.
    let mut m = player_and_sword(7);
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    assert_eq!(m.check_consistency().unwrap().cycles, 0);
}

#[test]
fn the_walk_reports_what_it_saw() {
    let mut m = player_and_sword(7);
    m.apply(&parent_event(PLAYER, 0x5000_0002, 1, 7, 1));
    let c = m.check_consistency().unwrap();
    assert_eq!(c.objects, 2);
    assert_eq!(c.roots, 1);
    assert_eq!(c.stubs, 0);
}

// --- §3.8: the inbound answers -------------------------------------------------------
//
// These are what makes an item action observable at all. Each is the *only* thing that
// tells the client the server took (or refused) what it sent, so the tests here are
// about §3.8.3's four `ServerSaysMoveItem` argument rows and the two filters and one
// recursion that hang off them.

mod answers {
    use super::*;
    use crate::model::AnswerOutcome;
    use ac_proto::answers::{AnswerMessage, ContentProfile, ItemAnswer, PackableList};

    fn wrapped(answer: ItemAnswer) -> AnswerMessage {
        AnswerMessage {
            header: Some((PLAYER, 1)),
            answer,
        }
    }
    fn bare(answer: ItemAnswer) -> AnswerMessage {
        AnswerMessage {
            header: None,
            answer,
        }
    }

    /// player + a pack + an item in the pack.
    fn world() -> InventoryModel {
        let mut m = InventoryModel::new(PLAYER);
        m.apply(&msg(create(PLAYER)));
        let mut pack = create(0x8000_0001);
        pack.weenie = Pwd::new().container(PLAYER).items_capacity(10).0;
        m.apply(&msg(pack));
        let mut item = create(0x8000_0002);
        item.weenie = Pwd::new().container(0x8000_0001).0;
        m.apply(&msg(item));
        m
    }

    #[test]
    fn contain_id_moves_the_item_and_clears_the_wield() {
        // §3.8.3's first row: container/placement from the wire, wielder and location
        // **zero** — a container move clears the wield, it does not leave it alone.
        let mut m = world();
        m.apply_answer(&wrapped(ItemAnswer::WieldObject {
            item: 0x8000_0002,
            location: MELEE_WEAPON_LOC,
        }));
        assert_eq!(
            m.get(0x8000_0002).unwrap().weenie.location,
            MELEE_WEAPON_LOC
        );

        let out = m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0x8000_0002,
            container: PLAYER,
            placement: 0,
            container_properties: 0,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        let n = m.get(0x8000_0002).unwrap();
        assert_eq!(n.weenie.container_id, PLAYER);
        assert_eq!(n.weenie.location, 0, "a container move clears the wield");
        assert_eq!(n.weenie.wielder_id, 0);
        assert!(m.get(PLAYER).unwrap().items.contains(&0x8000_0002));
    }

    #[test]
    fn wield_clears_the_container() {
        // The converse row, and the one a "set the fields the message carries" codec
        // gets wrong: `0x0023` supplies container 0.
        let mut m = world();
        let out = m.apply_answer(&wrapped(ItemAnswer::WieldObject {
            item: 0x8000_0002,
            location: HELD_LOC,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        let n = m.get(0x8000_0002).unwrap();
        assert_eq!(n.weenie.container_id, 0, "a wield clears the container");
        assert_eq!(n.weenie.wielder_id, PLAYER);
        assert!(n.player_wielded);
        assert!(!m.get(0x8000_0001).unwrap().items.contains(&0x8000_0002));
        // The physical tree is untouched: that is `0xF749`'s job, not this one.
        assert_eq!(n.parent, None);
    }

    #[test]
    fn put_in_3d_clears_container_wielder_and_location() {
        let mut m = world();
        m.apply_answer(&wrapped(ItemAnswer::WieldObject {
            item: 0x8000_0002,
            location: HELD_LOC,
        }));
        let out = m.apply_answer(&wrapped(ItemAnswer::PutObjectIn3D {
            object: 0x8000_0002,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        let n = m.get(0x8000_0002).unwrap();
        assert_eq!(
            (
                n.weenie.container_id,
                n.weenie.wielder_id,
                n.weenie.location
            ),
            (0, 0, 0)
        );
        assert!(!n.player_wielded);
    }

    #[test]
    fn remove_object_queues_its_contents_then_itself() {
        // §3.8.3 (item OL1): `AddContentsToDestructionQueue` walks BOTH id lists and
        // queues every child for destruction, the object last — nothing is destroyed at
        // the message; the caller's destruction queue deletes each when it is due.
        let mut m = world();
        assert!(m.contains(0x8000_0002));
        let out = m.apply_answer(&bare(ItemAnswer::RemoveObject {
            object: 0x8000_0001,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        assert_eq!(m.take_destruction_queue(), vec![0x8000_0002, 0x8000_0001]);
        assert!(m.contains(0x8000_0001) && m.contains(0x8000_0002));
        m.check_consistency().unwrap();
    }

    #[test]
    fn view_contents_replaces_and_an_empty_list_empties() {
        let mut m = world();
        let mut other = create(0x8000_0003);
        other.weenie = Pwd::new().container(PLAYER).0;
        m.apply(&msg(other));
        let out = m.apply_answer(&wrapped(ItemAnswer::ViewContents {
            container: 0x8000_0001,
            contents: PackableList {
                count: 1,
                items: vec![ContentProfile {
                    iid: 0x8000_0003,
                    container_properties: 0,
                }],
            },
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        assert_eq!(m.get(0x8000_0001).unwrap().items, vec![0x8000_0003]);
        // Empty means empty — not "no change".
        m.apply_answer(&wrapped(ItemAnswer::ViewContents {
            container: 0x8000_0001,
            contents: PackableList {
                count: 0,
                items: vec![],
            },
        }));
        assert!(m.get(0x8000_0001).unwrap().items.is_empty());
    }

    #[test]
    fn set_stack_size_obeys_both_filters_and_neither_clears_the_gate() {
        let mut m = InventoryModel::new(PLAYER);
        m.apply(&msg(create(PLAYER)));
        let mut oc = create(0x8000_0010);
        oc.weenie = PublicWeenieDesc {
            container_id: Some(PLAYER),
            stack_size: Some(50),
            max_stack_size: Some(100),
            value: Some(500),
            ..PublicWeenieDesc::default()
        };
        m.apply(&msg(oc));

        // Accepted: within the ceiling, first stamp for the key.
        let out = m.apply_answer(&bare(ItemAnswer::SetStackSize {
            sequence: 10,
            object: 0x8000_0010,
            stack_size: 49,
            value: 490,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        assert_eq!(m.get(0x8000_0010).unwrap().weenie.stack_size, 49);
        assert_eq!(m.get(0x8000_0010).unwrap().weenie.value, 490);

        // Filter 1: an older sequence byte is dropped, and the gate stays closed.
        let out = m.apply_answer(&bare(ItemAnswer::SetStackSize {
            sequence: 9,
            object: 0x8000_0010,
            stack_size: 1,
            value: 10,
        }));
        assert_eq!(out, AnswerOutcome::DroppedStaleSequence);
        assert!(!out.clears_gate());
        assert_eq!(m.get(0x8000_0010).unwrap().weenie.stack_size, 49);

        // Filter 2: above `_maxStackSize`, also dropped and also not gate-clearing.
        let out = m.apply_answer(&bare(ItemAnswer::SetStackSize {
            sequence: 11,
            object: 0x8000_0010,
            stack_size: 101,
            value: 1,
        }));
        assert_eq!(out, AnswerOutcome::DroppedOversizedStack);
        assert!(!out.clears_gate());
        assert_eq!(m.get(0x8000_0010).unwrap().weenie.stack_size, 49);

        // ...and an equal stamp is *not* a reject (`types/updates.md` §3.5.2).
        let out = m.apply_answer(&bare(ItemAnswer::SetStackSize {
            sequence: 11,
            object: 0x8000_0010,
            stack_size: 48,
            value: 480,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        assert_eq!(m.get(0x8000_0010).unwrap().weenie.stack_size, 48);
    }

    /// A pack holding five plain items, in a known order.
    fn packed(ids: &[u32]) -> InventoryModel {
        let mut m = InventoryModel::new(PLAYER);
        m.apply(&msg(create(PLAYER)));
        // Fill through the login-blob writer (§3.11.1 writer 1: clear + append, wire
        // order verbatim), which is what a real pack's order comes from.
        for &id in ids {
            let mut it = create(id);
            it.weenie = Pwd::new().container(PLAYER).0;
            m.apply(&msg(it));
        }
        m.apply_answer(&bare(ItemAnswer::ViewContents {
            container: PLAYER,
            contents: PackableList {
                count: ids.len() as i32,
                items: ids
                    .iter()
                    .map(|&iid| ContentProfile {
                        iid,
                        container_properties: 0,
                    })
                    .collect(),
            },
        }));
        assert_eq!(m.get(PLAYER).unwrap().items, ids);
        m
    }

    #[test]
    fn a_move_within_one_container_inserts_at_the_placement_and_shifts_the_rest() {
        // Defect 11. `0x0022` naming the container the item is ALREADY in is the
        // drop-onto-an-occupied-slot gesture: §3.10 step 1 removes it (unconditionally
        // — the test is "did it have a container", not "did the container change")
        // and step 2's `AddContent` re-inserts at `min(place, numIDs)`. Everything
        // from that index down shifts. Gating step 1 on a CHANGED container makes the
        // whole gesture a no-op, which is what "the item ignores the slot you dropped
        // it on" looks like.
        let ids = [0xA1, 0xA2, 0xA3, 0xA4, 0xA5];
        let mut m = packed(&ids);
        let out = m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0xA5,
            container: PLAYER,
            placement: 1,
            container_properties: 0,
        }));
        assert_eq!(out, AnswerOutcome::Applied);
        assert_eq!(
            m.get(PLAYER).unwrap().items,
            vec![0xA1, 0xA5, 0xA2, 0xA3, 0xA4],
            "the moved item takes slot 1 and pushes the rest along"
        );
        // …and back to the head.
        m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0xA5,
            container: PLAYER,
            placement: 0,
            container_properties: 0,
        }));
        assert_eq!(
            m.get(PLAYER).unwrap().items,
            vec![0xA5, 0xA1, 0xA2, 0xA3, 0xA4]
        );
        // An out-of-range index appends (`AddAtNum`'s own `force`), it does not refuse.
        m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0xA5,
            container: PLAYER,
            placement: 99,
            container_properties: 0,
        }));
        assert_eq!(
            m.get(PLAYER).unwrap().items,
            vec![0xA1, 0xA2, 0xA3, 0xA4, 0xA5]
        );
    }

    #[test]
    fn a_re_describe_is_order_preserving() {
        // The other face of the same rule (§3.11.1): the descriptor path sources the
        // slot from the item's CURRENT index, so the create/re-describe storm that
        // follows a login cannot scramble a pack — out of slot k, back in at k.
        let ids = [0xB1, 0xB2, 0xB3, 0xB4];
        let mut m = packed(&ids);
        for &id in &ids {
            let mut again = create(id);
            again.weenie = Pwd::new().container(PLAYER).0;
            m.apply(&msg(again));
            assert_eq!(m.get(PLAYER).unwrap().items, ids, "re-describing {id:#x}");
        }
        // …and one the client has no list entry for goes to the FRONT, not the tail.
        let mut fresh = create(0xB9);
        fresh.weenie = Pwd::new().container(PLAYER).0;
        m.apply(&msg(fresh));
        assert_eq!(
            m.get(PLAYER).unwrap().items,
            vec![0xB9, 0xB1, 0xB2, 0xB3, 0xB4]
        );
    }

    #[test]
    fn contain_id_falls_back_to_filing_a_bare_id() {
        // §3.8.3: the item is unknown, so the *container* is looked up instead and the
        // id filed by the container word — zero to items, non-zero to containers.
        let mut m = world();
        let out = m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0x8000_00FF,
            container: 0x8000_0001,
            placement: 0,
            container_properties: 0,
        }));
        assert_eq!(out, AnswerOutcome::FiledByIdOnly);
        assert!(m.get(0x8000_0001).unwrap().items.contains(&0x8000_00FF));
        let out = m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0x8000_00FE,
            container: 0x8000_0001,
            placement: 0,
            container_properties: 1,
        }));
        assert_eq!(out, AnswerOutcome::FiledByIdOnly);
        assert!(m
            .get(0x8000_0001)
            .unwrap()
            .containers
            .contains(&0x8000_00FE));
    }

    #[test]
    fn the_three_informational_answers_touch_nothing() {
        let mut m = world();
        let before = m.len();
        for a in [
            ItemAnswer::UseDone { result: 0 },
            ItemAnswer::SalvageOperationsResult {
                skill: 41,
                not_salvagable: PackableList {
                    count: 0,
                    items: vec![],
                },
                results: PackableList {
                    count: 0,
                    items: vec![],
                },
                aug_bonus: 0,
            },
            ItemAnswer::TransientString {
                text: ac_proto::PString::new("You cannot do that."),
            },
        ] {
            assert_eq!(m.apply_answer(&wrapped(a)), AnswerOutcome::NoMutation);
        }
        // A refusal changes no state either — it is the gate's business, not the tree's.
        assert_eq!(
            m.apply_answer(&wrapped(ItemAnswer::ServerSaveFailed {
                object: 0x8000_0002,
                reason: 0x1D
            })),
            AnswerOutcome::Refusal
        );
        assert_eq!(m.len(), before);
        m.check_consistency().unwrap();
    }

    #[test]
    fn an_answer_about_an_unknown_object_is_not_invented() {
        let mut m = world();
        for a in [
            ItemAnswer::WieldObject {
                item: 0x8000_00AA,
                location: HELD_LOC,
            },
            ItemAnswer::PutObjectIn3D {
                object: 0x8000_00AA,
            },
            ItemAnswer::SetStackSize {
                sequence: 1,
                object: 0x8000_00AA,
                stack_size: 1,
                value: 1,
            },
        ] {
            assert_eq!(m.apply_answer(&wrapped(a)), AnswerOutcome::UnknownObject);
        }
        assert!(!m.contains(0x8000_00AA));
    }

    #[test]
    fn remove_object_purges_an_id_that_was_only_ever_filed() {
        // `0x0022`'s fallback files a **bare id** into a container list without
        // creating anything, and a split-off stack arrives exactly that way. If
        // `RemoveObject` skipped ids with no node behind them the entry would sit in
        // the list forever and the client would go on believing it holds an object the
        // server destroyed — which is what made a scripted merge wait out its whole
        // timeout against a live server.
        let mut m = world();
        m.apply_answer(&wrapped(ItemAnswer::ServerSaysContainId {
            item: 0x8000_00FF,
            container: 0x8000_0001,
            placement: 0,
            container_properties: 0,
        }));
        assert!(m.get(0x8000_0001).unwrap().items.contains(&0x8000_00FF));
        assert!(!m.contains(0x8000_00FF), "filed by id only, never created");

        let out = m.apply_answer(&bare(ItemAnswer::RemoveObject {
            object: 0x8000_00FF,
        }));
        assert_eq!(out, AnswerOutcome::FiledByIdOnly);
        assert!(!m.get(0x8000_0001).unwrap().items.contains(&0x8000_00FF));
        m.check_consistency().unwrap();
    }
}

// --- `ui/panels.md` §6.21.6: a SPLIT re-selects the pile it creates -------------------

/// An `ObjectCreate` for a stack that lands in the player's main pack.
fn split_pile(gid: u32, wcid: u32, stack: u32) -> ObjectMessage {
    let mut oc = create(gid);
    oc.weenie.wcid = wcid;
    oc.weenie.container_id = Some(PLAYER);
    oc.weenie.stack_size = Some(stack as u16);
    msg(oc)
}

#[test]
fn the_split_latch_matches_on_wcid_and_size_and_nothing_else() {
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(create(PLAYER)));
    m.arm_split(273, 5_000);
    // The wrong KIND does not take it, and it leaves the latch armed.
    m.apply(&split_pile(0x8000_0001, 274, 5_000));
    assert_eq!(m.take_split_reselect(), None);
    assert!(m.split_armed());
    // The wrong SIZE does not either.
    m.apply(&split_pile(0x8000_0002, 273, 4_999));
    assert_eq!(m.take_split_reselect(), None);
    assert!(m.split_armed());
    // Kind + size, and the id is whatever the server invented — there is no id
    // test and there can be none.
    m.apply(&split_pile(0x8000_0003, 273, 5_000));
    assert_eq!(m.take_split_reselect(), Some(0x8000_0003));
    // …and the latch disarmed on the hit, so the next arrival takes nothing.
    assert!(!m.split_armed());
    m.apply(&split_pile(0x8000_0004, 273, 5_000));
    assert_eq!(m.take_split_reselect(), None);
}

/// §6.21.6: `_stackSize == 0` reads as **1**, so splitting a single unit off
/// also matches an arriving object that carries no stack size at all.
#[test]
fn a_zero_stack_size_reads_as_one() {
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(create(PLAYER)));
    m.arm_split(273, 1);
    let mut oc = create(0x8000_0011);
    oc.weenie.wcid = 273;
    oc.weenie.container_id = Some(PLAYER);
    // No `_stackSize` on the descriptor at all.
    m.apply(&msg(oc));
    assert_eq!(m.take_split_reselect(), Some(0x8000_0011));
}

/// The timeout is **lazy**: it is evaluated nowhere but inside `DeclareValid`,
/// so an armed latch survives indefinitely with nothing arriving and is cleared
/// by the *next* non-matching arrival however much later. A timer-driven expiry
/// diverges.
#[test]
fn the_ten_second_timeout_is_lazy_and_strict() {
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(create(PLAYER)));
    m.arm_split(273, 7);
    // Two whole minutes pass with nothing arriving. Still armed — nothing has
    // run the only body that reads the clock.
    m.use_time(120.0);
    assert!(m.split_armed());
    // A match after all that time is still a match: the hit path returns before
    // the timeout is ever read.
    m.apply(&split_pile(0x8000_0021, 273, 7));
    assert_eq!(m.take_split_reselect(), Some(0x8000_0021));

    // And the clearing half: a non-matching arrival past 10.0 s disarms it.
    m.arm_split(273, 7);
    m.use_time(130.0);
    m.apply(&split_pile(0x8000_0022, 999, 7)); // inside the window: kept
    assert!(m.split_armed());
    m.use_time(141.0);
    m.apply(&split_pile(0x8000_0023, 999, 7)); // 11 s later: cleared
    assert!(!m.split_armed());
}

/// Retail's own hole, reproduced rather than patched: **any** arriving object of
/// the same `_wcid` and size inside the window takes the selection — another
/// player's dropped pile, a vendor row, an unrelated create. There is no
/// container test and no request test.
#[test]
fn an_unrelated_arrival_of_the_same_kind_and_size_steals_the_reselection() {
    let mut m = InventoryModel::new(PLAYER);
    m.apply(&msg(create(PLAYER)));
    m.arm_split(273, 250);
    // Not in the player's pack at all — no container, out in the world.
    let mut oc = create(0x8000_0031);
    oc.weenie.wcid = 273;
    oc.weenie.stack_size = Some(250);
    m.apply(&msg(oc));
    assert_eq!(m.take_split_reselect(), Some(0x8000_0031));
}

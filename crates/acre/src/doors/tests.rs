//! The bookkeeping between `0xF74C` and the collision geometry, over
//! hand-built records. The retail read is `cargo xtask parity dat-motion`; the
//! collision verdict is `ac_physics::collide::transition`'s own tests; the two
//! together, on real DATs, are `cargo xtask parity phys-dyn`.

use super::*;
use ac_dat::animation::AnimFrame;
use ac_dat::motion::{hash_key, AnimData, LinkGroup, MotionData};
use std::collections::HashMap;

const STYLE: u32 = 0x8000_003D;
const ANIM: u32 = 0x0300_0001;
const IDENT: [f32; 4] = [1.0, 0.0, 0.0, 0.0];

fn frame(origin: [f32; 3]) -> Frame {
    Frame {
        origin,
        quat: IDENT,
    }
}

fn motion(key: u32, anims: Vec<AnimData>) -> MotionData {
    MotionData {
        key,
        bitfield: 0,
        present: 0,
        anims,
        velocity: None,
        omega: None,
    }
}

fn anim_data(low: i32, high: i32, fr: f32) -> AnimData {
    AnimData {
        anim_id: DataId(ANIM),
        low_frame: low,
        high_frame: high,
        framerate: fr,
    }
}

/// A retail-shaped door table: a 30-frame `Off -> On` link, one-frame cycles.
fn table() -> MotionTable {
    MotionTable {
        did: DataId(0x0900_0004),
        default_style: STYLE,
        style_defaults: vec![(STYLE, DOOR_OFF)],
        cycles: vec![
            motion(hash_key(STYLE, 0x0B), vec![anim_data(29, 29, 30.0)]),
            motion(hash_key(STYLE, 0x0C), vec![anim_data(0, 0, 30.0)]),
        ],
        modifiers: Vec::new(),
        links: vec![
            LinkGroup {
                key: hash_key(STYLE, 0x0C),
                entries: vec![motion(DOOR_ON, vec![anim_data(0, 29, 30.0)])],
            },
            LinkGroup {
                key: hash_key(STYLE, 0x0B),
                entries: vec![motion(DOOR_OFF, vec![anim_data(0, 29, -30.0)])],
            },
        ],
    }
}

/// A 30-frame animation of one part that slides a metre along +X per frame:
/// each frame's pose is a distinct, checkable place.
fn animation() -> Animation {
    Animation {
        did: DataId(ANIM),
        flags: 0,
        num_parts: 1,
        pos_frames: None,
        part_frames: (0..30)
            .map(|i| AnimFrame {
                frames: vec![frame([i as f32, 0.0, 0.0])],
                hooks: Vec::new(),
            })
            .collect(),
    }
}

/// A Setup record with no parts and no shapes — the SETUP store's record the
/// door's part array points at.
fn setup_record() -> ac_dat::SetupModel {
    let zero = ac_dat::gfxobj::Sphere {
        center: [0.0; 3],
        radius: 0.0,
    };
    ac_dat::SetupModel {
        id: DataId(0x0200_0001),
        flags: 0,
        parts: vec![],
        parent_index: None,
        default_scale: None,
        holding_locations: vec![],
        connection_points: vec![],
        placement_frames: vec![],
        cylspheres: vec![],
        spheres: vec![],
        height: 0.0,
        radius: 0.0,
        step_up_height: 0.0,
        step_down_height: 0.0,
        sorting_sphere: zero,
        selection_sphere: zero,
        lights: vec![],
        default_anim: None,
        default_script: None,
        default_mtable: None,
        default_stable: None,
        default_phstable: None,
    }
}

/// The door's records (item ST7c: the door's ONE part array is its record).
type Recs = HashMap<u32, crate::scene::DynRecord>;

/// The leaf's GFXOBJ physics: a unit triangle (an empty tree — these tests read the
/// triangles only).
fn leaf_geom() -> Arc<ac_world::physgeom::PartGeom> {
    Arc::new(ac_world::physgeom::PartGeom {
        gfx: DataId(0x0100_0001),
        sphere: None,
        polys: vec![],
        bsp: ac_world::physgeom::Node {
            plane: ac_world::physgeom::Plane::new(glam::Vec3::ZERO, 0.0),
            sphere: None,
            polys: vec![],
            solid: false,
            leaf: true,
            pos: None,
            neg: None,
        },
        tris: vec![[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [1.0, 1.0, 0.0]]],
    })
}

/// A `Doors` with the records already in its caches — the DAT reads are what
/// `observe` does, and they need a real portal file; everything downstream of
/// them does not, and that is what these tests are about. The door's record holds one
/// part, the leaf, posed where the door's sequence put it.
fn seeded(state: u32, command_index: u16) -> (Doors, Recs) {
    let mut d = Doors::new();
    d.anims.insert(ANIM, Some(Arc::new(animation())));
    let table = Arc::new(table());
    let mut door = Door {
        id: 7,
        state,
        cell: 0xA9B4_0001,
        frame: frame([10.0, 20.0, 30.0]),
        scale: [1.0; 3],
        command: command_of(Some(command_index)).unwrap(),
        setup_id: 0x0200_0001,
        table: Some(table),
        seq: None,
        ethereal: state & 0x4 != 0,
        check_ethereal: false,
        queued: Vec::new(),
        pass_on: Vec::new(),
        parts: vec![frame([0.0, 0.0, 0.0])],
    };
    door.seq = d.seed(&door);
    d.pose(&mut door);
    let mut rec = crate::scene::DynRecord::for_test(
        7,
        door.cell,
        door.frame,
        vec![Some(leaf_geom())],
        setup_record(),
    );
    rec.update_parts(door.cell, door.frame, &door.parts, door.scale[0]);
    let mut recs = Recs::new();
    recs.insert(7, rec);
    d.doors.insert(7, door);
    (d, recs)
}

/// The leaf's first vertex, in world space — one number that says where the
/// geometry is.
fn leaf_x(d: &Doors, r: &Recs) -> f32 {
    let dyns = d.dynamics(r);
    let objs = dyns.get(&0xA9B4_0001).expect("the door's cell");
    match &objs[0].shapes[0] {
        Shape::Poly(p) => p.verts[0].x,
        other => panic!("{other:?}"),
    }
}

#[test]
fn bf_door_is_the_whole_definition_and_a_non_door_is_not_tracked() {
    // `collision.md` §3.13: `InqCollisionProfile` reads exactly this bit.
    assert_eq!(BF_DOOR, 0x1000);
    assert_eq!(command_of(Some(0x0B)), Some(DOOR_ON));
    assert_eq!(command_of(Some(0x0C)), Some(DOOR_OFF));
    // §3.7.11's private-server divergence: no forward_command at all.
    assert_eq!(command_of(None), None);
    assert_eq!(command_of(Some(0x03)), None);
}

#[test]
fn a_create_seeds_the_cycle_and_does_not_swing() {
    // §3.6's `SetDefaultState`. An already-OPEN door (0x1000c, ethereal,
    // `forward_command = On`) must be posed open on the frame it arrives, not
    // swing open in front of the player.
    let (d, r) = seeded(0x0001_000C, 0x0B);
    let door = d.get(7).expect("tracked");
    assert!(!door.swinging(), "a create must not start a transition");
    // The `On` cycle is frame 29 — the held-open pose.
    assert_eq!(door.frame_number(), 29.0);
    assert!(
        (leaf_x(&d, &r) - (10.0 + 29.0)).abs() < 1e-4,
        "{}",
        leaf_x(&d, &r)
    );
}

#[test]
fn the_state_table_decides_blocking_and_the_geometry_decides_where() {
    // Row 3 — neither bit.
    assert!(seeded(0x0001_0008, 0x0C).0.get(7).unwrap().blocks());
    // 0x10018 — IGNORE_COLLISIONS without ETHEREAL still blocks (42,193 of the
    // retail solid door creates).
    assert!(seeded(0x0001_0018, 0x0C).0.get(7).unwrap().blocks());
    // Rows 1 and 2 do not.
    assert!(!seeded(0x0001_000C, 0x0B).0.get(7).unwrap().blocks());
    assert!(!seeded(0x0001_001C, 0x0B).0.get(7).unwrap().blocks());
}

#[test]
fn a_movement_event_plays_the_link_and_the_leaf_moves_frame_by_frame() {
    // The whole mechanism in one test: a CLOSED, non-ethereal door; the `On`
    // arrives; the leaf walks 30 frames to open, and its `PhysicsState` never
    // changes (§3.7.11's negative).
    let (mut d, mut r) = seeded(0x0001_0008, 0x0C);
    assert_eq!(d.get(7).unwrap().state, 0x0001_0008);
    assert!(
        (leaf_x(&d, &r) - 10.0).abs() < 1e-4,
        "shut at {}",
        leaf_x(&d, &r)
    );

    assert!(d.movement(7, Some(0x0B), &mut r), "the On was not taken");
    assert!(d.get(7).unwrap().swinging());

    let mut seen = Vec::new();
    for _ in 0..30 {
        d.step(1.0 / 30.0, &super::NoBodies, &mut r);
        seen.push(leaf_x(&d, &r));
    }
    // It moved through the intermediate frames rather than snapping: the second
    // sample is not already the final one.
    assert!((seen[0] - 11.0).abs() < 1e-4, "{seen:?}");
    assert!((seen[27] - 38.0).abs() < 1e-4, "{seen:?}");
    // ...and it ends held open, still with the same state word.
    assert!(!d.get(7).unwrap().swinging());
    assert!((leaf_x(&d, &r) - 39.0).abs() < 1e-4, "{}", leaf_x(&d, &r));
    assert_eq!(d.get(7).unwrap().state, 0x0001_0008);
    assert!(d.get(7).unwrap().blocks(), "the state word must not change");
}

#[test]
fn a_repeat_of_the_running_command_is_ignored() {
    // §3.6 calls that a retime, and at speed 1.0 it changes nothing. Restarting
    // would slam the leaf back shut mid-swing.
    let (mut d, mut r) = seeded(0x0001_0008, 0x0C);
    assert!(d.movement(7, Some(0x0B), &mut r));
    d.step(10.0 / 30.0, &super::NoBodies, &mut r);
    let mid = leaf_x(&d, &r);
    assert!(
        !d.movement(7, Some(0x0B), &mut r),
        "a repeat restarted the motion"
    );
    assert!((leaf_x(&d, &r) - mid).abs() < 1e-4);
}

#[test]
fn closing_plays_the_other_link_and_ends_shut() {
    let (mut d, mut r) = seeded(0x0001_000C, 0x0B);
    assert!(d.movement(7, Some(0x0C), &mut r));
    for _ in 0..40 {
        d.step(1.0 / 30.0, &super::NoBodies, &mut r);
    }
    assert!(!d.get(7).unwrap().swinging());
    assert!((leaf_x(&d, &r) - 10.0).abs() < 1e-4, "{}", leaf_x(&d, &r));
}

#[test]
fn a_movement_for_an_untracked_object_is_ignored() {
    let (mut d, mut r) = seeded(0x0001_0008, 0x0C);
    assert!(!d.movement(999, Some(0x0B), &mut r));
    // ...and one with no resolvable command.
    assert!(!d.movement(7, None, &mut r));
    assert!(!d.movement(7, Some(0x0003), &mut r));
}

#[test]
fn a_door_with_no_motion_table_still_collides_at_its_resting_pose() {
    // A door whose MTABLE would not read is not silently dropped: it keeps
    // blocking where it stands, which is the safe direction.
    let (mut d, mut r) = seeded(0x0001_0008, 0x0C);
    let mut door = d.doors.remove(&7).unwrap();
    door.table = None;
    door.seq = None;
    door.parts = vec![frame([0.0, 0.0, 0.0])];
    if let Some(rec) = r.get_mut(&7) {
        rec.update_parts(door.cell, door.frame, &door.parts, door.scale[0]);
    }
    d.doors.insert(7, door);
    assert!((leaf_x(&d, &r) - 10.0).abs() < 1e-4);
    assert!(d.get(7).unwrap().blocks());
    // Stepping it does nothing rather than panicking.
    d.step(1.0, &super::NoBodies, &mut r);
    assert!((leaf_x(&d, &r) - 10.0).abs() < 1e-4);
}

#[test]
fn forgetting_a_door_removes_its_geometry() {
    let (mut d, r) = seeded(0x0001_0008, 0x0C);
    assert_eq!(d.len(), 1);
    d.forget(7);
    assert!(d.is_empty());
    assert!(d.dynamics(&r).is_empty());
}

#[test]
fn a_door_with_has_physics_bsp_and_no_part_polygons_collides_with_nothing() {
    // `collision.md` §3.9's dispatch is keyed on the target's word, not on
    // what the Setup happens to carry: HAS_PHYSICS_BSP_PS set walks the parts'
    // physics BSPs and NOTHING else. The training hall door (`0x02000DDA`,
    // `0x10018`) has five parts with no physics section and a Setup sphere —
    // the sphere is the arm the bit skips, and no animation could move it.
    let (mut d, mut r) = seeded(0x0001_0018, 0x0C);
    let mut door = d.doors.remove(&7).unwrap();
    let mut setup = setup_record();
    setup.spheres = vec![ac_dat::gfxobj::Sphere {
        center: [0.0, 0.0, 0.994],
        radius: 0.994,
    }];
    door.parts = vec![frame([0.0, 0.0, 0.0])];
    let mut rec = crate::scene::DynRecord::for_test(7, door.cell, door.frame, vec![None], setup);
    rec.update_parts(door.cell, door.frame, &door.parts, door.scale[0]);
    r.insert(7, rec);
    d.doors.insert(7, door);
    // Still TRACKED — the drawn leaf takes its pose from here — and it swings.
    assert!(d.get(7).unwrap().has_physics_bsp());
    assert!(!d.get(7).unwrap().has_collision_geometry(r.get(&7)));
    assert!(d.dynamics(&r).is_empty(), "{:?}", d.dynamics(&r));
    assert!(d.movement(7, Some(0x0B), &mut r));
    assert!(d.get(7).unwrap().swinging());
    assert!(d.dynamics(&r).is_empty());
    // The SENSE: the same record with the bit CLEAR collides through the sphere.
    let mut door = d.doors.remove(&7).unwrap();
    door.state = 0x0000_0018;
    d.doors.insert(7, door);
    assert!(d.get(7).unwrap().has_collision_geometry(r.get(&7)));
    let dyns = d.dynamics(&r);
    match dyns.get(&0xA9B4_0001).map(|v| v[0].shapes.as_slice()) {
        Some([Shape::Sphere(s)]) => assert!((s.center.z - 30.994).abs() < 1e-4, "{s:?}"),
        other => panic!("{other:?}"),
    }
}

/// `animation()` with §3.13.1's pair on frame 1: `+1 -> ethereal 1`, `-1 -> 0`.
fn hooked_animation() -> Animation {
    use ac_dat::animation::{AnimHook, HookPayload};
    let mut a = animation();
    a.part_frames[1].hooks = vec![
        AnimHook {
            direction: 1,
            payload: HookPayload::Ethereal { ethereal: 1 },
        },
        AnimHook {
            direction: -1,
            payload: HookPayload::Ethereal { ethereal: 0 },
        },
    ];
    a
}

#[test]
fn the_opening_swing_makes_the_door_ethereal_from_frame_two_and_the_closing_one_solid() {
    // `collision.md` §3.13.1 + `animation.md` §3.4.2: the hook is queued when
    // frame 1 is LEFT and run on the door's tick; `set_ethereal(1)` ORs the bit
    // into the door's own word and the create's word is untouched.
    let (mut d, mut r) = seeded(0x0001_0018, 0x0C);
    d.anims.insert(ANIM, Some(Arc::new(hooked_animation())));
    let nobody = super::NoBodies;
    assert!(d.get(7).unwrap().blocks());
    assert!(d.movement(7, Some(0x0B), &mut r));
    d.step(1.0 / 30.0, &nobody, &mut r);
    assert!(
        !d.get(7).unwrap().is_ethereal(),
        "frame 1 entered, not left"
    );
    assert!(d.get(7).unwrap().blocks());
    d.step(1.0 / 30.0, &nobody, &mut r);
    let door = d.get(7).unwrap();
    assert!(door.is_ethereal(), "frame 1 left: the +1 hook ran");
    assert_eq!(door.dyn_state(), 0x0001_001C);
    assert_eq!(door.state, 0x0001_0018, "the create's word never changes");
    assert!(!door.blocks());
    let dyns = d.dynamics(&r);
    assert_eq!(dyns[&0xA9B4_0001][0].state, 0x0001_001C);
    // Finish opening; still ethereal on the held cycle.
    for _ in 0..40 {
        d.step(1.0 / 30.0, &nobody, &mut r);
    }
    assert!(d.get(7).unwrap().is_ethereal());
    // Close with nobody in the way: the -1 hook clears it as frame 1 is left
    // going down, and the shut door blocks again.
    assert!(d.movement(7, Some(0x0C), &mut r));
    for _ in 0..40 {
        d.step(1.0 / 30.0, &nobody, &mut r);
    }
    let door = d.get(7).unwrap();
    assert!(!door.swinging());
    assert!(!door.is_ethereal() && !door.check_ethereal());
    assert_eq!(door.dyn_state(), 0x0001_0018);
    assert!(door.blocks());
}

#[test]
fn a_body_in_a_closing_door_keeps_it_ethereal_until_it_steps_clear() {
    // §3.13.1 step 5: `set_ethereal(0)` finds an overlap, puts the bit back
    // with CHECK_ETHEREAL_TS, and the clear is retried every tick.
    let (mut d, mut r) = seeded(0x0001_0018, 0x0C);
    d.anims.insert(ANIM, Some(Arc::new(hooked_animation())));
    let nobody = super::NoBodies;
    let somebody = Somebody;
    assert!(d.movement(7, Some(0x0B), &mut r));
    for _ in 0..40 {
        d.step(1.0 / 30.0, &nobody, &mut r);
    }
    assert!(d.movement(7, Some(0x0C), &mut r));
    for _ in 0..40 {
        d.step(1.0 / 30.0, &somebody, &mut r);
    }
    let door = d.get(7).unwrap();
    assert!(!door.swinging());
    assert!(
        door.is_ethereal() && door.check_ethereal(),
        "shut over a body: still ethereal"
    );
    assert!(!door.blocks());
    // The retry runs every tick even though nothing swings...
    d.step(1.0 / 30.0, &somebody, &mut r);
    assert!(d.get(7).unwrap().check_ethereal());
    // ...and re-solidifies the moment the doorway is clear.
    d.step(1.0 / 30.0, &nobody, &mut r);
    let door = d.get(7).unwrap();
    assert!(!door.is_ethereal() && !door.check_ethereal());
    assert!(door.blocks());
    // A new opening swing abandons a pending retry.
    assert!(d.movement(7, Some(0x0B), &mut r));
    for _ in 0..40 {
        d.step(1.0 / 30.0, &somebody, &mut r);
    }
    assert!(d.movement(7, Some(0x0C), &mut r));
    for _ in 0..40 {
        d.step(1.0 / 30.0, &somebody, &mut r);
    }
    assert!(d.get(7).unwrap().check_ethereal());
    // Item DS1 — §3.13.2 (3): a new swing is not a clearer; the retry goes on until
    // the opening swing's frame-1 hook (`set_ethereal(1)`) ends it.
    assert!(d.movement(7, Some(0x0B), &mut r));
    assert!(d.get(7).unwrap().check_ethereal());
    for _ in 0..3 {
        d.step(1.0 / 30.0, &somebody, &mut r);
    }
    assert!(!d.get(7).unwrap().check_ethereal());
}

/// A body overlapping every door it is asked about, in the door's own cell.
struct Somebody;

impl super::DoorBodies for Somebody {
    fn active(&self, _: u32, _: [f32; 3]) -> bool {
        true
    }
    fn overlaps(&self, _: u32, cell: u32, _: &[ac_physics::collide::StaticPart]) -> bool {
        assert_eq!(cell, 0xA9B4_0001);
        true
    }
}

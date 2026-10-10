//! `physics/animation.md` §3.5's clock and §3.6's cyclic assembly, over
//! hand-built tables. The retail read (which route holds a door's swing) is
//! `cargo xtask parity dat-motion`.

use super::*;
use ac_dat::motion::{hash_key, AnimData, LinkGroup, MotionData, MotionTable};

fn anim(id: u32, low: i32, high: i32, fr: f32) -> AnimData {
    AnimData {
        anim_id: DataId(id),
        low_frame: low,
        high_frame: high,
        framerate: fr,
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

const STYLE: u32 = 0x8000_003D;

/// A door table shaped like the retail ones the census found: a 30-frame
/// `Off -> On` LINK and a ONE-frame `On` cycle.
fn door_table() -> MotionTable {
    MotionTable {
        did: DataId(0x0900_0004),
        default_style: STYLE,
        style_defaults: vec![(STYLE, DOOR_OFF)],
        cycles: vec![
            motion(
                hash_key(STYLE, DOOR_ON),
                vec![anim(0x0300_0001, 29, 29, 30.0)],
            ),
            motion(
                hash_key(STYLE, DOOR_OFF),
                vec![anim(0x0300_0001, 0, 0, 30.0)],
            ),
        ],
        modifiers: Vec::new(),
        links: vec![
            LinkGroup {
                key: hash_key(STYLE, DOOR_OFF),
                entries: vec![motion(DOOR_ON, vec![anim(0x0300_0001, 0, 29, 30.0)])],
            },
            LinkGroup {
                key: hash_key(STYLE, DOOR_ON),
                entries: vec![motion(DOOR_OFF, vec![anim(0x0300_0001, 0, 29, -30.0)])],
            },
        ],
    }
}

/// Every animation in these tests is 30 frames long.
fn frames(_: DataId) -> Option<usize> {
    Some(30)
}

#[test]
fn opening_assembles_the_link_first_then_the_held_cycle() {
    let t = door_table();
    let s = Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, frames).expect("assembled");
    // The whole point: TWO nodes, the swing first. A client that took only the
    // cycle would have one node of one frame and be open instantly.
    assert_eq!(s.nodes().len(), 2);
    assert_eq!((s.nodes()[0].low, s.nodes()[0].high), (0, 29));
    assert_eq!((s.nodes()[1].low, s.nodes()[1].high), (29, 29));
    assert!(!s.reached_cycle());
    assert_eq!(s.current(), Some((DataId(0x0300_0001), 0)));
}

#[test]
fn the_clock_walks_the_link_at_its_framerate_and_stops_on_the_held_frame() {
    let t = door_table();
    let mut s = Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, frames).unwrap();
    // 30 fps over 29 frames: the swing takes 29/30 s. At 1/30 s per step the
    // frame index is the step count.
    for step in 1..=29 {
        s.update(1.0 / 30.0);
        let (_, f) = s.current().unwrap();
        if step < 29 {
            assert_eq!(f, step as i64, "step {step}");
            assert!(!s.reached_cycle(), "step {step}");
        }
    }
    // ...and one more step tips it into the held-open cycle, which then loops
    // on its single frame forever.
    s.update(1.0 / 30.0);
    assert!(s.reached_cycle());
    assert_eq!(s.current(), Some((DataId(0x0300_0001), 29)));
    for _ in 0..10 {
        s.update(1.0 / 30.0);
        assert_eq!(s.current(), Some((DataId(0x0300_0001), 29)));
    }
}

#[test]
fn a_negative_framerate_runs_the_index_down_the_other_way() {
    // §3.5's mirror: the bound is `low_frame`, the start is `high + 1 - eps`.
    let t = door_table();
    let mut s = Sequence::assemble(&t, STYLE, DOOR_ON, DOOR_OFF, frames).unwrap();
    assert_eq!(s.nodes()[0].framerate, -30.0);
    assert_eq!(s.current().unwrap().1, 29);
    s.update(1.0 / 30.0);
    assert_eq!(s.current().unwrap().1, 28);
    for _ in 0..27 {
        s.update(1.0 / 30.0);
    }
    assert_eq!(s.current().unwrap().1, 1);
    // Frame 0 is still INSIDE the node — the backward bound is `low_frame`, so
    // the node is finished only when the index goes past it. That is the
    // `high + 1 - F_EPSILON` start doing its job: a 30-frame node takes 30
    // steps in either direction, visiting 29..0 here and 0..29 forwards.
    s.update(1.0 / 30.0);
    assert_eq!(s.current().unwrap().1, 0);
    assert!(!s.reached_cycle());
    s.update(1.0 / 30.0);
    assert!(s.reached_cycle());
    assert_eq!(s.current().unwrap().1, 0);
}

#[test]
fn a_big_quantum_crosses_a_node_boundary_and_keeps_the_leftover() {
    let t = door_table();
    let mut s = Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, frames).unwrap();
    // A whole second at 30 fps is more than the 29-frame link: the clock must
    // finish the link and land in the cycle rather than run off the end.
    s.update(1.0);
    assert!(s.reached_cycle());
    assert_eq!(s.current(), Some((DataId(0x0300_0001), 29)));
}

#[test]
fn a_zero_framerate_freezes_rather_than_spinning() {
    let mut s = Sequence::new(
        vec![SeqNode {
            anim: DataId(1),
            low: 0,
            high: 9,
            framerate: 0.0,
        }],
        0,
    )
    .unwrap();
    s.update(1.0);
    assert_eq!(s.current().unwrap().1, 0);
}

#[test]
fn an_unresolvable_animation_contributes_no_node() {
    let t = door_table();
    // Nothing resolves: there is no motion to play, and the caller must leave
    // the parts where they are rather than pose them from an empty sequence.
    assert!(Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, |_| None).is_none());
    // A zero-frame record is the same case.
    assert!(Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, |_| Some(0)).is_none());
}

#[test]
fn a_table_with_no_link_still_plays_its_cycle() {
    // 2 of the 63 retail door tables carry no Off->On link (`dat-motion`).
    let mut t = door_table();
    t.links.clear();
    let s = Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, frames).unwrap();
    assert_eq!(s.nodes().len(), 1);
    // With no link there is nothing to wait for: it is already at the cycle.
    assert!(s.reached_cycle());
}

#[test]
fn the_clock_reports_every_frame_it_leaves_with_the_play_direction() {
    // `animation.md` §3.4.2 step 1: forward, crossing i -> i+1 leaves frame i
    // with dir +1; backward, i -> i-1 leaves frame i with dir -1. A step that
    // does not cross a whole frame leaves nothing.
    let t = door_table();
    let mut s = Sequence::assemble(&t, STYLE, DOOR_OFF, DOOR_ON, frames).unwrap();
    assert!(
        s.update_crossings(0.5 / 30.0).is_empty(),
        "half a frame crosses nothing"
    );
    // 0.5 -> 1.5: frame 0 left.
    let c = s.update_crossings(1.0 / 30.0);
    assert_eq!(c.len(), 1);
    assert_eq!((c[0].frame, c[0].dir), (0, 1));
    // 1.5 -> 2.5: frame 1 left — the door's hook frame, ~67 ms in.
    let c = s.update_crossings(1.0 / 30.0);
    assert_eq!((c[0].frame, c[0].dir), (1, 1));
    // A big quantum crosses several at once, in order.
    let c = s.update_crossings(3.0 / 30.0);
    assert_eq!(c.iter().map(|x| x.frame).collect::<Vec<_>>(), vec![2, 3, 4]);
    // Run to the held cycle: the last frames of the link are crossed, capped at
    // its high frame, and the cycle's own frame is not "left" while it holds.
    let mut all = Vec::new();
    while !s.reached_cycle() {
        all.extend(s.update_crossings(1.0 / 30.0));
    }
    assert_eq!(all.last().map(|x| x.frame), Some(29));
    assert!(all.iter().all(|x| x.dir == 1));

    // Closing: the same animation at -30 fps from the top; frame 1 is left when
    // the floor drops below 1.0 — the last frames of shutting.
    let mut s = Sequence::assemble(&t, STYLE, DOOR_ON, DOOR_OFF, frames).unwrap();
    let mut all = Vec::new();
    while !s.reached_cycle() {
        all.extend(s.update_crossings(1.0 / 30.0));
    }
    assert!(all.iter().all(|x| x.dir == -1));
    let frames_left: Vec<i64> = all.iter().map(|x| x.frame).collect();
    assert_eq!(frames_left.first(), Some(&29));
    assert!(frames_left.contains(&1), "{frames_left:?}");
    assert!(
        frames_left.windows(2).all(|w| w[0] == w[1] + 1),
        "{frames_left:?}"
    );
}

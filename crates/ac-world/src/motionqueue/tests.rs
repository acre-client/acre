//! `physics/animation.md` §3.15–§3.17 over a hand-built table shaped like the
//! human table `0x09000001`'s NonCombat rows (the ids, frame counts and
//! framerates of §3.17's table; the retail read is `cargo xtask parity
//! motion-queue`).

use super::*;
use ac_dat::motion::{hash_key, AnimData, LinkGroup, MotionData};

const NC: u32 = 0x8000_003D;
const WALK: u32 = 0x4500_0005;
const RUN: u32 = 0x4400_0007;
const TURN_RIGHT: u32 = 0x6500_000D;
const FALLING: u32 = 0x4000_0015;
const LOG_OUT: u32 = 0x1000_011E;
const BOW: u32 = 0x1300_004C;
const CLAP: u32 = 0x1300_0080;

const A_READY: u32 = 0x0300_0001;
const A_RUN: u32 = 0x0300_0002;
const A_WALK: u32 = 0x0300_0003;
const A_READY_RUN: u32 = 0x0300_0005;
const A_READY_WALK: u32 = 0x0300_0006;
const A_RUN_READY: u32 = 0x0300_0007;
const A_WALK_READY: u32 = 0x0300_0009;
const A_WALK_RUN: u32 = 0x0300_000A;
const A_TURN: u32 = 0x0300_038C;
const A_FALLING: u32 = 0x0300_04A9;
const A_READY_FALLING: u32 = 0x0300_04AA;
const A_WALK_FALLING: u32 = 0x0300_04A7;
const A_LOGOUT: u32 = 0x0300_0C22;
const A_BOW: u32 = 0x0300_0531;
const A_CLAP: u32 = 0x0300_0533;

fn anim(id: u32, fps: f32) -> AnimData {
    AnimData {
        anim_id: DataId(id),
        low_frame: 0,
        high_frame: -1,
        framerate: fps,
    }
}

fn md(key: u32, bitfield: u8, anims: Vec<AnimData>, omega: Option<[f32; 3]>) -> MotionData {
    MotionData {
        key,
        bitfield,
        present: if omega.is_some() { 2 } else { 0 },
        anims,
        velocity: None,
        omega,
    }
}

fn human() -> (Arc<MotionTable>, BTreeMap<u32, usize>) {
    let cycles = vec![
        md(hash_key(NC, READY), 0, vec![anim(A_READY, 30.0)], None),
        md(hash_key(NC, WALK), 0, vec![anim(A_WALK, 66.9)], None),
        md(hash_key(NC, RUN), 0, vec![anim(A_RUN, 30.0)], None),
        md(
            hash_key(NC, TURN_RIGHT),
            2,
            vec![anim(A_TURN, 30.0)],
            Some([0.0, 0.0, -1.5]),
        ),
        md(hash_key(NC, FALLING), 0, vec![anim(A_FALLING, 30.0)], None),
    ];
    let modifiers = vec![md(
        TURN_RIGHT & 0x00FF_FFFF,
        0,
        vec![],
        Some([0.0, 0.0, -1.5]),
    )];
    let links = vec![
        LinkGroup {
            key: hash_key(NC, READY),
            entries: vec![
                md(WALK, 0, vec![anim(A_READY_WALK, 30.0)], None),
                md(RUN, 0, vec![anim(A_READY_RUN, 30.0)], None),
                md(FALLING, 0, vec![anim(A_READY_FALLING, 30.0)], None),
                md(LOG_OUT, 0, vec![anim(A_LOGOUT, 30.0)], None),
                md(BOW, 0, vec![anim(A_BOW, 30.0)], None),
                md(CLAP, 0, vec![anim(A_CLAP, 30.0)], None),
            ],
        },
        LinkGroup {
            key: hash_key(NC, WALK),
            entries: vec![
                md(READY, 0, vec![anim(A_WALK_READY, 30.0)], None),
                md(RUN, 0, vec![anim(A_WALK_RUN, 30.0)], None),
                md(FALLING, 0, vec![anim(A_WALK_FALLING, 30.0)], None),
            ],
        },
        LinkGroup {
            key: hash_key(NC, RUN),
            entries: vec![md(READY, 0, vec![anim(A_RUN_READY, 30.0)], None)],
        },
    ];
    let table = MotionTable {
        did: DataId(0x0900_0001),
        default_style: NC,
        style_defaults: vec![(NC, READY)],
        cycles,
        modifiers,
        links,
    };
    let frames: BTreeMap<u32, usize> = [
        (A_READY, 33),
        (A_WALK, 36),
        (A_RUN, 24),
        (A_READY_WALK, 11),
        (A_READY_RUN, 11),
        (A_RUN_READY, 12),
        (A_WALK_READY, 11),
        (A_WALK_RUN, 24),
        (A_TURN, 20),
        (A_FALLING, 22),
        (A_READY_FALLING, 6),
        (A_WALK_FALLING, 10),
        (A_LOGOUT, 170),
        (A_BOW, 15),
        (A_CLAP, 30),
    ]
    .into_iter()
    .collect();
    (Arc::new(table), frames)
}

fn fresh() -> MotionInterp {
    let (t, f) = human();
    MotionInterp::new(t, f)
}

fn anims_of(mi: &MotionInterp) -> Vec<u32> {
    mi.seq.nodes().iter().map(|n| n.anim.raw()).collect()
}

fn pending(mi: &MotionInterp) -> Vec<(u32, u32)> {
    mi.manager
        .pending()
        .iter()
        .map(|n| (n.motion, n.num_anims))
        .collect()
}

fn step(mi: &mut MotionInterp, n: usize) -> Vec<MotionDone> {
    let mut out = Vec::new();
    for _ in 0..n {
        mi.handle_movement();
        mi.update(1.0 / 30.0);
        mi.process_hooks();
        out.extend(mi.take_events().done);
    }
    out
}

#[test]
fn a_fresh_object_owes_one_ready_and_reports_it_on_the_first_drain() {
    let mut mi = fresh();
    assert_eq!(anims_of(&mi), vec![A_READY]);
    assert_eq!(pending(&mi), vec![(READY, 0)]);
    assert_eq!(mi.pending_motions().len(), 1);
    mi.handle_movement();
    let ev = mi.take_events();
    assert_eq!(
        ev.done,
        vec![MotionDone {
            motion: READY,
            success: true
        }]
    );
    assert!(pending(&mi).is_empty());
    assert!(mi.pending_motions().is_empty());
}

#[test]
fn trace_a_ready_walk_ready_is_three_motion_dones_and_one_loop_at_a_time() {
    // §3.17(a).
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    assert_eq!(anims_of(&mi), vec![A_READY_WALK, A_WALK]);
    assert_eq!(mi.seq.first_cyclic(), Some(1));
    assert_eq!(pending(&mi), vec![(WALK, 1)]);
    assert_eq!(mi.manager.state.substate, WALK);
    // The link-in: 11 frames at 30 fps = 0.3667 s. Ten steps stay inside it.
    let d = step(&mut mi, 10);
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(mi.current(), Some((DataId(A_READY_WALK), 10)));
    // The eleventh step ends it: `head != first_cyclic` -> AnimDone ->
    // counter 1 >= 1 -> MotionDone(WalkForward); apricot deletes the link.
    let d = step(&mut mi, 1);
    assert_eq!(
        d,
        vec![MotionDone {
            motion: WALK,
            success: true
        }]
    );
    assert_eq!(anims_of(&mi), vec![A_WALK]);
    assert!(pending(&mi).is_empty());
    assert!(mi.pending_motions().is_empty());
    // The cycle loops forever, reporting NOTHING (head == first_cyclic).
    let d = step(&mut mi, 200);
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(mi.current().map(|c| c.0), Some(DataId(A_WALK)));
    // Stop: the substate matches, so Ready at speed 1.0 with is_stop: the
    // playing cycle is deleted, curr goes null, link-out + Ready cycle.
    mi.stop_interpreted_motion(WALK, 1.0).unwrap();
    assert_eq!(anims_of(&mi), vec![A_WALK_READY, A_READY]);
    assert_eq!(mi.current(), Some((DataId(A_WALK_READY), 0)));
    assert_eq!(pending(&mi), vec![(READY, 1)]);
    assert_eq!(mi.manager.state.substate, READY);
    let d = step(&mut mi, 11);
    assert_eq!(
        d,
        vec![MotionDone {
            motion: READY,
            success: true
        }]
    );
    assert_eq!(anims_of(&mi), vec![A_READY]);
}

#[test]
fn a_bounce_inside_the_stop_link_collapses_to_standing_still() {
    // §3.15.5's worked sentence: Ready -> walk -> Ready with keyboard bounce
    // between: "the walk node and the second Ready node are zeroed, their two
    // link animations are unlinked, and the FIRST Ready node is still the one
    // that will report."
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    step(&mut mi, 20);
    mi.stop_interpreted_motion(WALK, 1.0).unwrap();
    assert_eq!(pending(&mi), vec![(READY, 1)]);
    step(&mut mi, 3);
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    assert_eq!(
        anims_of(&mi),
        vec![A_WALK_READY, A_READY_WALK, A_WALK],
        "a command during a link queues BEHIND it"
    );
    assert_eq!(pending(&mi), vec![(READY, 1), (WALK, 1)]);
    mi.stop_interpreted_motion(WALK, 1.0).unwrap();
    assert_eq!(pending(&mi), vec![(READY, 1), (WALK, 0), (READY, 0)]);
    assert_eq!(anims_of(&mi), vec![A_WALK_READY, A_READY]);
    assert_eq!(mi.current().map(|c| c.0), Some(DataId(A_WALK_READY)));
    // The first Ready still reports, when ITS link ends; the two zeroed nodes
    // ride out behind it on the same AnimationDone.
    let d = step(&mut mi, 8);
    assert_eq!(
        d,
        vec![
            MotionDone {
                motion: READY,
                success: true
            },
            MotionDone {
                motion: WALK,
                success: true
            },
            MotionDone {
                motion: READY,
                success: true
            },
        ]
    );
    assert!(mi.pending_motions().is_empty());
    assert_eq!(anims_of(&mi), vec![A_READY]);
}

#[test]
fn trace_b_the_logout_action_plays_the_dissolve_then_ready_with_no_reselection() {
    // §3.17(b).
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(LOG_OUT, 1.0, true, 0).unwrap();
    assert_eq!(anims_of(&mi), vec![A_LOGOUT, A_READY]);
    assert_eq!(pending(&mi), vec![(LOG_OUT, 1)]);
    assert_eq!(mi.manager.state.actions, vec![(LOG_OUT, 1.0)]);
    assert_eq!(
        mi.manager.state.substate, READY,
        "the action arm leaves the substate alone"
    );
    let d = step(&mut mi, 169);
    assert!(d.is_empty());
    let d = step(&mut mi, 1);
    assert_eq!(
        d,
        vec![MotionDone {
            motion: LOG_OUT,
            success: true
        }]
    );
    assert!(mi.manager.state.actions.is_empty());
    assert_eq!(anims_of(&mi), vec![A_READY]);
    // Nothing further: the Ready cycle appended behind the dissolve is current.
    let d = step(&mut mi, 100);
    assert!(d.is_empty());
}

#[test]
fn trace_c_a_key_during_an_action_waits_for_it() {
    // §3.17(c): forward at t = 1.0 s into the dissolve.
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(LOG_OUT, 1.0, true, 0).unwrap();
    step(&mut mi, 30);
    assert_eq!(mi.current(), Some((DataId(A_LOGOUT), 30)));
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    assert_eq!(anims_of(&mi), vec![A_LOGOUT, A_READY_WALK, A_WALK]);
    assert_eq!(pending(&mi), vec![(LOG_OUT, 1), (WALK, 1)]);
    assert_eq!(mi.current(), Some((DataId(A_LOGOUT), 30)), "not cut short");
    let d = step(&mut mi, 140);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].motion, LOG_OUT);
    assert_eq!(mi.current().map(|c| c.0), Some(DataId(A_READY_WALK)));
    let d = step(&mut mi, 11);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].motion, WALK);
    assert_eq!(anims_of(&mi), vec![A_WALK]);
    assert!(mi.manager.state.actions.is_empty());
}

#[test]
fn trace_d_two_accepted_commands_are_two_pushes_on_both_queues_in_order() {
    // §3.17(d).
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(BOW, 1.0, true, 0).unwrap();
    mi.do_interpreted_motion(CLAP, 1.0, true, 0).unwrap();
    assert_eq!(pending(&mi), vec![(BOW, 1), (CLAP, 1)]);
    assert_eq!(
        mi.pending_motions()
            .iter()
            .map(|p| p.command)
            .collect::<Vec<_>>(),
        vec![BOW, CLAP]
    );
    assert_eq!(anims_of(&mi), vec![A_BOW, A_CLAP, A_READY]);
    let d = step(&mut mi, 15);
    assert_eq!(d.iter().map(|d| d.motion).collect::<Vec<_>>(), vec![BOW]);
    let d = step(&mut mi, 30);
    assert_eq!(d.iter().map(|d| d.motion).collect::<Vec<_>>(), vec![CLAP]);
    assert!(mi.manager.state.actions.is_empty());
    assert!(mi.pending_motions().is_empty());
}

#[test]
fn a_turn_from_ready_is_the_substate_and_the_reissued_ready_is_a_no_op() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(TURN_RIGHT, 1.0, true, 0).unwrap();
    assert_eq!(mi.manager.state.substate, TURN_RIGHT);
    assert_eq!(anims_of(&mi), vec![A_TURN]);
    assert_eq!(mi.seq.omega, [0.0, 0.0, -1.5]);
    step(&mut mi, 5);
    let f = mi.seq.frame_number();
    // `apply_interpreted_movement` re-issues Ready first: §3.15.2's guard.
    mi.do_interpreted_motion(READY, 1.0, true, 0).unwrap();
    assert_eq!(mi.manager.state.substate, TURN_RIGHT);
    assert_eq!(mi.seq.frame_number(), f);
    // Release: the substate matches, so Ready with is_stop; §3.15.7 answer 3's
    // third clause (the incoming command IS the style default) skips the push.
    mi.stop_interpreted_motion(TURN_RIGHT, 1.0).unwrap();
    assert_eq!(mi.manager.state.substate, READY);
    assert_eq!(anims_of(&mi), vec![A_READY]);
    assert_eq!(mi.seq.omega, [0.0; 3]);
    assert!(mi.manager.state.modifiers.is_empty());
}

#[test]
fn a_turn_in_place_reissued_is_refused_by_is_allowed_and_becomes_the_overlay() {
    // §3.15.7 answer 2 + 4, literally: `is_allowed` is tested BEFORE the retime,
    // so a held turn-in-place substate re-issued (any later input rebuild) falls
    // to the modifier arm; `add_modifier` fails (== the substate), the stop
    // re-enters Ready, the second `add_modifier` succeeds — the idle cycle with
    // the −1.5 rad/s overlay. Retail's arms, reproduced.
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(TURN_RIGHT, 1.0, true, 0).unwrap();
    assert_eq!(anims_of(&mi), vec![A_TURN]);
    mi.do_interpreted_motion(TURN_RIGHT, 1.0, true, 0).unwrap();
    assert_eq!(mi.manager.state.substate, READY);
    assert_eq!(mi.manager.state.modifiers, vec![(TURN_RIGHT, 1.0)]);
    assert_eq!(anims_of(&mi), vec![A_READY]);
    assert!((mi.seq.omega[2] + 1.5).abs() < 1e-6);
}

#[test]
fn the_style_reissued_is_a_free_pair_on_both_queues_and_the_sequence_is_untouched() {
    // §3.15.7 answer 1: `GetObjectSequence` returns at once with num_anims 0;
    // the caller pushes {style, 0} on both queues, drained at the next check.
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    step(&mut mi, 20);
    let before = mi.seq.clone();
    mi.do_interpreted_motion(NC, 1.0, true, 0).unwrap();
    assert_eq!(mi.seq, before);
    let ev = mi.take_events();
    assert_eq!(
        ev.done,
        vec![MotionDone {
            motion: NC,
            success: true
        }]
    );
    assert!(pending(&mi).is_empty());
    assert!(mi.pending_motions().is_empty());
}

#[test]
fn releasing_forward_under_a_held_turn_resumes_the_turn_in_place_cycle() {
    // §3.15.7 answer 6: the stop's cyclic arm sets substate = Ready and then
    // `re_modify` re-issues TurnRight, which `is_allowed` now passes.
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(RUN, 1.0, true, 0).unwrap();
    step(&mut mi, 20);
    mi.do_interpreted_motion(TURN_RIGHT, 1.0, true, 0).unwrap();
    assert_eq!(mi.manager.state.modifiers, vec![(TURN_RIGHT, 1.0)]);
    mi.stop_interpreted_motion(RUN, 1.0).unwrap();
    assert_eq!(mi.manager.state.substate, TURN_RIGHT);
    assert!(mi.manager.state.modifiers.is_empty());
    assert_eq!(anims_of(&mi), vec![A_RUN_READY, A_TURN]);
    assert!((mi.seq.omega[2] + 1.5).abs() < 1e-6);
}

#[test]
fn a_backward_node_starts_at_its_high_end_and_plays() {
    // §3.15.7 answer 5: WalkBackwards = WalkForward × −0.65 reads the REVERSE
    // table — the stop-walk link at −19.5 fps — starting at 11 − ε.
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, -0.65, true, 0).unwrap();
    let n = mi.seq.nodes()[0];
    assert_eq!(n.anim.raw(), A_WALK_READY);
    assert!((n.framerate + 19.5).abs() < 1e-4);
    assert!((mi.seq.frame_number() - (11.0 - crate::seq::F_EPSILON)).abs() < 1e-5);
    let mut steps_in_link = 0;
    for _ in 0..40 {
        if mi.current().map(|c| c.0.raw()) == Some(A_WALK_READY) {
            steps_in_link += 1;
        }
        step(&mut mi, 1);
    }
    assert!(steps_in_link >= 15, "{steps_in_link}");
    assert_eq!(mi.current().map(|c| c.0.raw()), Some(A_WALK));
    assert!((mi.seq.nodes()[0].framerate + 43.485).abs() < 1e-3);
}

#[test]
fn a_turn_while_walking_is_the_modifier_arm_and_keeps_the_walk_phase() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    step(&mut mi, 20);
    let f = mi.seq.frame_number();
    mi.do_interpreted_motion(TURN_RIGHT, 1.5, true, 0).unwrap();
    assert_eq!(mi.manager.state.substate, WALK);
    assert_eq!(mi.manager.state.modifiers, vec![(TURN_RIGHT, 1.5)]);
    assert_eq!(anims_of(&mi), vec![A_WALK]);
    assert_eq!(mi.seq.frame_number(), f);
    assert!((mi.seq.omega[2] + 2.25).abs() < 1e-6);
    // Re-issued at another speed: replaced, not doubled.
    mi.do_interpreted_motion(TURN_RIGHT, 1.0, true, 0).unwrap();
    assert!((mi.seq.omega[2] + 1.5).abs() < 1e-6);
    assert_eq!(mi.manager.state.modifiers.len(), 1);
    mi.stop_interpreted_motion(TURN_RIGHT, 1.0).unwrap();
    assert!(mi.manager.state.modifiers.is_empty());
    assert!(mi.seq.omega[2].abs() < 1e-6);
    assert_eq!(anims_of(&mi), vec![A_WALK]);
}

#[test]
fn walking_out_of_a_turn_in_place_keeps_the_turn_as_a_modifier() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(TURN_RIGHT, 1.0, true, 0).unwrap();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    assert_eq!(mi.manager.state.substate, WALK);
    assert_eq!(mi.manager.state.modifiers, vec![(TURN_RIGHT, 1.0)]);
}

#[test]
fn a_walk_that_leaves_the_ground_links_into_falling() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    step(&mut mi, 20);
    mi.do_interpreted_motion(FALLING, 1.0, true, 0).unwrap();
    assert_eq!(anims_of(&mi), vec![A_WALK_FALLING, A_FALLING]);
    assert_eq!(mi.manager.state.substate, FALLING);
}

#[test]
fn remove_link_animations_drops_the_links_and_reports_every_pending_motion_failed() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    step(&mut mi, 3);
    mi.remove_link_animations();
    assert_eq!(anims_of(&mi), vec![A_WALK]);
    assert_eq!(mi.current(), Some((DataId(A_WALK), 0)));
    let ev = mi.take_events();
    assert_eq!(
        ev.done,
        vec![MotionDone {
            motion: WALK,
            success: false
        }]
    );
    assert!(mi.pending_motions().is_empty());
}

#[test]
fn no_contact_refuses_an_action_and_silently_queues_nothing_for_a_cycle() {
    let mut mi = fresh();
    assert_eq!(
        mi.do_interpreted_motion(LOG_OUT, 1.0, false, 0),
        Err(ERR_NO_CONTACT)
    );
    // The arm's tail drains the fresh Ready either way; nothing was queued.
    assert!(pending(&mi).is_empty());
    assert_eq!(mi.do_interpreted_motion(WALK, 1.0, false, 0), Ok(()));
    assert!(pending(&mi).is_empty());
    assert!(mi.pending_motions().is_empty());
    assert_eq!(anims_of(&mi), vec![A_READY]);
}

#[test]
fn a_refused_stop_answers_0x43_and_pushes_on_neither_queue() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    assert_eq!(
        mi.stop_interpreted_motion(TURN_RIGHT, 1.0),
        Err(ERR_REFUSED)
    );
    assert!(pending(&mi).is_empty());
    assert!(mi.pending_motions().is_empty());
}

#[test]
fn rerunning_the_same_walk_is_a_retime_with_the_phase_kept() {
    let mut mi = fresh();
    mi.handle_movement();
    mi.take_events();
    mi.do_interpreted_motion(WALK, 1.0, true, 0).unwrap();
    step(&mut mi, 30);
    let f = mi.seq.frame_number();
    mi.do_interpreted_motion(WALK, 2.0, true, 0).unwrap();
    assert_eq!(mi.seq.frame_number(), f);
    assert!((mi.seq.nodes()[0].framerate - 133.8).abs() < 1e-3);
    // The retime's node carries 0 and completes synchronously, inside the
    // same call that issued it (§3.15.4).
    assert!(pending(&mi).is_empty());
    assert_eq!(
        mi.take_events().done,
        vec![MotionDone {
            motion: WALK,
            success: true
        }]
    );
}

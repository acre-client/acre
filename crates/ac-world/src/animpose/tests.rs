//! `physics/animation.md` §3.10's four laws, one test each, over hand-built
//! records. The real-record half is `cargo xtask parity portal-tunnel-spin`.

use super::*;
use ac_dat::animation::{AnimFrame, Animation};
use ac_types::DataId;

const UNIT: [f32; 3] = [1.0, 1.0, 1.0];
const IDENT: [f32; 4] = [1.0, 0.0, 0.0, 0.0];

fn fr(o: [f32; 3], q: [f32; 4]) -> Frame {
    Frame { origin: o, quat: q }
}

/// `num_parts` poses per frame, `frames.len()` frames; part `p` of frame `f`
/// gets origin `(f, p, 0)` so a test can name what it expects.
fn anim(num_parts: u32, frames: usize) -> Animation {
    Animation {
        did: DataId::new(0x0300_0001),
        flags: 0,
        num_parts,
        pos_frames: None,
        part_frames: (0..frames)
            .map(|f| AnimFrame {
                frames: (0..num_parts)
                    .map(|p| fr([f as f32, p as f32, 0.0], IDENT))
                    .collect(),
                hooks: Vec::new(),
            })
            .collect(),
    }
}

/// Law 1: `floor()` picks ONE frame and uses it verbatim — nothing blends.
/// 2.9 and 2.0 must give the identical pose, and 3.0 a different one.
#[test]
fn the_pose_is_a_step_function_of_frame_number() {
    let a = anim(1, 5);
    let mut at_20 = [Frame::IDENTITY];
    let mut at_29 = [Frame::IDENTITY];
    let mut at_30 = [Frame::IDENTITY];
    pose(&Frame::IDENTITY, &a, 2.0, UNIT, &mut at_20);
    pose(&Frame::IDENTITY, &a, 2.9, UNIT, &mut at_29);
    pose(&Frame::IDENTITY, &a, 3.0, UNIT, &mut at_30);
    assert_eq!(at_20, at_29, "2.0 and 2.9 must be the same frame");
    assert_ne!(at_29, at_30);
    assert_eq!(at_29[0].origin, [2.0, 0.0, 0.0]);
}

/// Law 2: part frames are ABSOLUTE — composed with the OBJECT frame, never
/// with the part's previous pose. Posing the same frame twice is idempotent;
/// a delta model would drift.
#[test]
fn part_frames_are_absolute_not_deltas() {
    let a = anim(1, 3);
    let obj = fr([10.0, 0.0, 0.0], IDENT);
    let mut out = [Frame::IDENTITY];
    pose(&obj, &a, 1.0, UNIT, &mut out);
    let once = out;
    pose(&obj, &a, 1.0, UNIT, &mut out);
    assert_eq!(once, out, "re-posing the same frame must not accumulate");
    assert_eq!(out[0].origin, [11.0, 0.0, 0.0]);
}

/// Law 3: the loop runs to `min(setup parts, AnimFrame parts)` and the tail
/// keeps its previous pose. 106 of 436 retail motion tables hit this.
#[test]
fn parts_past_the_animations_count_keep_their_pose() {
    let a = anim(2, 3); // the animation poses two parts
    let sentinel = fr([-1.0, -1.0, -1.0], IDENT);
    let mut out = [Frame::IDENTITY, Frame::IDENTITY, sentinel]; // the Setup has three
    assert_eq!(
        pose(&Frame::IDENTITY, &a, 1.0, UNIT, &mut out),
        Posed::Wrote(2)
    );
    assert_eq!(out[0].origin, [1.0, 0.0, 0.0]);
    assert_eq!(out[1].origin, [1.0, 1.0, 0.0]);
    assert_eq!(out[2], sentinel, "the untouched tail must not be reset");
}

/// Law 4: outside the record `get_part_frame` is NULL and `UpdateParts`
/// returns at once — EVERY part keeps its pose, including covered ones. A
/// reader that clamped the index instead would silently freeze on the last
/// frame rather than on the previous pose, which is a different picture.
#[test]
fn an_index_outside_the_record_writes_nothing_at_all() {
    let a = anim(1, 3);
    let mut out = [Frame::IDENTITY];
    pose(&Frame::IDENTITY, &a, 2.0, UNIT, &mut out);
    let held = out;
    assert_eq!(pose(&Frame::IDENTITY, &a, 3.0, UNIT, &mut out), Posed::Kept);
    assert_eq!(out, held);
    assert_eq!(
        pose(&Frame::IDENTITY, &a, -1.0, UNIT, &mut out),
        Posed::Kept
    );
    assert_eq!(out, held);
}

/// The object's own frame and scale go through `Frame::combine`'s scale
/// overload, the same one `world/objects.md` §3.6's resting pose uses.
#[test]
fn the_object_frame_and_scale_compose_as_objects_md_3_6() {
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let a = anim(1, 2);
    let obj = fr([0.0, 0.0, 5.0], [s, 0.0, 0.0, s]); // 90 deg about +Z
    let mut out = [Frame::IDENTITY];
    pose(&obj, &a, 1.0, [2.0, 1.0, 1.0], &mut out);
    // part origin (1,0,0) -> scaled (2,0,0) -> rotated (0,2,0) -> +obj (0,2,5)
    let o = out[0].origin;
    assert!(
        (o[0]).abs() < 1e-5 && (o[1] - 2.0).abs() < 1e-5 && (o[2] - 5.0).abs() < 1e-5,
        "{o:?}"
    );
}

/// The turn measurement: a quarter turn about +Z between two frames reads as
/// 90 degrees, and `q`/`-q` (the same rotation) must not read as 180.
#[test]
fn part_turn_degrees_measures_the_rotation_between_two_frames() {
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let a = Animation {
        did: DataId::new(0x0300_0002),
        flags: 0,
        num_parts: 1,
        pos_frames: None,
        part_frames: vec![
            AnimFrame {
                frames: vec![fr([0.0; 3], IDENT)],
                hooks: Vec::new(),
            },
            AnimFrame {
                frames: vec![fr([0.0; 3], [s, 0.0, 0.0, s])],
                hooks: Vec::new(),
            },
            AnimFrame {
                frames: vec![fr([0.0; 3], [-1.0, 0.0, 0.0, 0.0])],
                hooks: Vec::new(),
            },
        ],
    };
    let d = part_turn_degrees(&a, 0, 0, 1).unwrap();
    assert!((d - 90.0).abs() < 1e-4, "{d}");
    let same = part_turn_degrees(&a, 0, 0, 2).unwrap();
    assert!(same.abs() < 1e-4, "-q is the same rotation, got {same}");
    assert!(part_turn_degrees(&a, 0, 0, 9).is_none());
    assert!(part_turn_degrees(&a, 7, 0, 1).is_none());
}

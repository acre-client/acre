//! `physics/animation.md` §3.4/§3.4.1 unit tests, over hand-built records.
//!
//! The real-data half is `cargo xtask parity dat-anim`, which walks every
//! `ANIM` record in the portal. These pin the *grammar* the way the spec states
//! it, including the two places a reader can be wrong without leaving a
//! remainder on retail data.

use super::*;

fn f32b(v: f32) -> [u8; 4] {
    v.to_le_bytes()
}

/// 28 bytes: origin then quaternion (w, x, y, z).
fn frame_bytes(o: [f32; 3], q: [f32; 4]) -> Vec<u8> {
    let mut v = Vec::new();
    for x in o {
        v.extend_from_slice(&f32b(x));
    }
    for x in q {
        v.extend_from_slice(&f32b(x));
    }
    v
}

fn header(did: u32, flags: u32, num_parts: u32, num_frames: u32) -> Vec<u8> {
    let mut v = Vec::new();
    for x in [did, flags, num_parts, num_frames] {
        v.extend_from_slice(&x.to_le_bytes());
    }
    v
}

/// The minimum legal record: no root motion, one part, two frames, no hooks.
fn simple() -> Vec<u8> {
    let mut b = header(0x0300_0001, 0, 1, 2);
    b.extend(frame_bytes([1.0, 2.0, 3.0], [1.0, 0.0, 0.0, 0.0]));
    b.extend_from_slice(&0u32.to_le_bytes()); // num_frame_hooks
    b.extend(frame_bytes([4.0, 5.0, 6.0], [0.0, 1.0, 0.0, 0.0]));
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

#[test]
fn parses_a_hookless_record_to_exact_consumption() {
    let a = Animation::parse(&simple()).expect("parse");
    assert_eq!(a.did, DataId(0x0300_0001));
    assert_eq!(a.num_parts, 1);
    assert_eq!(a.num_frames(), 2);
    assert!(a.pos_frames.is_none());
    assert_eq!(a.part_frames[0].frames[0].origin, [1.0, 2.0, 3.0]);
    assert_eq!(a.part_frames[1].frames[0].quat, [0.0, 1.0, 0.0, 0.0]);
    assert_eq!(a.hook_count(), 0);
}

#[test]
fn re_encodes_byte_exact() {
    let b = simple();
    assert_eq!(Animation::parse(&b).unwrap().encode().unwrap(), b);
}

/// §3.4: the hook-count word is present on **every** frame, not only when
/// `flags & 2` is set. A reader that made it conditional would read one of
/// these frames' pose out of the next frame's bytes — and on this record it
/// leaves a remainder, which is what the real-data gate detects.
#[test]
fn the_hook_count_word_is_not_conditional_on_the_has_hooks_flag() {
    let b = simple();
    assert_eq!(b.len(), 16 + 2 * (28 + 4));
    let a = Animation::parse(&b).unwrap();
    assert_eq!(a.flags & FLAG_HAS_HOOKS, 0);
    assert_eq!(a.part_frames.len(), 2);
    // Drop the two count words and the record no longer consumes exactly.
    let mut short = header(0x0300_0001, 0, 1, 2);
    short.extend(frame_bytes([1.0, 2.0, 3.0], [1.0, 0.0, 0.0, 0.0]));
    short.extend(frame_bytes([4.0, 5.0, 6.0], [0.0, 1.0, 0.0, 0.0]));
    // It fails as `ImplausibleCount { what: "part_frames" }`: two frames of
    // `28 * num_parts + 4` need 64 bytes and this record has 56 left, so the
    // header's own arithmetic is short before a single frame is read. The point
    // is that it does not parse — a reader that made the hook-count word
    // conditional on `flags & 2` would consume this record exactly and read
    // frame 1's pose out of frame 0's bytes.
    assert!(matches!(
        Animation::parse(&short),
        Err(AnimError::ImplausibleCount {
            what: "part_frames",
            ..
        })
    ));
}

/// §3.4 bit 0: `pos_frames` is `num_frames` entries of 28 bytes, and it is the
/// **root motion** — separate from the pose, because those are deltas.
#[test]
fn the_pos_frames_array_appears_only_under_flag_bit_0() {
    let mut b = header(0x0300_0002, FLAG_POS_FRAMES, 1, 1);
    b.extend(frame_bytes([0.1, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]));
    b.extend(frame_bytes([9.0, 9.0, 9.0], [1.0, 0.0, 0.0, 0.0]));
    b.extend_from_slice(&0u32.to_le_bytes());
    let a = Animation::parse(&b).expect("parse");
    let pf = a.pos_frames.as_ref().expect("pos_frames present");
    assert_eq!(pf.len(), 1);
    assert_eq!(pf[0].origin, [0.1, 0.0, 0.0]);
    assert_eq!(a.part_frames[0].frames[0].origin, [9.0, 9.0, 9.0]);
    assert_eq!(a.encode().unwrap(), b);
}

fn with_one_hook(hook: &[u8]) -> Vec<u8> {
    let mut b = header(0x0300_0003, FLAG_HAS_HOOKS, 1, 1);
    b.extend(frame_bytes([0.0; 3], [1.0, 0.0, 0.0, 0.0]));
    b.extend_from_slice(&1u32.to_le_bytes());
    b.extend_from_slice(hook);
    b
}

#[test]
fn a_fixed_width_hook_round_trips() {
    // type 2 SoundTableHook, direction +1, payload {u32 sound type}
    let mut h = Vec::new();
    h.extend_from_slice(&2u32.to_le_bytes());
    h.extend_from_slice(&1i32.to_le_bytes());
    h.extend_from_slice(&7u32.to_le_bytes());
    let b = with_one_hook(&h);
    let a = Animation::parse(&b).expect("parse");
    let hook = &a.part_frames[0].hooks[0];
    assert_eq!(hook.direction, 1);
    assert_eq!(hook.payload, HookPayload::SoundTable { sound_type: 7 });
    assert_eq!(a.encode().unwrap(), b);
}

/// §3.4.1: type **4** `AnimDoneHook` is not in the dispatch and takes the
/// `default` arm — the two header words are consumed and **no payload is
/// read**. It is a legal zero-payload hook, not an unknown type.
#[test]
fn type_4_is_a_zero_payload_hook_and_not_an_error() {
    let mut h = Vec::new();
    h.extend_from_slice(&4u32.to_le_bytes());
    h.extend_from_slice(&(-2i32).to_le_bytes());
    let b = with_one_hook(&h);
    let a = Animation::parse(&b).expect("parse");
    assert_eq!(a.part_frames[0].hooks[0].payload, HookPayload::Empty(4));
    assert_eq!(a.part_frames[0].hooks[0].direction, -2);
    assert_eq!(a.encode().unwrap(), b);
}

/// §3.4.1: outside 0..=26 nothing is read, so the rest of the frame is
/// garbage — *"an unknown type is not a resynchronisation point"*. Refused.
#[test]
fn an_unknown_hook_type_is_refused_rather_than_skipped() {
    let mut h = Vec::new();
    h.extend_from_slice(&27u32.to_le_bytes());
    h.extend_from_slice(&1i32.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    match Animation::parse(&with_one_hook(&h)) {
        Err(AnimError::UnknownHook { hook_type, .. }) => assert_eq!(hook_type, 27),
        other => panic!("expected UnknownHook, got {other:?}"),
    }
}

/// §3.4.1: `ReplaceObjectHook` is the one **variable-width** payload —
/// `{u8 part_index, packed-DID}` is 3 bytes in the short form and 5 in the
/// long, and `PackSize = round_up_4(8 + payload)` pads each to 12 and 16.
#[test]
fn the_replace_object_hook_is_variable_width_and_pads_to_four() {
    // short form: delta < 0x4000 -> one u16
    let mut h = Vec::new();
    h.extend_from_slice(&5u32.to_le_bytes());
    h.extend_from_slice(&1i32.to_le_bytes());
    h.push(3);
    h.extend_from_slice(&0x0123u16.to_le_bytes());
    h.push(0); // round_up_4(8 + 3) = 12
    assert_eq!(h.len(), 12);
    let b = with_one_hook(&h);
    let a = Animation::parse(&b).expect("short-form parse");
    assert_eq!(
        a.part_frames[0].hooks[0].payload,
        HookPayload::ReplaceObject {
            part_index: 3,
            part_id: DataId(0x0100_0123),
        }
    );
    assert_eq!(a.encode().unwrap(), b);

    // long form: delta >= 0x4000 -> bit 15 set, then the low word
    let mut h = Vec::new();
    h.extend_from_slice(&5u32.to_le_bytes());
    h.extend_from_slice(&(-1i32).to_le_bytes());
    h.push(1);
    h.extend_from_slice(&(0x8000u16 | 0x0002).to_le_bytes());
    h.extend_from_slice(&0xBEEFu16.to_le_bytes());
    h.extend_from_slice(&[0, 0, 0]); // round_up_4(8 + 5) = 16
    assert_eq!(h.len(), 16);
    let b = with_one_hook(&h);
    let a = Animation::parse(&b).expect("long-form parse");
    assert_eq!(
        a.part_frames[0].hooks[0].payload,
        HookPayload::ReplaceObject {
            part_index: 1,
            part_id: DataId(0x0102_BEEF),
        }
    );
    assert_eq!(a.encode().unwrap(), b);
}

/// The pad bytes are zero in retail; keeping a non-zero one out of the model
/// would make `encode` claim bytes the record did not hold.
#[test]
fn a_non_zero_alignment_pad_is_refused() {
    let mut h = Vec::new();
    h.extend_from_slice(&5u32.to_le_bytes());
    h.extend_from_slice(&1i32.to_le_bytes());
    h.push(0);
    h.extend_from_slice(&1u16.to_le_bytes());
    h.push(0xAB);
    assert!(matches!(
        Animation::parse(&with_one_hook(&h)),
        Err(AnimError::NonZeroPad { byte: 0xAB, .. })
    ));
}

#[test]
fn trailing_bytes_are_refused() {
    let mut b = simple();
    b.push(0);
    assert!(matches!(
        Animation::parse(&b),
        Err(AnimError::Trailing { left: 1, .. })
    ));
}

/// A header claiming more frames than the record can hold must not allocate
/// the claim.
#[test]
fn an_implausible_frame_count_is_refused_before_allocating() {
    let b = header(0x0300_0004, 0, 4, 0x7FFF_FFFF);
    assert!(matches!(
        Animation::parse(&b),
        Err(AnimError::ImplausibleCount { .. })
    ));
}

/// §3.10: `get_part_frame` answers `None` outside `0 <= i < num_frames`, and on
/// a `None` `UpdateParts` returns immediately — every part keeps its last pose.
#[test]
fn part_frame_is_none_outside_the_range() {
    let a = Animation::parse(&simple()).unwrap();
    assert!(a.part_frame(0).is_some());
    assert!(a.part_frame(1).is_some());
    assert!(a.part_frame(2).is_none());
    assert!(a.part_frame(-1).is_none());
}

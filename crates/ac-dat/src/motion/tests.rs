//! `physics/animation.md` §3.2/§3.2.1/§3.3 over hand-built records.
//!
//! The retail census (every `MTABLE` in the portal consuming exactly and
//! re-encoding byte-exact) is `cargo xtask parity dat-motion`; these are the
//! shape tests that can run with no DAT.

use super::*;

fn u32s(out: &mut Vec<u8>, vs: &[u32]) {
    for v in vs {
        out.extend_from_slice(&v.to_le_bytes());
    }
}

/// A `MotionData` with `n` anims and the two vectors chosen by `present`.
fn motion(key: u32, bitfield: u8, present: u8, anims: &[(u32, i32, i32, f32)]) -> Vec<u8> {
    let mut b = Vec::new();
    u32s(&mut b, &[key]);
    b.push(anims.len() as u8);
    b.push(bitfield);
    b.push(present);
    b.push(0);
    for (id, lo, hi, fr) in anims {
        u32s(&mut b, &[*id]);
        b.extend_from_slice(&lo.to_le_bytes());
        b.extend_from_slice(&hi.to_le_bytes());
        b.extend_from_slice(&fr.to_le_bytes());
    }
    if present & MD_HAS_VELOCITY != 0 {
        u32s(&mut b, &[0x3F80_0000, 0, 0]); // (1, 0, 0)
    }
    if present & MD_HAS_OMEGA != 0 {
        u32s(&mut b, &[0, 0, 0x4000_0000]); // (0, 0, 2)
    }
    b
}

/// A minimal table: one style default, one cycle, no modifiers, one link group.
fn table() -> Vec<u8> {
    let mut b = Vec::new();
    u32s(&mut b, &[0x0900_0042, 0x8000_003D]); // did, default_style
    u32s(&mut b, &[1, 0x8000_003D, 0x4100_0003]); // style_defaults
    u32s(&mut b, &[2]); // cycles
    b.extend_from_slice(&motion(
        hash_key(0x8000_003D, 0x0B),
        0,
        0,
        &[(0x0300_0111, 0, -1, 15.0)],
    ));
    b.extend_from_slice(&motion(
        hash_key(0x8000_003D, 0x0C),
        MD_DEFAULT_SUBSTATE_ONLY,
        MD_HAS_VELOCITY | MD_HAS_OMEGA,
        &[(0x0300_0112, 3, 9, -15.0)],
    ));
    u32s(&mut b, &[0]); // modifiers
    u32s(&mut b, &[1]); // links
    u32s(&mut b, &[hash_key(0x8000_003D, 0x0C), 1]);
    b.extend_from_slice(&motion(0x0B, 0, 0, &[(0x0300_0113, 0, 5, 30.0)]));
    b
}

#[test]
fn a_record_parses_to_exact_consumption_and_re_encodes_byte_exact() {
    let b = table();
    let t = MotionTable::parse(&b).expect("parse");
    assert_eq!(t.did, DataId(0x0900_0042));
    assert_eq!(t.default_style, 0x8000_003D);
    assert_eq!(t.style_defaults, vec![(0x8000_003D, 0x4100_0003)]);
    assert_eq!(t.cycles.len(), 2);
    assert!(t.modifiers.is_empty());
    assert_eq!(t.links.len(), 1);
    assert_eq!(t.encode(), b);
}

#[test]
fn the_two_flag_bytes_are_not_interchangeable() {
    // §3.3's own warning, made a test: swapping +5 and +6 changes what the
    // record MEANS even when both parses consume exactly.
    let t = MotionTable::parse(&table()).unwrap();
    let off = &t.cycles[1];
    assert_eq!(off.bitfield, MD_DEFAULT_SUBSTATE_ONLY);
    assert_eq!(off.present, MD_HAS_VELOCITY | MD_HAS_OMEGA);
    assert_eq!(off.velocity, Some([1.0, 0.0, 0.0]));
    assert_eq!(off.omega, Some([0.0, 0.0, 2.0]));
    // The +5 byte is the one `is_allowed` reads.
    assert!(!off.allowed_from(0x0B, 0x4100_0003));
    assert!(off.allowed_from(0x4100_0003, 0x4100_0003));
    // ...and the +6 byte is the one the vectors' presence rides on.
    let on = &t.cycles[0];
    assert_eq!(on.velocity, None);
    assert_eq!(on.omega, None);
    assert!(on.allowed_from(0x0B, 0x4100_0003));
}

#[test]
fn the_hash_key_is_the_style_low_word_over_the_command_serial() {
    // §3.2.1's worked example: NonCombat 0x8000003D -> 0x003D0000.
    assert_eq!(hash_key(0x8000_003D, 0x0B), 0x003D_000B);
    // The two operands overlap in bits 16-23 and every retail serial is below
    // 0x10000, so the overlap is harmless — asserted rather than assumed.
    assert_eq!(hash_key(0x8000_003D, 0x4100_0003), 0x003D_0003);
}

#[test]
fn a_cycle_falls_back_to_the_default_style_and_a_link_to_the_zero_command() {
    let t = MotionTable::parse(&table()).unwrap();
    // Present under its own style.
    assert!(t.cycle(0x8000_003D, 0x0B).is_some());
    // Absent under another style, found through default_style.
    assert!(t.cycle(0x8000_003E, 0x0B).is_some());
    assert!(t.cycle(0x8000_003D, 0x99).is_none());
    // The link table's OUTER key is the `from` command, the inner the full `to`.
    assert_eq!(
        t.link(0x8000_003D, 0x0C, 0x0B).map(|m| m.anims[0].anim_id),
        Some(DataId(0x0300_0113))
    );
    assert!(t.link(0x8000_003D, 0x0B, 0x0C).is_none());
}

#[test]
fn the_frame_clamp_is_in_the_specs_order() {
    // §3.5: high < 0 -> last; low >= n -> last; high >= n -> last; high < low -> low.
    let a = |lo, hi| AnimData {
        anim_id: DataId(0),
        low_frame: lo,
        high_frame: hi,
        framerate: 1.0,
    };
    assert_eq!(a(0, -1).clamped(10), (0, 9));
    assert_eq!(a(20, -1).clamped(10), (9, 9));
    assert_eq!(a(2, 40).clamped(10), (2, 9));
    assert_eq!(a(7, 3).clamped(10), (7, 7));
    // A one-frame record still describes a non-empty range.
    assert_eq!(a(0, -1).clamped(1), (0, 0));
}

#[test]
fn a_short_record_and_a_lying_count_are_refused_rather_than_absorbed() {
    // Every truncation is refused; WHICH refusal depends on where the cut
    // lands, because `fits` catches a count whose entries cannot fit before the
    // cursor ever reaches them. Both are refusals, and the property under test
    // is that none of them is absorbed.
    let b = table();
    for cut in 1..b.len() {
        assert!(
            MotionTable::parse(&b[..cut]).is_err(),
            "a record cut to {cut} of {} bytes parsed",
            b.len()
        );
    }
    // A cycles count that cannot fit is caught before the allocation.
    let mut b = Vec::new();
    u32s(&mut b, &[0x0900_0001, 0, 0, 0xFFFF_FFFF]);
    assert!(matches!(
        MotionTable::parse(&b),
        Err(MotionError::ImplausibleCount { what: "cycles", .. })
    ));
}

#[test]
fn trailing_bytes_past_the_align_are_an_error() {
    let mut b = table();
    b.extend_from_slice(&[0, 0, 0, 0]);
    assert!(matches!(
        MotionTable::parse(&b),
        Err(MotionError::Trailing { left: 4, .. })
    ));
}

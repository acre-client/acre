//! `CLandBlock::on_road` — `specs/world/scenery.md` §3.4.1.
//!
//! §3.4 step 5's rejection: a scene object standing on a road is dropped. The
//! test is per terrain **cell**, against a shape chosen by which of the cell's
//! four corners carry a road code.
//!
//! **§3.4.1's sixteen-case table is [DERIVED], and this module inherits that.**
//! The spec is explicit about the split: the constants (5.0, 19.0, 24.0, 48.0),
//! the corner offsets and the four-corner early-out are pinned as bytes in both
//! images; the case-by-case shape is read from the decompiled control flow of a
//! single function and **is not independently reproduced against data**. §5
//! carries "a point-in-road oracle over the retail terrain would upgrade it" as
//! an open question. So: a scenery mismatch localised to road edges is a
//! plausible spec defect here, not automatically a client bug — check this
//! table before assuming the generator is wrong.

use crate::terrain::SQUARE_LENGTH;

/// §3.4.1: the road half-width, `.rdata` in both images.
pub const ROAD_WIDTH: f32 = 5.0;
/// §3.4.1: `square_length - road_width`, the far-side threshold.
pub const ROAD_FAR: f32 = SQUARE_LENGTH - ROAD_WIDTH;

/// Is the block-local point on a road?
///
/// `roads` are the four corner road codes of the cell the point falls in, in
/// the order `(r00, r01, r10, r11)` — `terrain[i]`, `terrain[i+1]`,
/// `terrain[i+9]`, `terrain[i+10]` with `i = cx·9 + cy` (§3.4.1). Each is the
/// `terrain & 3` road field (`landblock.md` §3.3); retail's are overwhelmingly
/// 0/1, and `on_road` only tests them against zero, so the 12 corners carrying
/// 2 and the 43 carrying 3 behave exactly like 1.
///
/// `(fx, fy)` are the point's **cell-local** coordinates, `p − cell_origin`.
///
/// **Every comparison is strict** (§3.4.1): the client's `FCOM` + `TEST AH,…`
/// idioms reject the equal case on both the `< W` and the `> T` forms.
pub fn on_road(roads: [u8; 4], fx: f32, fy: f32) -> bool {
    let r = |v: u8| v & 3 != 0;
    let (r00, r01, r10, r11) = (r(roads[0]), r(roads[1]), r(roads[2]), r(roads[3]));
    const W: f32 = ROAD_WIDTH;
    const T: f32 = ROAD_FAR;
    const S: f32 = SQUARE_LENGTH;
    match (r00, r01, r10, r11) {
        (false, false, false, false) => false,
        (true, false, false, false) => fx + fy < W,
        (false, true, false, false) => S + fx - fy < W,
        (false, false, true, false) => (S - fx) + fy < W,
        (false, false, false, true) => (2.0 * S - fx) - fy < W,
        (true, true, false, false) => fx < W,
        (false, false, true, true) => fx > T,
        (true, false, true, false) => fy < W,
        (false, true, false, true) => fy > T,
        (true, false, false, true) => (fx - fy).abs() < W,
        (false, true, true, false) => (fx + fy - S).abs() < W,
        (true, true, true, false) => fx < W || fy < W,
        (true, true, false, true) => fx < W || fy > T,
        (true, false, true, true) => fx > T || fy < W,
        (false, true, true, true) => fx > T || fy > T,
        (true, true, true, true) => true,
    }
}

/// The cell a block-local point falls in, and its cell-local offset within it
/// — §3.4.1's `(cx, cy) = (floor(p.x/24), floor(p.y/24))`.
///
/// Returns `None` when the point is outside the block, which §3.4 step 4 has
/// already rejected; a caller that reaches here with one has skipped a step.
pub fn cell_of(px: f32, py: f32) -> Option<(usize, usize, f32, f32)> {
    if !(0.0..crate::terrain::BLOCK_LENGTH).contains(&px)
        || !(0.0..crate::terrain::BLOCK_LENGTH).contains(&py)
    {
        return None;
    }
    let cx = (px / SQUARE_LENGTH).floor();
    let cy = (py / SQUARE_LENGTH).floor();
    Some((
        cx as usize,
        cy as usize,
        px - cx * SQUARE_LENGTH,
        py - cy * SQUARE_LENGTH,
    ))
}

/// §3.4.1's corner indices for cell `(cx, cy)` into the 9 × 9 terrain array —
/// `i = cx·9 + cy`, then `+1`, `+9`, `+10`.
pub fn corner_indices(cx: usize, cy: usize) -> [usize; 4] {
    let i = cx * 9 + cy;
    [i, i + 1, i + 9, i + 10]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No road corner ⇒ never on a road, wherever the point is. This is the
    /// early-out, and it covers the overwhelming majority of retail cells.
    #[test]
    fn no_road_corner_is_never_on_road() {
        for &(fx, fy) in &[(0.0, 0.0), (12.0, 12.0), (23.9, 23.9), (0.0, 23.9)] {
            assert!(!on_road([0, 0, 0, 0], fx, fy));
        }
    }

    /// All four ⇒ always, wherever the point is.
    #[test]
    fn four_road_corners_is_always_on_road() {
        for &(fx, fy) in &[(0.0, 0.0), (12.0, 12.0), (23.9, 23.9)] {
            assert!(on_road([1, 1, 1, 1], fx, fy));
        }
    }

    /// §3.4.1: only `& 3 != 0` matters, so the 2 and 3 codes behave as 1.
    /// Retail has 12 corners carrying 2 and 43 carrying 3 — few, but a reader
    /// testing `== 1` would treat them as "no road" and grow trees on them.
    #[test]
    fn road_codes_two_and_three_behave_like_one() {
        for code in [1u8, 2, 3] {
            assert!(
                on_road([code, code, code, code], 12.0, 12.0),
                "code {code} did not register as road"
            );
        }
        // And the high bits of the terrain word must not leak in: the field is
        // the low two bits only.
        assert!(!on_road([0b1111_1100, 0, 0, 0], 0.0, 0.0));
    }

    /// §3.4.1: every comparison is STRICT, so a point exactly on the boundary
    /// is NOT on the road. Pinned on both forms because `<=` reads as the
    /// natural choice and would widen every road by its boundary.
    #[test]
    fn the_boundaries_are_strict_on_both_forms() {
        // `fx < W` form.
        assert!(on_road([1, 1, 0, 0], ROAD_WIDTH - 0.01, 12.0));
        assert!(!on_road([1, 1, 0, 0], ROAD_WIDTH, 12.0));
        // `fx > T` form.
        assert!(on_road([0, 0, 1, 1], ROAD_FAR + 0.01, 12.0));
        assert!(!on_road([0, 0, 1, 1], ROAD_FAR, 12.0));
        // The diagonal `|fx - fy| < W` form.
        assert!(on_road([1, 0, 0, 1], 12.0, 12.0));
        assert!(!on_road([1, 0, 0, 1], 12.0, 12.0 + ROAD_WIDTH));
    }

    /// The two constants are the spec's, and the far threshold is derived from
    /// the cell size rather than written twice.
    #[test]
    fn the_constants_are_the_specs() {
        assert_eq!(ROAD_WIDTH, 5.0);
        assert_eq!(ROAD_FAR, 19.0);
        assert_eq!(SQUARE_LENGTH, 24.0);
    }

    /// The single-corner arms are corner-local wedges: each fires at its own
    /// corner and not at the opposite one. This is the check that catches a
    /// transcription slip between the four near-identical rows — the class of
    /// error most likely in a sixteen-case table copied by hand.
    #[test]
    fn each_single_corner_arm_fires_at_its_own_corner() {
        // (r00, r01, r10, r11) with the corner each one belongs to, in
        // cell-local (fx, fy): r00 at (0,0), r01 at (0,24), r10 at (24,0),
        // r11 at (24,24).
        /// (the four corner road codes, a point at the arm's own corner, a
        /// point at the opposite one).
        type Case = ([u8; 4], (f32, f32), (f32, f32));
        let cases: [Case; 4] = [
            ([1, 0, 0, 0], (0.5, 0.5), (23.5, 23.5)),
            ([0, 1, 0, 0], (0.5, 23.5), (23.5, 0.5)),
            ([0, 0, 1, 0], (23.5, 0.5), (0.5, 23.5)),
            ([0, 0, 0, 1], (23.5, 23.5), (0.5, 0.5)),
        ];
        for (roads, near, far) in cases {
            assert!(
                on_road(roads, near.0, near.1),
                "{roads:?} did not fire at its own corner {near:?}"
            );
            assert!(
                !on_road(roads, far.0, far.1),
                "{roads:?} fired at the opposite corner {far:?}"
            );
        }
    }

    /// The two-corner EDGE arms cover their whole edge, not just a corner —
    /// which is what distinguishes them from the single-corner wedges.
    #[test]
    fn the_edge_arms_cover_the_whole_edge() {
        for fy in [0.5f32, 12.0, 23.5] {
            assert!(on_road([1, 1, 0, 0], 1.0, fy), "west edge at fy={fy}");
            assert!(
                !on_road([1, 1, 0, 0], 23.0, fy),
                "east side should be clear"
            );
        }
        for fx in [0.5f32, 12.0, 23.5] {
            assert!(on_road([1, 0, 1, 0], fx, 1.0), "south edge at fx={fx}");
            assert!(
                !on_road([1, 0, 1, 0], fx, 23.0),
                "north side should be clear"
            );
        }
    }

    /// A three-corner arm is the union of the two edges that meet there, so it
    /// covers strictly more than either edge alone.
    #[test]
    fn a_three_corner_arm_is_the_union_of_two_edges() {
        // (1,1,1,0): fx < W || fy < W.
        assert!(on_road([1, 1, 1, 0], 1.0, 20.0), "the fx < W half");
        assert!(on_road([1, 1, 1, 0], 20.0, 1.0), "the fy < W half");
        assert!(
            !on_road([1, 1, 1, 0], 20.0, 20.0),
            "the far corner is clear"
        );
    }

    /// §3.4.1's cell arithmetic and corner indices.
    #[test]
    fn cell_of_and_corner_indices_follow_the_x9_stride() {
        let (cx, cy, fx, fy) = cell_of(50.0, 30.0).expect("inside the block");
        assert_eq!((cx, cy), (2, 1));
        assert!((fx - 2.0).abs() < 1e-5 && (fy - 6.0).abs() < 1e-5);
        // cells.md §3.1's x·9 + y index, and the four corners around it.
        assert_eq!(corner_indices(2, 1), [19, 20, 28, 29]);
        assert_eq!(corner_indices(0, 0), [0, 1, 9, 10]);
        // The last cell's far corner is the last vertex of the 9x9 grid.
        assert_eq!(corner_indices(7, 7)[3], 80);
    }

    /// A point outside the block has no cell — §3.4 step 4 rejects those
    /// first, so reaching here with one means a step was skipped.
    #[test]
    fn a_point_outside_the_block_has_no_cell() {
        assert!(cell_of(-0.01, 10.0).is_none());
        assert!(cell_of(10.0, 192.0).is_none());
        assert!(cell_of(191.99, 191.99).is_some());
    }
}

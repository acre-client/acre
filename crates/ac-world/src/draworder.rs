//! The total terrain draw order (`specs/world/portals.md` §4.3.2, A·R122):
//! which landblock of the resident square draws first, and which land cell of
//! each block — the sequence §4.3.1's doorway stamp is ordered against.
//!
//! One integer spiral (§4.3.2(a)–(d)), used at both levels: blocks around the
//! viewer's slot, and cells around a reference cell inside each block — the
//! viewer's own cell for the viewer's block, and that cell CLAMPED into the
//! block by sign for every other block (§4.3.2(e), `LandDefs::get_dir`). The
//! spiral is emitted near → far; the draw is its exact reverse at both levels.
//! Nothing here is a float and nothing is a distance.
//!
//! **Not consumed yet.** Item Y2 builds the order; the per-cell interleave that
//! draws terrain, stamp, rooms, shell and objects in it is STOPPED on the land
//! cells a static's shadow parts are registered in (see the Y2 map).

/// §4.3.2(a)/(g): the eight octant maps, each the coefficients of
/// `(j, ring, 1)` for `Δx` and for `Δy`, in the order the generator walks them.
const OCTANTS: [([i32; 3], [i32; 3]); 8] = [
    ([-1, 0, 0], [0, 1, 0]),   // 0: (−j, +r)
    ([0, -1, 0], [-1, 0, 0]),  // 1: (−r, −j)
    ([1, 0, 0], [0, -1, 0]),   // 2: (+j, −r)
    ([0, 1, 0], [1, 0, 0]),    // 3: (+r, +j)
    ([1, 0, 1], [0, 1, 0]),    // 4: (+j+1, +r)
    ([0, -1, 0], [1, 0, 1]),   // 5: (−r, +j+1)
    ([-1, 0, -1], [0, -1, 0]), // 6: (−j−1, −r)
    ([0, 1, 0], [-1, 0, -1]),  // 7: (+r, −j−1)
];

/// §4.3.2(g) `emit_spiral`: the reference square first, then each Chebyshev
/// ring outward, `R = max(cx, cy, n−1−cx, n−1−cy)` inclusive; within a ring
/// j-MAJOR (all eight octants for `j = 0`, then `j = 1`, …); a square outside
/// `0..n` is skipped without stepping the cursor. **Emission order — near to
/// far.** Always exactly `n·n` distinct squares.
pub fn emit_spiral(cx: i32, cy: i32, n: i32) -> Vec<(i32, i32)> {
    let mut out = Vec::with_capacity((n * n).max(0) as usize);
    out.push((cx, cy));
    let r_max = cx.max(cy).max(n - 1 - cx).max(n - 1 - cy);
    for ring in 1..=r_max {
        for j in 0..ring {
            for (a, b) in OCTANTS {
                let x = a[0] * j + a[1] * ring + a[2] + cx;
                let y = b[0] * j + b[1] * ring + b[2] + cy;
                if x >= 0 && x < n && y >= 0 && y < n {
                    out.push((x, y));
                }
            }
        }
    }
    out
}

/// §4.3.2(d): the DRAWN order is the emitted order reversed — far first, the
/// reference square last.
fn reversed(mut v: Vec<(i32, i32)>) -> Vec<(i32, i32)> {
    v.reverse();
    v
}

/// §4.3.2(g) LEVEL 1: `block_draw_order = reverse(emit_spiral(viewer_b_xoff,
/// viewer_b_yoff, mid_width))` — slots of the resident square, far → near, the
/// viewer's own slot last. The slot need not be the centre (§4.3.2(e)).
pub fn block_draw_order(viewer_slot: (i32, i32), mid_width: i32) -> Vec<(i32, i32)> {
    reversed(emit_spiral(viewer_slot.0, viewer_slot.1, mid_width))
}

/// `LandDefs::get_dir` (§4.3.2(e)): nine constant returns chosen by the SIGNS
/// of a block's slot delta from the viewer's slot and nothing else. x is east,
/// y is north.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    InViewerBlock = 0,
    North = 1,
    South = 2,
    East = 3,
    West = 4,
    NorthWest = 5,
    SouthWest = 6,
    NorthEast = 7,
    SouthEast = 8,
}

/// `LandDefs::get_dir(slot − viewer_slot)` — §4.3.2(e)'s table, by sign.
pub fn get_dir(dx: i32, dy: i32) -> Direction {
    use Direction::*;
    match (dx.signum(), dy.signum()) {
        (0, 0) => InViewerBlock,
        (0, 1) => North,
        (0, -1) => South,
        (1, 0) => East,
        (-1, 0) => West,
        (-1, 1) => NorthWest,
        (-1, -1) => SouthWest,
        (1, 1) => NorthEast,
        _ => SouthEast, // (1, -1)
    }
}

/// `CLandBlock::calc_sq_draw_order`'s nine-arm dispatch (§4.3.2(e)): the
/// reference cell of a block with `n` cells a side, from the viewer's own cell
/// `viewer_sq` (`(lcoordX & 7, lcoordY & 7)`) reduced by the block's divisor
/// `step = 8 / n`. A CLAMP by sign, never a projection or a nearest corner.
pub fn reference_cell(dir: Direction, viewer_sq: (u8, u8), n: i32) -> (i32, i32) {
    use Direction::*;
    let step = 8 / n;
    let q = (i32::from(viewer_sq.0) / step, i32::from(viewer_sq.1) / step);
    match dir {
        InViewerBlock => (q.0, q.1),
        North => (q.0, 0),
        South => (q.0, n - 1),
        East => (0, q.1),
        West => (n - 1, q.1),
        NorthEast => (0, 0),
        NorthWest => (n - 1, 0),
        SouthEast => (0, n - 1),
        SouthWest => (n - 1, n - 1),
    }
}

/// §4.3.2(g) LEVEL 2: the cells of the block at `slot`, far → near —
/// `reverse(emit_spiral(reference_cell(get_dir(slot − viewer_slot), …)))`.
pub fn cell_draw_order(
    slot: (i32, i32),
    viewer_slot: (i32, i32),
    viewer_sq: (u8, u8),
    n: i32,
) -> Vec<(i32, i32)> {
    let (cx, cy) = reference_cell(
        get_dir(slot.0 - viewer_slot.0, slot.1 - viewer_slot.1),
        viewer_sq,
        n,
    );
    reversed(emit_spiral(cx, cy, n))
}

/// One block's cached cell order: the reference cell it was built from, and
/// the order, far → near.
type CellOrder = ((i32, i32), Vec<(i32, i32)>);

/// §4.3.2(f): neither order is rebuilt per frame. The BLOCK order is rebuilt
/// only when the viewer's cell id changes its landblock word; every block's
/// CELL order is revisited on any cell change and rebuilt only when THAT
/// block's reference cell changed (the cache is keyed on the result).
#[derive(Debug, Default)]
pub struct DrawOrder {
    viewer_cell: Option<u32>,
    mid_width: i32,
    viewer_slot: (i32, i32),
    /// Far → near slots.
    pub blocks: Vec<(i32, i32)>,
    /// Per slot (row-major `sx·mid_width + sy`).
    cells: Vec<Option<CellOrder>>,
    /// How many times each half was rebuilt — what a check of (f) reads.
    pub block_rebuilds: usize,
    pub cell_rebuilds: usize,
}

impl DrawOrder {
    /// `LScape::update_viewpoint` → `calc_draw_order`: returns immediately when
    /// the viewer's cell id is unchanged. `viewer_slot` is the viewer's slot in
    /// the resident square; `n_of(slot)` a block's cells-per-side.
    pub fn update(
        &mut self,
        viewer_cell: u32,
        viewer_slot: (i32, i32),
        mid_width: i32,
        n_of: impl Fn((i32, i32)) -> i32,
    ) {
        if self.viewer_cell == Some(viewer_cell) && self.mid_width == mid_width {
            return;
        }
        let rebuild_blocks = match self.viewer_cell {
            None => true,
            Some(old) => ((old ^ viewer_cell) & 0xFFFF_0000) != 0,
        } || self.mid_width != mid_width;
        self.viewer_cell = Some(viewer_cell);
        if rebuild_blocks {
            self.mid_width = mid_width;
            self.viewer_slot = viewer_slot;
            self.blocks = block_draw_order(viewer_slot, mid_width);
            self.cells = vec![None; (mid_width * mid_width).max(0) as usize];
            self.block_rebuilds += 1;
        }
        let low = viewer_cell & 0xFFFF;
        let viewer_sq = (
            ((low.wrapping_sub(1) >> 3) & 7) as u8,
            (low.wrapping_sub(1) & 7) as u8,
        );
        for sx in 0..mid_width {
            for sy in 0..mid_width {
                let n = n_of((sx, sy));
                let dir = get_dir(sx - self.viewer_slot.0, sy - self.viewer_slot.1);
                let r = reference_cell(dir, viewer_sq, n);
                let slot = &mut self.cells[(sx * mid_width + sy) as usize];
                if slot.as_ref().map(|(had, _)| *had) != Some(r) {
                    *slot = Some((r, reversed(emit_spiral(r.0, r.1, n))));
                    self.cell_rebuilds += 1;
                }
            }
        }
    }

    /// The cell order of the block at `slot`, far → near.
    pub fn cells_of(&self, slot: (i32, i32)) -> Option<&[(i32, i32)]> {
        self.cells
            .get((slot.0 * self.mid_width + slot.1) as usize)?
            .as_ref()
            .map(|(_, v)| v.as_slice())
    }
}

#[cfg(test)]
mod tests {
    //! REGRESSION PINS (ADR 0009 §2), item Y2 — not parity evidence. The spec's
    //! own worked example and statements, run against this generator. The
    //! spec's recipe (`re/tools/portal_clip.py` rows C.*) reads the binary.
    use super::*;

    /// §4.3.2(h): slot `(sx, sy)` holds block `0xA9+sx−1, 0xB4+sy−1`.
    fn block_of(slot: (i32, i32)) -> u16 {
        (((0xA9 + slot.0 - 1) as u16) << 8) | (0xB4 + slot.1 - 1) as u16
    }

    #[test]
    fn the_worked_example_blocks() {
        let emitted: Vec<u16> = emit_spiral(1, 1, 3).into_iter().map(block_of).collect();
        assert_eq!(
            emitted,
            vec![0xA9B4, 0xA9B5, 0xA8B4, 0xA9B3, 0xAAB4, 0xAAB5, 0xA8B5, 0xA8B3, 0xAAB3]
        );
        let drawn: Vec<u16> = block_draw_order((1, 1), 3)
            .into_iter()
            .map(block_of)
            .collect();
        assert_eq!(
            drawn,
            vec![0xAAB3, 0xA8B3, 0xA8B5, 0xAAB5, 0xAAB4, 0xA9B3, 0xA8B4, 0xA9B5, 0xA9B4]
        );
    }

    #[test]
    fn the_worked_example_viewer_block() {
        let want: [(i32, i32); 64] = [
            (0, 7),
            (0, 0),
            (0, 6),
            (0, 1),
            (0, 5),
            (0, 2),
            (0, 4),
            (0, 3),
            (1, 7),
            (1, 0),
            (2, 7),
            (1, 6),
            (1, 1),
            (3, 7),
            (1, 5),
            (7, 7),
            (1, 2),
            (4, 7),
            (1, 4),
            (6, 7),
            (1, 3),
            (5, 7),
            (2, 0),
            (2, 6),
            (7, 0),
            (2, 1),
            (3, 6),
            (3, 0),
            (2, 5),
            (7, 6),
            (6, 0),
            (2, 2),
            (4, 6),
            (4, 0),
            (2, 4),
            (6, 6),
            (5, 0),
            (2, 3),
            (5, 6),
            (7, 1),
            (3, 1),
            (3, 5),
            (7, 5),
            (7, 4),
            (6, 1),
            (3, 2),
            (4, 5),
            (7, 2),
            (4, 1),
            (3, 4),
            (6, 5),
            (7, 3),
            (5, 1),
            (3, 3),
            (5, 5),
            (6, 2),
            (4, 2),
            (4, 4),
            (6, 4),
            (6, 3),
            (5, 2),
            (4, 3),
            (5, 4),
            (5, 3),
        ];
        assert_eq!(get_dir(0, 0), Direction::InViewerBlock);
        let got = cell_draw_order((1, 1), (1, 1), (5, 3), 8);
        assert_eq!(got, want.to_vec());
        // The last entry's id: `x·8 + y + 1` → 0xA9B4002C.
        let (x, y) = got[63];
        assert_eq!(0xA9B4_0000u32 | (x * 8 + y + 1) as u32, 0xA9B4_002C);
    }

    #[test]
    fn the_worked_example_north_neighbour() {
        let want: [(i32, i32); 64] = [
            (0, 7),
            (1, 7),
            (2, 7),
            (3, 7),
            (7, 7),
            (4, 7),
            (6, 7),
            (5, 7),
            (0, 6),
            (1, 6),
            (2, 6),
            (3, 6),
            (7, 6),
            (4, 6),
            (6, 6),
            (5, 6),
            (0, 5),
            (1, 5),
            (0, 4),
            (2, 5),
            (0, 3),
            (3, 5),
            (0, 2),
            (7, 5),
            (4, 5),
            (0, 1),
            (6, 5),
            (0, 0),
            (5, 5),
            (1, 4),
            (2, 4),
            (1, 3),
            (3, 4),
            (1, 2),
            (7, 4),
            (4, 4),
            (1, 1),
            (6, 4),
            (1, 0),
            (5, 4),
            (2, 3),
            (3, 3),
            (2, 2),
            (7, 3),
            (4, 3),
            (2, 1),
            (6, 3),
            (2, 0),
            (5, 3),
            (3, 2),
            (7, 2),
            (7, 1),
            (4, 2),
            (3, 1),
            (6, 2),
            (7, 0),
            (3, 0),
            (5, 2),
            (4, 1),
            (6, 1),
            (6, 0),
            (4, 0),
            (5, 1),
            (5, 0),
        ];
        assert_eq!(block_of((1, 2)), 0xA9B5);
        assert_eq!(get_dir(0, 1), Direction::North);
        assert_eq!(reference_cell(Direction::North, (5, 3), 8), (5, 0));
        assert_eq!(cell_draw_order((1, 2), (1, 1), (5, 3), 8), want.to_vec());
    }

    /// §4.3.2(b): the spiral emits every square exactly once, for every
    /// reference square, at `n ∈ {3, 5, 8, 11}` (and the LOD sides 1, 2, 4).
    #[test]
    fn the_spiral_tiles_the_grid_from_every_reference() {
        for n in [1, 2, 3, 4, 5, 8, 11] {
            for cx in 0..n {
                for cy in 0..n {
                    let v = emit_spiral(cx, cy, n);
                    assert_eq!(v.len(), (n * n) as usize, "n {n} ref ({cx},{cy})");
                    let set: std::collections::HashSet<_> = v.iter().copied().collect();
                    assert_eq!(set.len(), v.len(), "n {n} ref ({cx},{cy}) repeats");
                }
            }
        }
    }

    /// §4.3.2(e): the nine arms, by sign alone — magnitude never enters — and
    /// `q = SqCoord / (8/n)`.
    #[test]
    fn get_dir_is_nine_arms_by_sign() {
        use Direction::*;
        for (d, want) in [
            ((0, 0), InViewerBlock),
            ((0, 3), North),
            ((0, -2), South),
            ((5, 0), East),
            ((-1, 0), West),
            ((-4, 1), NorthWest),
            ((-1, -9), SouthWest),
            ((2, 2), NorthEast),
            ((1, -1), SouthEast),
        ] {
            assert_eq!(get_dir(d.0, d.1), want, "{d:?}");
        }
        let q = (5u8, 3u8);
        assert_eq!(reference_cell(InViewerBlock, q, 4), (2, 1));
        assert_eq!(reference_cell(East, q, 8), (0, 3));
        assert_eq!(reference_cell(West, q, 8), (7, 3));
        assert_eq!(reference_cell(South, q, 8), (5, 7));
        assert_eq!(reference_cell(NorthEast, q, 8), (0, 0));
        assert_eq!(reference_cell(NorthWest, q, 8), (7, 0));
        assert_eq!(reference_cell(SouthEast, q, 8), (0, 7));
        assert_eq!(reference_cell(SouthWest, q, 8), (7, 7));
        assert_eq!(reference_cell(InViewerBlock, q, 1), (0, 0));
    }

    /// §4.3.2(f): no rebuild for the same cell; the cell orders only where a
    /// block's reference moved; the block order only on a landblock change.
    #[test]
    fn the_orders_rebuild_only_on_the_changes_that_move_them() {
        let mut o = DrawOrder::default();
        // (5,3) of 0xA9B4: low word x·8 + y + 1 = 0x2C.
        o.update(0xA9B4_002C, (1, 1), 3, |_| 8);
        assert_eq!((o.block_rebuilds, o.cell_rebuilds), (1, 9));
        o.update(0xA9B4_002C, (1, 1), 3, |_| 8);
        assert_eq!(
            (o.block_rebuilds, o.cell_rebuilds),
            (1, 9),
            "same cell: nothing"
        );
        // (5,4): y changed — the viewer block and the W/E edge blocks move
        // (they keep y); N/S and the diagonals pin y and do not.
        o.update(0xA9B4_002D, (1, 1), 3, |_| 8);
        assert_eq!((o.block_rebuilds, o.cell_rebuilds), (1, 12));
        assert_eq!(o.cells_of((1, 1)).unwrap().last(), Some(&(5, 4)));
        // A new landblock rebuilds the block order.
        o.update(0xA9B5_0029, (1, 1), 3, |_| 8);
        assert_eq!(o.block_rebuilds, 2);
    }
}

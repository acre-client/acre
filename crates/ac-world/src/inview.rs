//! **The land cell's `in_view` word** — `world/cells.md` §3.8.2 (A·R223), items
//! (c)–(j), as `LScape::draw_check_blocks` writes it on every landscape draw.
//!
//! The word is a `BoundingType` ([`Bounding`]) carried by every landblock and
//! every land cell. It is written by exactly one body, [`draw_check_blocks`],
//! once per draw of the landscape (§3.8.2(a): `LScape::draw`'s first step,
//! outdoors under the one default view, indoors-seeing-out under each view of
//! `PView::outside_view`), and it is read by `LScape::draw` (submit the block
//! at all), `RenderDeviceD3D::DrawBlock` (pass 1's `UpdateObjCell` + shadow
//! sort, pass 2's TERRAIN draw — never the object draw, whose gate
//! `alwaysDrawObjects` is an image constant 1) and
//! `CPhysicsObj::ShouldDrawParticles` (`render/particles.md` §3.4.1).
//!
//! The planes are the caller's (§3.8.2(b): the viewer block's frame, the near
//! plane first, then the view polygon's edge planes, inside positive —
//! `ac_render::convert::default_view_planes` / `region_planes`); this module
//! holds the arithmetic that runs over them: [`get_pt_limit`] (c),
//! [`corner_plane_check`] (d), [`block_plane_check`] (e), [`block_check`] (f),
//! the corner columns (g), the numbered writer (h), [`landcell_check`] (i) and
//! the z interval [`get_land_limits`] (j). Every constant is the spec's operand.

use ac_dat::{LandBlock, RegionDesc};

/// `BoundingType`: `OUTSIDE` 0, `PARTIALLY_INSIDE` 1, `ENTIRELY_INSIDE` 2.
/// The constructors' value is `OUTSIDE` (§3.8.2(k): `:= 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Bounding {
    #[default]
    Outside = 0,
    PartiallyInside = 1,
    EntirelyInside = 2,
}

/// `F_EPSILON` (§3.8.2(c)).
pub const F_EPSILON: f32 = 2.0e-4;
/// `sky_height` (§3.8.2(c)) — the region's `LandConstants::sky_height` is the
/// same 1000.0; the sentinel below is built from it.
pub const SKY_HEIGHT: f32 = 1000.0;
/// `inside_val` (`.rdata`).
pub const INSIDE_VAL: f32 = 0.0;
/// `outside_val = sky_height + 1.0`, written once by a static initialiser.
pub const OUTSIDE_VAL: f32 = SKY_HEIGHT + 1.0;
/// `block_length = square_length × 8` (§3.8.2(g)).
pub const BLOCK_LENGTH: f32 = 192.0;
/// `square_length` (§3.8.2(i)).
pub const SQUARE_LENGTH: f32 = 24.0;
/// `max_object_height` (§3.8.2(j)) — the region's `LandConstants` carries the
/// same 200.0.
pub const MAX_OBJECT_HEIGHT: f32 = 200.0;

/// One plane `(a, b, c, d)`: `a·x + b·y + c·z + d`, inside positive.
pub type Plane = [f32; 4];

/// **`Render::get_pt_limit(x, y, plane)`** (§3.8.2(c)) — one vertical column
/// against one plane. `z0 = −(a·x + b·y + d) / c` is the height at which the
/// plane crosses the column; the four sentinels and the three arms are the
/// table in (c): an up-facing plane returns a LOWER bound encoded negative, a
/// down-facing one an UPPER bound positive, a vertical one one of the two
/// sentinels by `which_side((x, y, 0), ε)`.
pub fn get_pt_limit(x: f32, y: f32, plane: &Plane) -> f32 {
    let [a, b, c, d] = *plane;
    if c > F_EPSILON {
        // Faces up: inside is above it.
        let z0 = -(a * x + b * y + d) / c;
        if z0 >= SKY_HEIGHT {
            OUTSIDE_VAL
        } else if z0 <= 0.0 {
            INSIDE_VAL
        } else {
            -z0
        }
    } else if c < -F_EPSILON {
        // Faces down: inside is below it.
        let z0 = -(a * x + b * y + d) / c;
        if z0 <= 0.0 {
            OUTSIDE_VAL
        } else if z0 >= SKY_HEIGHT {
            INSIDE_VAL
        } else {
            z0
        }
    } else {
        // Vertical: `Plane::which_side((x, y, 0), ε) == NEGATIVE`.
        if a * x + b * y + d < -F_EPSILON {
            OUTSIDE_VAL
        } else {
            INSIDE_VAL
        }
    }
}

/// **`Render::get_clip_height(x, y, out)`** (§3.8.2(c)): `bound[0]` from the
/// near plane and `bound[i]` from edge plane `i − 1`, in that order — `planes`
/// is already that list, near first.
pub fn get_clip_height(x: f32, y: f32, planes: &[Plane]) -> Vec<f32> {
    planes.iter().map(|p| get_pt_limit(x, y, p)).collect()
}

/// **`Render::corner_plane_check(limit, min_z, max_z)`** (§3.8.2(d)) — one
/// column interval `[min_z, max_z]` against one limit; the ties exactly as
/// tabled.
pub fn corner_plane_check(limit: f32, min_z: f32, max_z: f32) -> Bounding {
    if limit == OUTSIDE_VAL {
        return Bounding::Outside;
    }
    if limit == INSIDE_VAL {
        return Bounding::EntirelyInside;
    }
    if limit <= 0.0 {
        // A lower bound.
        let h = -limit;
        if h <= min_z {
            Bounding::EntirelyInside
        } else if h < max_z {
            Bounding::PartiallyInside
        } else {
            Bounding::Outside
        }
    } else {
        // An upper bound.
        let h = limit;
        if h >= max_z {
            Bounding::EntirelyInside
        } else if h > min_z {
            Bounding::PartiallyInside
        } else {
            Bounding::Outside
        }
    }
}

/// **`Render::block_plane_check(l00, l01, l10, l11, min_z, max_z)`**
/// (§3.8.2(e)) — the four corners of a square against one plane: all four
/// `OUTSIDE` → `OUTSIDE`; all four `ENTIRELY_INSIDE` → `ENTIRELY_INSIDE`;
/// anything else → `PARTIALLY_INSIDE`.
pub fn block_plane_check(limits: [f32; 4], min_z: f32, max_z: f32) -> Bounding {
    let v = limits.map(|l| corner_plane_check(l, min_z, max_z));
    if v.iter().all(|b| *b == Bounding::Outside) {
        Bounding::Outside
    } else if v.iter().all(|b| *b == Bounding::EntirelyInside) {
        Bounding::EntirelyInside
    } else {
        Bounding::PartiallyInside
    }
}

/// **`Render::block_check(c00, c01, c10, c11, max_zval, min_zval)`**
/// (§3.8.2(f)) — the four corner columns' interval lists (one limit per plane,
/// near first) against every plane: plane 0 first, an `OUTSIDE` there returns
/// before any other plane is looked at; then the rest in order, `OUTSIDE`
/// returning at once, `PARTIALLY_INSIDE` latching; `ENTIRELY_INSIDE` only when
/// every plane said so. The argument order is retail's: `max_zval` before
/// `min_zval`.
pub fn block_check(
    c00: &[f32],
    c01: &[f32],
    c10: &[f32],
    c11: &[f32],
    max_zval: f32,
    min_zval: f32,
) -> Bounding {
    let n = c00.len().min(c01.len()).min(c10.len()).min(c11.len());
    if n == 0 {
        return Bounding::Outside;
    }
    let mut partial = false;
    for i in 0..n {
        match block_plane_check([c00[i], c01[i], c10[i], c11[i]], min_zval, max_zval) {
            Bounding::Outside => return Bounding::Outside,
            Bounding::PartiallyInside => partial = true,
            Bounding::EntirelyInside => {}
        }
    }
    if partial {
        Bounding::PartiallyInside
    } else {
        Bounding::EntirelyInside
    }
}

/// **`CLandBlock::get_land_limits`** (§3.8.2(j)), run per `generate`: over the
/// block's 81 height bytes, `max_zval = Land_Height_Table[max] +
/// max_object_height` and `min_zval = Land_Height_Table[min] − 1.0`. Returns
/// `(min_zval, max_zval)`.
pub fn get_land_limits(block: &LandBlock, region: &RegionDesc) -> (f32, f32) {
    let (mut lo, mut hi) = (u8::MAX, u8::MIN);
    for &h in &block.height {
        lo = lo.min(h);
        hi = hi.max(h);
    }
    let table = &region.height_table;
    (
        table[lo as usize] - 1.0,
        table[hi as usize] + region.land_constants.max_object_height,
    )
}

/// What the writer knows about one resident slot: the block's z interval (j)
/// and its `side_cell_count` (§3.8.2(i)'s gate).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotInput {
    pub min_zval: f32,
    pub max_zval: f32,
    pub side_cell_count: u32,
}

/// **The two words, for every slot of the resident square** — what one run of
/// [`draw_check_blocks`] wrote. Slot `(sx, sy)` is row-major `sx·mid_width +
/// sy` over the square about the load point (`lscape.rs`'s slot convention:
/// block `(lbx − r + sx, lby − r + sy)`); a cell's word sits at index
/// `8·cx + cy` of its slot's 64 (§3.8.2(i): cell number `8·cx + cy + 1`), the
/// reduced grid's `(cx, cy)` for a reduced block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandView {
    /// The load point's block word (`0xXXYY`) and `mid_radius`.
    pub load: u32,
    pub radius: i32,
    /// `2·radius + 1`.
    pub mid_width: i32,
    /// `(viewer_b_xoff, viewer_b_yoff)`.
    pub viewer_slot: (i32, i32),
    /// `CLandBlock + 0xFC` per slot; `OUTSIDE` for a null slot.
    pub blocks: Vec<Bounding>,
    /// `CLandCell + 0x104` per slot per cell.
    pub cells: Vec<[Bounding; 64]>,
}

impl LandView {
    /// The slot of block word `bw` in this square, if it lies inside it.
    pub fn slot_of(&self, bw: u32) -> Option<usize> {
        let (lbx, lby) = ((self.load >> 8) as i32, (self.load & 0xFF) as i32);
        let (bx, by) = ((bw >> 8) as i32, (bw & 0xFF) as i32);
        let (sx, sy) = (bx - (lbx - self.radius), by - (lby - self.radius));
        if (0..self.mid_width).contains(&sx) && (0..self.mid_width).contains(&sy) {
            Some((sx * self.mid_width + sy) as usize)
        } else {
            None
        }
    }

    /// The block's word (`LScape::draw`'s read): `OUTSIDE` outside the square.
    pub fn block(&self, bw: u32) -> Bounding {
        self.slot_of(bw)
            .and_then(|s| self.blocks.get(s).copied())
            .unwrap_or_default()
    }

    /// The land cell's word (`CLandCell::IsInView`) for cell id
    /// `0xBXBYcccc`, `1 ≤ cccc ≤ 0x40`: `OUTSIDE` for a cell no slot holds.
    /// **Item LW1** — the cells `DrawBlock`'s first pass visits (`cells.md`
    /// §3.8.2(k) / `particles.md` §3.4.2 item 3: a land cell of a block not
    /// `Outside`, whose own word is not `Outside`), in slot order, into `out`
    /// (cleared first; the buffer is the caller's, reused across frames).
    pub fn in_view_cells(&self, out: &mut Vec<u32>) {
        out.clear();
        let (lbx, lby) = ((self.load >> 8) as i32, (self.load & 0xFF) as i32);
        for (s, b) in self.blocks.iter().enumerate() {
            if *b == Bounding::Outside {
                continue;
            }
            let Some(cells) = self.cells.get(s) else {
                continue;
            };
            let (sx, sy) = (s as i32 / self.mid_width, s as i32 % self.mid_width);
            let (bx, by) = (lbx - self.radius + sx, lby - self.radius + sy);
            if !(0..=254).contains(&bx) || !(0..=254).contains(&by) {
                continue;
            }
            let bw = ((bx as u32) << 8) | by as u32;
            for (k, w) in cells.iter().enumerate() {
                if *w != Bounding::Outside {
                    out.push((bw << 16) | (k as u32 + 1));
                }
            }
        }
    }

    pub fn cell(&self, id: u32) -> Bounding {
        let low = id & 0xFFFF;
        if !(1..=0x40).contains(&low) {
            return Bounding::Outside;
        }
        self.slot_of(id >> 16)
            .and_then(|s| self.cells.get(s))
            .map(|c| c[(low - 1) as usize])
            .unwrap_or_default()
    }

    /// How many blocks / cells hold each verdict — `(outside, partially,
    /// entirely)`, blocks then cells over the resident (non-null) slots.
    pub fn census(&self, slots: &[Option<SlotInput>]) -> ([usize; 3], [usize; 3]) {
        let mut b = [0usize; 3];
        let mut c = [0usize; 3];
        for (i, s) in slots.iter().enumerate() {
            let Some(s) = s else { continue };
            b[self.blocks[i] as usize] += 1;
            let n = s.side_cell_count as usize;
            for cx in 0..n {
                for cy in 0..n {
                    c[self.cells[i][8 * cx + cy] as usize] += 1;
                }
            }
        }
        (b, c)
    }
}

/// **`LScape::landcell_check(block)`** (§3.8.2(i)), three arms: a reduced
/// block (`scc ≠ 8`) — every lcell `PARTIALLY_INSIDE`, no test; a full-detail
/// block `ENTIRELY_INSIDE` — every lcell `ENTIRELY_INSIDE`, no test; a
/// full-detail block `PARTIALLY_INSIDE` — the 9 × 9 corner-column grid at
/// `origin + (cx·24, cy·24)` (two rolling rows), and for each cell **whose
/// word is still `OUTSIDE`** `block_check` over its four corner columns with
/// the BLOCK's z interval. `origin` is the slot's block-frame origin in the
/// viewer block's frame.
pub fn landcell_check(
    block_word: Bounding,
    slot: &SlotInput,
    origin: (f32, f32),
    planes: &[Plane],
    cells: &mut [Bounding; 64],
) {
    let n = slot.side_cell_count as usize;
    if slot.side_cell_count != 8 {
        for cx in 0..n {
            for cy in 0..n {
                cells[8 * cx + cy] = Bounding::PartiallyInside;
            }
        }
        return;
    }
    if block_word == Bounding::EntirelyInside {
        for c in cells.iter_mut() {
            *c = Bounding::EntirelyInside;
        }
        return;
    }
    // The corner rows: row `cx` holds the 9 columns at x = origin.x + cx·24.
    let row = |cx: usize| -> Vec<Vec<f32>> {
        let x = origin.0 + cx as f32 * SQUARE_LENGTH;
        (0..=8)
            .map(|cy| get_clip_height(x, origin.1 + cy as f32 * SQUARE_LENGTH, planes))
            .collect()
    };
    let mut prev = row(0);
    for cx in 0..8 {
        let next = row(cx + 1);
        for cy in 0..8 {
            let i = 8 * cx + cy;
            if cells[i] != Bounding::Outside {
                continue;
            }
            cells[i] = block_check(
                &prev[cy],
                &prev[cy + 1],
                &next[cy],
                &next[cy + 1],
                slot.max_zval,
                slot.min_zval,
            );
        }
        prev = next;
    }
}

/// **`LScape::draw_check_blocks`** (§3.8.2(h)), numbered:
///
/// 1. every slot's word and every one of its cells' words `:= OUTSIDE`;
/// 2. the view count is `views.len()` (`PortalList->view_count`);
/// 3. per view, its planes are installed (`Render::set_view`);
/// 4. the corner row for `i = 0` over `j = 0..=mid_width`, then for each
///    `i = 0..mid_width − 1` the row for `i + 1`, and for each `j` with a
///    non-null slot `r = block_check(corners, max_zval, min_zval)`; **if `r ≠
///    OUTSIDE`: the word `:= r` (a later view overwrites an earlier one) and
///    `landcell_check(block)`**. An `OUTSIDE` block keeps whatever an earlier
///    view gave it;
/// 5. the walk is in slot order; the draw order is applied afterwards by
///    `LScape::draw`.
///
/// The corner columns (g): slot `(i, j)`'s are `x ∈ {(i − xoff)·192, (i + 1 −
/// xoff)·192}`, `y ∈ {(j − yoff)·192, (j + 1 − yoff)·192}`, the four arguments
/// `(x, y)`, `(x, y + 192)`, `(x + 192, y)`, `(x + 192, y + 192)`.
///
/// `views` is `PortalList`: each view's planes, the near plane first
/// (§3.8.2(b)); `slots` is row-major over the square, `None` for a null slot.
/// With no view the writer clears every word and tests nothing — the caller
/// decides whether the landscape draws at all (`portals.md` §4.3 (c)).
pub fn draw_check_blocks(
    views: &[Vec<Plane>],
    load: u32,
    radius: i32,
    viewer_slot: (i32, i32),
    slots: &[Option<SlotInput>],
) -> LandView {
    let mid = 2 * radius + 1;
    debug_assert_eq!(slots.len(), (mid * mid) as usize);
    let mut out = LandView {
        load,
        radius,
        mid_width: mid,
        viewer_slot,
        blocks: vec![Bounding::Outside; slots.len()],
        cells: vec![[Bounding::Outside; 64]; slots.len()],
    };
    let (xoff, yoff) = viewer_slot;
    let column_x = |i: i32| (i - xoff) as f32 * BLOCK_LENGTH;
    let column_y = |j: i32| (j - yoff) as f32 * BLOCK_LENGTH;
    for planes in views {
        // The `mid_width + 1` corner columns of one row `i`.
        let row = |i: i32| -> Vec<Vec<f32>> {
            (0..=mid)
                .map(|j| get_clip_height(column_x(i), column_y(j), planes))
                .collect()
        };
        let mut prev = row(0);
        for i in 0..mid {
            let next = row(i + 1);
            for j in 0..mid {
                let s = (i * mid + j) as usize;
                let Some(slot) = slots[s].as_ref() else {
                    continue;
                };
                let ju = j as usize;
                let r = block_check(
                    &prev[ju],
                    &prev[ju + 1],
                    &next[ju],
                    &next[ju + 1],
                    slot.max_zval,
                    slot.min_zval,
                );
                if r != Bounding::Outside {
                    out.blocks[s] = r;
                    landcell_check(
                        r,
                        slot,
                        (column_x(i), column_y(j)),
                        planes,
                        &mut out.cells[s],
                    );
                }
            }
            prev = next;
        }
    }
    out
}

//! `Position` — an objcell id plus a block-relative [`Frame`], and the cell↔origin
//! algebra around it. Implemented from `specs/physics/frame.md` §3.6.
//!
//! **The ownership law (§3.6, a finding — not an assumption): the wire `objcell_id` is
//! authoritative.** Origins are block-relative and are *not* clamped to their cell or
//! even their block: in the 2017 captures 27 moving objects' origins spill up to
//! 0.12 m past a boundary, and 33 building-owned statics carry a cell squares away
//! from the origin's. A receiver must therefore trust the id it was sent and never
//! recompute it — which is why [`Position::adjust_to_outside`] is offered as an
//! explicit local-simulation step and is never applied on decode.
//!
//! The client's *own* motion is the other side of that law: every one of the 15,873
//! client-authored outbound positions in the captures reproduces its id exactly from
//! its origin through this algebra, because the real client computed it here.

use glam::Vec3;

use crate::frame::{heading_of_xy, Frame, F_EPSILON};
use crate::LandcellId;

/// `LandDefs::square_length` — the side of one land cell, metres (§3.6; certified in
/// `world/cells.md` §3.1).
pub const SQUARE_LENGTH: f32 = 24.0;
/// `LandDefs::block_length` — the side of one landblock: 8 squares.
pub const BLOCK_LENGTH: f32 = 192.0;
/// Squares per landblock edge.
pub const SQUARES_PER_BLOCK: u32 = 8;
/// The largest valid land square coordinate (`LandDefs::in_bounds`): 255 blocks × 8.
pub const MAX_LCOORD: u32 = 0x7F7;

/// `LandDefs::inbound_valid_cellid` (§3.6): which low words name a real cell.
pub fn inbound_valid_cellid(id: u32) -> bool {
    matches!(id & 0xFFFF, 0x0001..=0x0040 | 0x0100..=0xFFFD | 0xFFFF)
}

/// True for the outdoor cell range `0x0001–0x0040` — the only ids the origin algebra
/// below applies to (indoor EnvCells are owned by BSP insertion, `collision.md` §3.8).
pub fn is_outdoor_cell(id: u32) -> bool {
    matches!(id & 0xFFFF, 0x0001..=0x0040)
}

/// `LandDefs::blockid_to_lcoord` (§3.6): the block's own square origin.
pub fn blockid_to_lcoord(id: u32) -> (u32, u32) {
    (
        ((id >> 24) & 0xFF) * SQUARES_PER_BLOCK,
        ((id >> 16) & 0xFF) * SQUARES_PER_BLOCK,
    )
}

/// `LandDefs::gid_to_lcoord` (§3.6): global square coords of an **outdoor** cell id.
/// Cells number the block's 8×8 grid x-major: `cell = cx·8 + cy + 1`.
pub fn gid_to_lcoord(id: u32) -> Option<(u32, u32)> {
    if !is_outdoor_cell(id) {
        return None;
    }
    let idx = (id & 0xFFFF) - 1;
    let (bx, by) = blockid_to_lcoord(id);
    Some((bx + idx / SQUARES_PER_BLOCK, by + idx % SQUARES_PER_BLOCK))
}

/// `LandDefs::lcoord_to_gid` (§3.6). `None` when the coordinates leave the world.
pub fn lcoord_to_gid(lx: u32, ly: u32) -> Option<u32> {
    if lx > MAX_LCOORD || ly > MAX_LCOORD {
        return None;
    }
    let (bx, cx) = (lx / SQUARES_PER_BLOCK, lx % SQUARES_PER_BLOCK);
    let (by, cy) = (ly / SQUARES_PER_BLOCK, ly % SQUARES_PER_BLOCK);
    Some((bx << 24) | (by << 16) | (cx * SQUARES_PER_BLOCK + cy + 1))
}

/// `LandDefs::get_block_offset(from, to)` (§3.6; `render/camera.md` §3.13.2): the
/// offset of `to`'s block origin relative to `from`'s. **Zero within one block** — two
/// `Position`s in one landblock are related by NO offset, and that zero arm is not an
/// optimisation (§3.13.2 point 2). An id of 0 contributes (0, 0).
///
/// §3.13.2 point 1: the subtract happens **in integers**, on global cell indices
/// (`block · 8`), before any float exists; then one lift and one multiply by
/// `square_length` (24.0) per axis, so a delta of `k` blocks is exactly `k · 192`.
pub fn get_block_offset(from_id: u32, to_id: u32) -> Vec3 {
    if from_id >> 16 == to_id >> 16 {
        return Vec3::ZERO;
    }
    // `physics/frame.md` §3.6 / `render/camera.md` §3.13.2 (A·R305), the arms in order: the
    // same high word → zero (so two zero ids, and 0 against landblock `0x0000`); otherwise
    // per id the corner pair `cx(id) = (id >> 0x15) & 0x7F8`, `cy(id) = ((id >> 0x10) & 0xFF)
    // << 3` — a FROM id of 0 gives (0, 0) through that same pair.
    let cx = |id: u32| ((id >> 0x15) & 0x7F8) as i32;
    let cy = |id: u32| (((id >> 0x10) & 0xFF) << 3) as i32;
    // **The zero-id arm** (`render/pipeline.md` §3.10.6.1(g.1) item 5, A·R304): a `to` id of
    // 0 (with a different high word) takes the `from` id RAW, as an int32, for both of its
    // coordinates — not landblock (0, 0). A world-entry sky card (id 0) seen from
    // `0xA360000E` lands at (−3.7296e10, −3.7296e10) m.
    let (tx, ty) = if to_id == 0 {
        (from_id as i32, from_id as i32)
    } else {
        (cx(to_id), cy(to_id))
    };
    let dx = tx.wrapping_sub(cx(from_id));
    let dy = ty.wrapping_sub(cy(from_id));
    // Item SC2 — `physics/frame.md` §3.6 (A·R305): each `FILD`ed int32 is `FMUL`ed by
    // `square_length` and `FSTP`ed to binary32 — the int32·24 product is exact before the
    // ONE rounding (f64 holds it exactly). Rounding `dx` to f32 first was a second rounding:
    // Yaraq's zero-id y came out 50,488,918,016 instead of 50,488,913,920.
    let side = |d: i32| (f64::from(d) * f64::from(SQUARE_LENGTH)) as f32;
    Vec3::new(side(dx), side(dy), 0.0)
}

/// `{u32 objcell_id, Frame}` — the 32-byte wire position of
/// `net/messages-outbound.md` §3.3 (§3.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub objcell: LandcellId,
    pub frame: Frame,
}

impl Position {
    pub fn new(objcell: LandcellId, frame: Frame) -> Position {
        Position { objcell, frame }
    }

    pub fn origin(&self) -> Vec3 {
        self.frame.origin
    }

    /// `Position::get_offset(other)` (§3.6): the AC-world vector from here to `other`,
    /// crossing landblocks correctly.
    pub fn get_offset(&self, other: &Position) -> Vec3 {
        get_block_offset(self.objcell.raw(), other.objcell.raw()) + other.frame.origin
            - self.frame.origin
    }

    /// `Position::distance` (§3.6).
    pub fn distance(&self, other: &Position) -> f32 {
        self.get_offset(other).length()
    }

    /// `Position::cylinder_distance(r1, h1, P1, r2, h2, P2)` (`physics/movement.md` §3.8.2
    /// (b)), with `self` = `P1` (the mover) and `other` = `P2`: the gap between two upright
    /// cylinders, each based at its own origin z and `h` tall.
    ///
    /// `d = f32(|v| − (r1 + r2))` with `v = P1.get_offset(P2)` 3-D (so `dz` counts in the
    /// radial term); `g` = the HIGHER origin's z − (the LOWER origin's z + the LOWER one's
    /// height), the two z's being each position's own frame-origin z (no block offset);
    /// equality takes the first arm (`z1 == z2` → `z1` is the lower). `g ≤ 0` (the heights
    /// overlap): `d` if `d > 0`, else `−√(d² + g²)`; `g > 0`: `√(d² + g²)` if `d > 0`, else
    /// `g`. Only `d` is rounded to f32 before the combination; `g` is not.
    pub fn cylinder_distance(&self, r1: f32, h1: f32, other: &Position, r2: f32, h2: f32) -> f64 {
        let v = self.get_offset(other);
        let len = (f64::from(v.x).powi(2) + f64::from(v.y).powi(2) + f64::from(v.z).powi(2)).sqrt();
        let d = f64::from((len - f64::from(r1 + r2)) as f32);
        let (z1, z2) = (
            f64::from(self.frame.origin.z),
            f64::from(other.frame.origin.z),
        );
        let g = if z1 <= z2 {
            z2 - (z1 + f64::from(h1))
        } else {
            z1 - (z2 + f64::from(h2))
        };
        if g <= 0.0 {
            if d > 0.0 {
                d
            } else {
                -(d * d + g * g).sqrt()
            }
        } else if d > 0.0 {
            (d * d + g * g).sqrt()
        } else {
            g
        }
    }

    /// `Position::heading(other)` (§3.6): the compass bearing from here to `other`.
    pub fn heading(&self, other: &Position) -> f32 {
        let d = self.get_offset(other);
        heading_of_xy(d.x, d.y)
    }

    /// `Position::localtoglobal` (§3.6): `other`'s origin expressed in this position's
    /// block frame — `render/camera.md` §3.13.2's `off`, formed delta-then-add: the
    /// exact block delta, then ONE add per component against the other's block-local
    /// origin. Never the absolute and a subtract (§3.13.2 point 5).
    pub fn localtoglobal(&self, other: &Position) -> Vec3 {
        get_block_offset(self.objcell.raw(), other.objcell.raw()) + other.frame.origin
    }

    /// `Position::localtoglobal(vec)` — a point given in this position's LOCAL frame,
    /// expressed in this position's block (`render/camera.md` §3.13.1 item 5).
    pub fn localtoglobal_vec(&self, local: Vec3) -> Vec3 {
        self.frame.local_to_global_vec(local) + self.frame.origin
    }

    /// `Position::localtolocal(other, point)` (`render/camera.md` §3.13.1 item 18): a
    /// point given in `other`'s block, taken into THIS position's local frame. One
    /// `get_block_offset` — the point is first expressed in this block, then
    /// `globaltolocal` through this frame.
    pub fn localtolocal(&self, other_cell: u32, point: Vec3) -> Vec3 {
        let here = get_block_offset(self.objcell.raw(), other_cell) + point;
        self.frame.global_to_local_vec(here - self.frame.origin)
    }

    /// `Position::get_outside_cell_id` (§3.6) — the non-mutating query form of
    /// [`Position::adjust_to_outside`]. `None` when the result leaves the world.
    pub fn outside_cell_id(&self) -> Option<u32> {
        let (bx, by) = blockid_to_lcoord(self.objcell.raw());
        let x = snap(self.frame.origin.x);
        let y = snap(self.frame.origin.y);
        let lx = offset_lcoord(bx, x)?;
        let ly = offset_lcoord(by, y)?;
        lcoord_to_gid(lx, ly)
    }

    /// `Position::adjust_to_outside` → `LandDefs::adjust_to_outside` (§3.6):
    /// renormalize an outdoor position after its origin moved — recompute the cell id
    /// from the origin, then wrap the origin back into `[0, 192)`.
    ///
    /// This is the **local simulation** step: it is what makes a client-authored
    /// position's `objcell_id` reproduce, and it is never applied to a received one
    /// (the ownership law above). Returns `false` and leaves the position untouched
    /// when the result is out of range — retail zeroes the id there, which is a
    /// failure, not a pose.
    pub fn adjust_to_outside(&mut self) -> bool {
        let Some(id) = self.outside_cell_id() else {
            return false;
        };
        let x = snap(self.frame.origin.x);
        let y = snap(self.frame.origin.y);
        self.objcell = LandcellId(id);
        self.frame.origin.x = wrap_into_block(x);
        self.frame.origin.y = wrap_into_block(y);
        true
    }

    /// `Position::Pack` (§3.6): `{u32 objcell_id}` + `Frame::Pack` = 32 bytes.
    pub fn pack(&self) -> (u32, [f32; 7]) {
        (self.objcell.raw(), self.frame.pack())
    }

    /// `Position::UnPack` (§3.6) — inherits `Frame::UnPack`'s unit-quaternion gate.
    pub fn unpack(objcell: u32, frame: [f32; 7]) -> Option<Position> {
        Frame::unpack(frame).map(|frame| Position {
            objcell: LandcellId(objcell),
            frame,
        })
    }
}

/// `|v| < F_EPSILON → 0` (§3.6's first step).
fn snap(v: f32) -> f32 {
    if v.abs() < F_EPSILON {
        0.0
    } else {
        v
    }
}

/// `l += floor(origin / 24)`, guarded against a coordinate that has left the world.
fn offset_lcoord(base: u32, coord: f32) -> Option<u32> {
    let steps = (coord / SQUARE_LENGTH).floor();
    if !steps.is_finite() {
        return None;
    }
    let l = base as f32 + steps;
    if !(0.0..=(MAX_LCOORD as f32)).contains(&l) {
        return None;
    }
    Some(l as u32)
}

/// `origin −= floor(origin / 192) · 192` (§3.6's last step).
fn wrap_into_block(v: f32) -> f32 {
    v - (v / BLOCK_LENGTH).floor() * BLOCK_LENGTH
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::quat_for_heading;

    fn pos(id: u32, x: f32, y: f32, z: f32) -> Position {
        Position::new(
            LandcellId(id),
            Frame::new(Vec3::new(x, y, z), quat_for_heading(0.0)).unwrap(),
        )
    }

    #[test]
    fn cell_ids_number_the_block_x_major() {
        // cell = cx·8 + cy + 1 (§3.6).
        assert_eq!(gid_to_lcoord(0x0102_0001), Some((8, 16)));
        assert_eq!(gid_to_lcoord(0x0102_0009), Some((9, 16))); // cx=1, cy=0
        assert_eq!(gid_to_lcoord(0x0102_0002), Some((8, 17))); // cx=0, cy=1
        assert_eq!(gid_to_lcoord(0x0102_0040), Some((15, 23))); // cx=cy=7
        assert_eq!(lcoord_to_gid(15, 23), Some(0x0102_0040));
    }

    #[test]
    fn lcoord_round_trips_over_every_cell_of_a_block() {
        for cell in 1..=0x40u32 {
            let id = 0xA9B4_0000 | cell;
            let (lx, ly) = gid_to_lcoord(id).unwrap();
            assert_eq!(lcoord_to_gid(lx, ly), Some(id));
        }
    }

    #[test]
    fn valid_cell_ranges_match_the_spec() {
        assert!(!inbound_valid_cellid(0x0000_0000));
        assert!(inbound_valid_cellid(0x0000_0001));
        assert!(inbound_valid_cellid(0x0000_0040));
        assert!(!inbound_valid_cellid(0x0000_0041));
        assert!(!inbound_valid_cellid(0x0000_00FF));
        assert!(inbound_valid_cellid(0x0000_0100));
        assert!(inbound_valid_cellid(0x0000_FFFD));
        assert!(!inbound_valid_cellid(0x0000_FFFE));
        assert!(inbound_valid_cellid(0x0000_FFFF));
    }

    #[test]
    fn block_offset_is_zero_inside_one_block_and_24_m_per_square_across() {
        assert_eq!(get_block_offset(0x0102_0001, 0x0102_0040), Vec3::ZERO);
        // One block east = 8 squares × 24 m = 192 m.
        assert_eq!(
            get_block_offset(0x0102_0001, 0x0202_0001),
            Vec3::new(192.0, 0.0, 0.0)
        );
        assert_eq!(
            get_block_offset(0x0202_0001, 0x0102_0001),
            Vec3::new(-192.0, 0.0, 0.0)
        );
    }

    #[test]
    fn get_offset_crosses_the_block_seam() {
        let a = pos(0x0102_0040, 190.0, 10.0, 0.0);
        let b = pos(0x0202_0001, 2.0, 10.0, 0.0);
        let d = a.get_offset(&b);
        assert!((d.x - 4.0).abs() < 1e-4, "{d:?}");
        assert!(d.y.abs() < 1e-4 && d.z.abs() < 1e-4, "{d:?}");
        assert!((a.distance(&b) - 4.0).abs() < 1e-4);
        // Due east.
        assert!((a.heading(&b) - 90.0).abs() < 1e-3, "{}", a.heading(&b));
    }

    #[test]
    fn adjust_to_outside_recomputes_the_cell_within_a_block() {
        // Origin (100, 50) → cx = 4, cy = 2 → cell = 4·8+2+1 = 0x23.
        let mut p = pos(0x0102_0001, 100.0, 50.0, 1.0);
        assert!(p.adjust_to_outside());
        assert_eq!(p.objcell.raw(), 0x0102_0023);
        assert_eq!(p.origin().x, 100.0);
    }

    #[test]
    fn adjust_to_outside_walks_into_the_next_block_and_wraps_the_origin() {
        let mut p = pos(0x0102_0040, 193.0, 5.0, 0.0);
        assert!(p.adjust_to_outside());
        assert_eq!(p.objcell.raw() >> 16, 0x0202);
        assert!((p.origin().x - 1.0).abs() < 1e-4, "{:?}", p.origin());
        // Negative overshoot goes the other way.
        let mut p = pos(0x0202_0001, -1.0, 5.0, 0.0);
        assert!(p.adjust_to_outside());
        assert_eq!(p.objcell.raw() >> 16, 0x0102);
        assert!((p.origin().x - 191.0).abs() < 1e-4, "{:?}", p.origin());
    }

    #[test]
    fn adjust_to_outside_fails_rather_than_inventing_a_cell_off_the_world() {
        let mut p = pos(0x0000_0001, -10.0, 5.0, 0.0);
        let before = p;
        assert!(!p.adjust_to_outside());
        assert_eq!(p, before, "a failed adjust must not mutate the position");
    }

    #[test]
    fn epsilon_origins_snap_to_zero_before_the_cell_is_computed() {
        // −0.0001 would floor to square −1 without the snap (§3.6 step 1).
        let mut p = pos(0x0102_0001, -0.0001, 0.0, 0.0);
        assert!(p.adjust_to_outside());
        assert_eq!(p.objcell.raw(), 0x0102_0001);
        assert_eq!(p.origin().x, 0.0);
    }
}

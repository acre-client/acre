//! **`find_bbox_cell_list` — a BSP object's registration across its cells** —
//! `physics/collision.md` §3.8.1(a), (c), (d), (d′), (e), with `physics/bsp.md`
//! §3.3.2's two classifiers (A·R128, A·R492; client items DD4, DOOR1).
//!
//! ONE body for both of §3.8.1(a)'s entry points — `calc_cross_cells_static` at
//! a cell's `init_static_objects` (a cell static) and `calc_cross_cells` on a
//! dynamic whose state carries `HAS_PHYSICS_BSP_PS` (a door, §3.13; (b) row 1).
//! The CELLARRAY is seeded with the object's own cell and grows by a worklist
//! whose bound is re-read at the bottom (§3.8.1(c)); each resident entry's
//! PART-taking `find_transit_cells` (vslot +0x7C) is handed the object's whole
//! part array:
//!
//! * a LAND cell, (d): `add_all_outside_cells(parts)` — (e)'s rectangle, under the
//!   array's `+0x00` latch, so computed once per registration — then
//!   `CSortCell::find_transit_cells` → the building's `CBldPortal`s, each
//!   interior cell offered through `check_building_transit` (the box arm of (d)):
//!   per part, the sphere one-sided against the interior cell's own portal plane
//!   (the MIRROR of (d′) point 1), the re-fitted box kept on `CROSSING` or the
//!   portal's own side, `box_intersects_cell` against the interior cell's BSP,
//!   then `add_cell` + that cell's own `+0x7C` at once, and return;
//! * an ENV cell, (d′): per (portal, part) the three gates —
//!   1. the part's physics sphere (else its drawing sphere; neither → the part is
//!      skipped), centre carried into THIS cell's frame, ONE-SIDED against the
//!      portal plane by `portal_side` with `t = F_EPSILON + r`;
//!   2. the part's all-vertex box re-fitted into this cell's frame
//!      (`BBox::LocalToLocal`, eight corners) and classified by
//!      `Plane::intersect_box` — a result EQUAL to `portal_side` skips to the next
//!      part ("a box lying wholly on the portal's own side has not crossed; a box
//!      on the far side, or one touching the plane within `F_EPSILON`, has");
//!   3. a `0xFFFFFFFF` neighbour sets a FUNCTION-LOCAL flag; a non-resident one is
//!      added by id; a resident one takes the box re-fitted a SECOND time, into
//!      the neighbour's frame, through `CCellStruct::box_intersects_cell` —
//!      non-zero adds it. Every one of those three outcomes ends the part loop for
//!      this portal; a skip from 1 or 2, or a `box_intersects_cell` of 0, only
//!      advances to the next part. After the portal loop, iff the flag is set, ONE
//!      `add_all_outside_cells(parts)` — (e)'s rectangle, under the same latch.
//!
//! `CELLARRAY::add_cell` dedupes by id. The rectangle's land cells are entries
//! like any other: the worklist visits them and their (d) offers their
//! buildings' interiors — the "(d′) consequence": a door whose own cell is an
//! interior cell ends up in that cell, the interiors it reaches AND the land
//! cells, so a land cell's object pass can draw a part the doorway cell's view
//! rejected.
//!
//! **No scale enters the walk** (§3.8.1(e) A·R129 / A·R415): the box and the
//! sphere are the GfxObj's own, unscaled; the part frame is `CPhysicsPart::pos`,
//! the SCALED composition (`DrawablePart::reg_frame`).
//!
//! **Every store is `f32`, in retail's association** — the second hop of the
//! worked example (§3.8.1(d′): the tavern's down-flight stair, Setup
//! `0x020001B4`) is decided by 1.6 µm inside `F_EPSILON`, and a `double` chain
//! loses it. `glam::Vec3` is three `f32`s; the plane distance is written as
//! `((z·n.z + y·n.y) + x·n.x) + d`, the one expression `which_side` and
//! `intersect_box`'s inlined first corner share (bsp.md §3.3.2).

use ac_types::frame::Frame;
use ac_types::position::{get_block_offset, is_outdoor_cell};
use ac_world::block::DrawablePart;
use glam::Vec3;

use super::{bsp, EnvCell, Landscape, F_EPSILON};

/// `Sidedness` — `Plane::which_side`'s three answers and `intersect_box`'s
/// fourth (bsp.md §3.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sidedness {
    Positive,
    Negative,
    InPlane,
    Crossing,
}

/// One part as the registration reads it (`collision.md` §3.8.1(e) "no scale
/// enters this arm", A·R415): the part's own `Position` — `CPhysicsPart::pos`,
/// the SCALED composition of the placement with the Setup's part frame,
/// block-local to the object's cell — its GfxObj's all-vertex box in mesh space
/// (`CPhysicsPart::GetBoundingBox`, a pointer into the shared record: UNSCALED),
/// and the sphere point 1 tests — the GfxObj's physics sphere, else its drawing
/// sphere (both unscaled), else `None` (the part is skipped).
#[derive(Debug, Clone)]
pub struct PartBox {
    pub frame: Frame,
    pub min: Vec3,
    pub max: Vec3,
    pub sphere: Option<(Vec3, f32)>,
}

impl From<&DrawablePart> for PartBox {
    /// The registration's view of a drawn part: `reg_frame` (`part->pos`, the
    /// scaled composition — item ST3), the record's `gfx_bound_box`, and its
    /// physics (else drawing) sphere. `DrawablePart::scale` is never read here.
    fn from(p: &DrawablePart) -> PartBox {
        let [w, x, y, z] = p.reg_frame.quat;
        let origin = Vec3::from(p.reg_frame.origin);
        let frame = Frame::new(origin, ac_types::frame::Quat { w, x, y, z })
            .unwrap_or_else(|| Frame::from_origin(origin));
        PartBox {
            frame,
            min: Vec3::from(p.bbox.0),
            max: Vec3::from(p.bbox.1),
            sphere: p
                .physics_sphere
                .or(p.drawing_sphere)
                .map(|(c, r)| (Vec3::from(c), r)),
        }
    }
}

/// The plane distance in retail's association, `f32` throughout.
#[inline]
fn plane_d(n: Vec3, d: f32, p: Vec3) -> f32 {
    ((p.z * n.z + p.y * n.y) + p.x * n.x) + d
}

/// `Plane::which_side(p, eps)` (bsp.md §3.3.2): `POSITIVE` iff `d > eps`,
/// `NEGATIVE` iff `d < −eps`, else `IN_PLANE` — the band closed on both ends.
pub fn which_side(n: Vec3, d: f32, p: Vec3, eps: f32) -> Sidedness {
    let v = plane_d(n, d, p);
    if v > eps {
        Sidedness::Positive
    } else if v < -eps {
        Sidedness::Negative
    } else {
        Sidedness::InPlane
    }
}

/// `Plane::intersect_box(b)` (bsp.md §3.3.2): `b.min` classified inline with
/// bare `F_EPSILON` (`IN_PLANE` → `CROSSING` at once), then the seven other
/// corners in the stated order, `CROSSING` on the first that disagrees, else
/// the common answer. Returns `{POSITIVE, NEGATIVE, CROSSING}`, never `IN_PLANE`.
pub fn intersect_box(n: Vec3, d: f32, min: Vec3, max: Vec3) -> Sidedness {
    let s = which_side(n, d, min, F_EPSILON);
    if s == Sidedness::InPlane {
        return Sidedness::Crossing;
    }
    for c in box_corners(min, max) {
        if which_side(n, d, c, F_EPSILON) != s {
            return Sidedness::Crossing;
        }
    }
    s
}

/// The seven corners after `min`, in `intersect_box`'s own order.
fn box_corners(min: Vec3, max: Vec3) -> [Vec3; 7] {
    [
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    ]
}

/// `BBox::LocalToLocal(box, part->pos, cell->pos)` (§3.8.1(d′) point 2): all
/// EIGHT corners of the part's scaled box through `Position::localtolocal` —
/// the part's frame out, the block delta, the destination frame in — the first
/// seeding `min = max`, the other seven through `BBox::AdjustBBox`; an
/// axis-aligned box re-fitted in the destination frame. `delta` is the block
/// offset that expresses a point of the part's block in the destination's.
pub fn refit_box(part: &PartBox, dst: &Frame, delta: Vec3) -> (Vec3, Vec3) {
    let lo = part.min;
    let hi = part.max;
    let carry = |c: Vec3| -> Vec3 {
        let w = part.frame.local_to_global_vec(c) + part.frame.origin + delta;
        dst.global_to_local_vec(w - dst.origin)
    };
    let first = carry(lo);
    let (mut min, mut max) = (first, first);
    for c in box_corners(lo, hi) {
        let p = carry(c);
        min = min.min(p);
        max = max.max(p);
    }
    (min, max)
}

/// What one (portal, part) decision was — the trace the worked example is
/// checked against.
#[derive(Debug, Clone)]
pub struct Hop {
    /// The cell whose portal was tested — for a (d′) hop the env cell; for the
    /// building arm of (d) the LAND cell whose building offered the interior.
    pub from: u32,
    /// The portal's index in the tested cell's list ((d): the INTERIOR cell's
    /// `portal_idx`), and the cell it leads to.
    pub portal: usize,
    pub other: u32,
    /// The part (index into the part array) that reached point 3.
    pub part: usize,
    /// `intersect_box`'s answer for that part.
    pub sidedness: Sidedness,
    /// The span of the eight corners' plane distances, in the source cell's frame.
    pub d_min: f32,
    pub d_max: f32,
    /// Point 3's outcome: the neighbour added (`Some(true)`), refused by its cell
    /// BSP (`Some(false)`), or not resident / outside (`None`).
    pub added: Option<bool>,
}

/// `CPhysicsObj::find_bbox_cell_list` (§3.8.1(c)) for one object standing in
/// `home` — the one body behind `calc_cross_cells_static` (a cell static) and a
/// `HAS_PHYSICS_BSP_PS` dynamic's `calc_cross_cells` ((b) row 1): the CELLARRAY
/// its shadow parts go into, in ADD order (`home` first), and whether (e)'s
/// `+0x00` latch was set — i.e. whether the land-cell rectangle is in the array.
///
/// `rect` is `CLandCell::add_all_outside_cells(parts)`'s rectangle (§3.8.1(e),
/// `ac_world::registration::outside_rectangle`): a function of the parts alone —
/// the base cell is the FIRST part's own position, whichever cell's visit
/// triggers it — so the caller computes it once and the walk adds it under the
/// latch, at the visit that first reaches a land cell ((d)) or an exterior
/// doorway ((d′) point 3). Cells the walk names but this surface does not hold
/// are in the array by id, exactly as retail tracks them with a NULL pointer,
/// and are never walked through.
pub fn bbox_cell_list(
    land: &dyn Landscape,
    home: u32,
    parts: &[PartBox],
    rect: &[u32],
    trace: &mut Vec<Hop>,
) -> (Vec<u32>, bool) {
    let mut w = Walk {
        land,
        home,
        parts,
        rect,
        cells: vec![home],
        outside_added: false,
        trace,
    };
    // (c): `if (this->cell == NULL or this->part_array == NULL) return`.
    if parts.is_empty() {
        return (w.cells, false);
    }
    // The WORKLIST: the bound re-read every pass, so an appended cell is visited.
    let mut i = 0;
    while i < w.cells.len() {
        let id = w.cells[i];
        i += 1;
        w.find_transit_cells(id);
    }
    (w.cells, w.outside_added)
}

/// The CELLARRAY under construction: `count`/entries (`cells`), the `+0x00`
/// `outside_added` latch, and what every vslot body reads.
struct Walk<'a> {
    land: &'a dyn Landscape,
    home: u32,
    parts: &'a [PartBox],
    rect: &'a [u32],
    cells: Vec<u32>,
    outside_added: bool,
    trace: &'a mut Vec<Hop>,
}

impl Walk<'_> {
    /// `CLandCell::add_all_outside_cells(num_parts, parts, array)` (§3.8.1(e)):
    /// returns at once under the latch, sets it, and — `num_parts > 0` — adds
    /// the rectangle through `add_cell_block`, each cell by `add_cell`.
    fn add_all_outside_cells(&mut self) {
        if self.outside_added {
            return;
        }
        self.outside_added = true;
        if self.parts.is_empty() {
            return;
        }
        for &id in self.rect {
            add_cell(&mut self.cells, id);
        }
    }

    /// (c)'s `if (c) c->vtable[+0x7C](num_parts, parts, a)`: a NULL entry — a cell
    /// this surface does not hold — is not visited; a land cell takes (d), an
    /// interior cell (d′).
    fn find_transit_cells(&mut self, id: u32) {
        if is_outdoor_cell(id) {
            self.land_find_transit_cells(id);
        } else {
            self.env_find_transit_cells(id);
        }
    }

    /// `CLandCell::find_transit_cells(parts)` (§3.8.1(d)): two calls and nothing
    /// else — `add_all_outside_cells(parts)`, then `CSortCell::find_transit_cells`
    /// → `CBuildingObj::find_building_transit_cells(parts)`: the building's
    /// `CBldPortal`s walked, each portal's interior cell resolved
    /// (`GetOtherCell`; one that does not resolve is skipped) and offered through
    /// the part overload of `check_building_transit` with the `CBldPortal`'s
    /// `other_portal_id` as `portal_idx`.
    fn land_find_transit_cells(&mut self, id: u32) {
        let land = self.land;
        let Some(cell) = land.cell(id) else {
            return;
        };
        self.add_all_outside_cells();
        for p in &cell.bld_portals {
            let Some(ec) = land.env_cell(p.other_cell_id) else {
                continue;
            };
            self.check_building_transit(id, ec, p.other_portal_id);
        }
    }

    /// `CEnvCell::check_building_transit(portal_idx, num_parts, parts, array)`
    /// (§3.8.1(d), A·R492) on the INTERIOR cell `ec`, from the land cell
    /// `from`: per part, in part order — the mirror of (d′)'s three gates with
    /// the interior cell's own BSP in place of a neighbour's — and the FIRST
    /// qualifying part adds the cell, runs its `+0x7C` at once, and ends the call.
    fn check_building_transit(&mut self, from: u32, ec: &EnvCell, portal_idx: i16) {
        // step 0: `portal_idx < 0` or `num_parts == 0` → return, nothing added.
        if portal_idx < 0 || self.parts.is_empty() {
            return;
        }
        let Some(portal) = ec.portals.get(portal_idx as usize) else {
            return;
        };
        let Some(poly) = &portal.poly else {
            return;
        };
        let (n, d) = (poly.plane.normal, poly.plane.d);
        let portal_side = if portal.side_negative {
            Sidedness::Negative
        } else {
            Sidedness::Positive
        };
        let delta = get_block_offset(ec.id, self.home);
        for (k, part) in self.parts.iter().enumerate() {
            // step 1: the GfxObj physics sphere, else drawing sphere; neither → next part.
            let Some((sc, sr)) = part.sphere else {
                continue;
            };
            // step 2: the centre through `localtolocal(this->pos, part->pos, c)`,
            // `d = n·c + plane.d`, `t = F_EPSILON + r`: NEGATIVE survives iff
            // `d ≤ +t`, POSITIVE iff `d ≥ −t` — the sphere must reach TOWARD the
            // interior cell, from outside.
            let cw = part.frame.local_to_global_vec(sc) + part.frame.origin + delta;
            let cl = ec.frame.global_to_local_vec(cw - ec.frame.origin);
            let v = plane_d(n, d, cl);
            let t = F_EPSILON + sr;
            let survives = if portal.side_negative {
                v <= t
            } else {
                v >= -t
            };
            if !survives {
                continue;
            }
            // step 3: `intersect_box` on the box re-fitted into `this->pos`:
            // continues on CROSSING or a result EQUAL to `portal_side`; a box
            // wholly outside skips to the next part.
            let (bmin, bmax) = refit_box(part, &ec.frame, delta);
            let s = intersect_box(n, d, bmin, bmax);
            if s != Sidedness::Crossing && s != portal_side {
                continue;
            }
            let mut d_min = plane_d(n, d, bmin);
            let mut d_max = d_min;
            for c in box_corners(bmin, bmax) {
                let v = plane_d(n, d, c);
                d_min = d_min.min(v);
                d_max = d_max.max(v);
            }
            // step 4: `box_intersects_cell(this->cell_struct, box)` — the same box,
            // re-fitted again into `this->pos` (identical); zero → next part.
            let mut hop = Hop {
                from,
                portal: portal_idx as usize,
                other: ec.id,
                part: k,
                sidedness: s,
                d_min,
                d_max,
                added: Some(false),
            };
            if !bsp::box_intersects_cell(&ec.cell_bsp, bmin, bmax) {
                self.trace.push(hop);
                continue;
            }
            // step 5: `add_cell(this->id, this)`, then `this->vtable[+0x7C](parts)`
            // — the interior cell's own (d′), run at once — and return.
            hop.added = Some(true);
            self.trace.push(hop);
            add_cell(&mut self.cells, ec.id);
            self.env_find_transit_cells(ec.id);
            return;
        }
    }

    /// `CEnvCell::find_transit_cells(num_parts, parts, array)` (§3.8.1(d′)): a
    /// loop over the cell's `CCellPortal`s and, inside it, over the parts — the
    /// three gates per (portal, part); a `0xFFFFFFFF` portal sets the
    /// function-local flag; after the portal loop, iff the flag is set, one
    /// `add_all_outside_cells(parts)`. A cell with no portals skips the whole
    /// body, the call included.
    fn env_find_transit_cells(&mut self, id: u32) {
        let land = self.land;
        let Some(ec) = land.env_cell(id) else {
            return;
        };
        let delta = get_block_offset(id, self.home);
        let mut outside = false;
        for (pi, p) in ec.portals.iter().enumerate() {
            let Some(poly) = &p.poly else {
                continue;
            };
            let (n, d) = (poly.plane.normal, poly.plane.d);
            let portal_side = if p.side_negative {
                Sidedness::Negative
            } else {
                Sidedness::Positive
            };
            for (k, part) in self.parts.iter().enumerate() {
                // 1. the sphere, one-sided by portal_side
                let Some((sc, sr)) = part.sphere else {
                    continue;
                };
                let cw = part.frame.local_to_global_vec(sc) + part.frame.origin + delta;
                let cl = ec.frame.global_to_local_vec(cw - ec.frame.origin);
                let v = plane_d(n, d, cl);
                let t = F_EPSILON + sr;
                let survives = if p.side_negative { v >= -t } else { v <= t };
                if !survives {
                    continue;
                }
                // 2. the box, re-fitted into this cell's frame
                let (bmin, bmax) = refit_box(part, &ec.frame, delta);
                let s = intersect_box(n, d, bmin, bmax);
                if s == portal_side {
                    continue;
                }
                let mut d_min = plane_d(n, d, bmin);
                let mut d_max = d_min;
                for c in box_corners(bmin, bmax) {
                    let v = plane_d(n, d, c);
                    d_min = d_min.min(v);
                    d_max = d_max.max(v);
                }
                // 3. the neighbour
                let mut hop = Hop {
                    from: id,
                    portal: pi,
                    other: p.other_cell_id,
                    part: k,
                    sidedness: s,
                    d_min,
                    d_max,
                    added: None,
                };
                if p.other_cell_id == 0xFFFF_FFFF {
                    outside = true;
                    self.trace.push(hop);
                    break;
                }
                match land.env_cell(p.other_cell_id) {
                    Some(nb) => {
                        let ndelta = get_block_offset(nb.id, self.home);
                        let (nmin, nmax) = refit_box(part, &nb.frame, ndelta);
                        if bsp::box_intersects_cell(&nb.cell_bsp, nmin, nmax) {
                            hop.added = Some(true);
                            self.trace.push(hop);
                            add_cell(&mut self.cells, nb.id);
                            break;
                        }
                        hop.added = Some(false);
                        self.trace.push(hop);
                        continue;
                    }
                    None => {
                        self.trace.push(hop);
                        add_cell(&mut self.cells, p.other_cell_id);
                        break;
                    }
                }
            }
        }
        if outside {
            self.add_all_outside_cells();
        }
    }
}

/// `CELLARRAY::add_cell`: a scan of the entries, no append on a match.
fn add_cell(cells: &mut Vec<u32>, id: u32) {
    if !cells.contains(&id) {
        cells.push(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// bsp.md §3.3.2: the band is closed on both ends and the return set of
    /// `intersect_box` never holds `IN_PLANE` — a box inside the skin is CROSSING.
    #[test]
    fn which_side_and_intersect_box_follow_the_spec() {
        let n = Vec3::Z;
        assert_eq!(
            which_side(n, 0.0, Vec3::new(0.0, 0.0, F_EPSILON), F_EPSILON),
            Sidedness::InPlane
        );
        assert_eq!(
            which_side(n, 0.0, Vec3::new(0.0, 0.0, -F_EPSILON), F_EPSILON),
            Sidedness::InPlane
        );
        assert_eq!(
            which_side(n, 0.0, Vec3::new(0.0, 0.0, 0.0003), F_EPSILON),
            Sidedness::Positive
        );
        assert_eq!(
            which_side(n, 0.0, Vec3::new(0.0, 0.0, -0.0003), F_EPSILON),
            Sidedness::Negative
        );
        // wholly above / below
        assert_eq!(
            intersect_box(n, 0.0, Vec3::new(0.0, 0.0, 0.5), Vec3::new(1.0, 1.0, 1.0)),
            Sidedness::Positive
        );
        assert_eq!(
            intersect_box(n, 0.0, Vec3::new(0.0, 0.0, -1.0), Vec3::new(1.0, 1.0, -0.5)),
            Sidedness::Negative
        );
        // straddling, and lying inside the ±F_EPSILON skin: CROSSING both
        assert_eq!(
            intersect_box(n, 0.0, Vec3::new(0.0, 0.0, -0.5), Vec3::new(1.0, 1.0, 0.5)),
            Sidedness::Crossing
        );
        assert_eq!(
            intersect_box(
                n,
                0.0,
                Vec3::new(0.0, 0.0, -0.0001),
                Vec3::new(1.0, 1.0, 0.0001)
            ),
            Sidedness::Crossing
        );
        // a box touching the plane from its own side within F_EPSILON: CROSSING
        assert_eq!(
            intersect_box(
                n,
                0.0,
                Vec3::new(0.0, 0.0, 0.00015),
                Vec3::new(1.0, 1.0, 0.2)
            ),
            Sidedness::Crossing
        );
    }

    /// The refit is eight corners re-fitted axis-aligned in the destination
    /// frame: a unit box rotated 45° about z re-fits to ±√2/2.
    #[test]
    fn refit_is_eight_corners_axis_aligned() {
        let q = ac_types::frame::Quat::from_axis_angle_vector(Vec3::new(
            0.0,
            0.0,
            std::f32::consts::FRAC_PI_4,
        ))
        .unwrap();
        let part = PartBox {
            frame: Frame::new(Vec3::ZERO, q).unwrap(),
            min: Vec3::new(-0.5, -0.5, 0.0),
            max: Vec3::new(0.5, 0.5, 1.0),
            sphere: None,
        };
        let (min, max) = refit_box(&part, &Frame::from_origin(Vec3::ZERO), Vec3::ZERO);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!((min.x + h).abs() < 1e-6 && (max.x - h).abs() < 1e-6);
        assert!((min.y + h).abs() < 1e-6 && (max.y - h).abs() < 1e-6);
        assert!(min.z.abs() < 1e-6 && (max.z - 1.0).abs() < 1e-6);
    }
}

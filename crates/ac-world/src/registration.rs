//! Which LAND cells a landblock object is registered in
//! (`specs/physics/collision.md` §3.8.1, A·R124 + A·R126 + A·R129) — the list
//! `add_shadows_to_cells` writes, and, through `world/portals.md` §4.3.2(j),
//! the list that decides which land cell DRAWS the object: the farthest of
//! them in the §4.3.2 order ([`crate::draworder`]).
//!
//! Three arms (§3.8.1(b), (f)):
//!
//! * a **building shell** — ONE sort cell, its origin's, never
//!   cross-registered (`CBuildingObj::add_to_cell`);
//! * a static with **no physics BSP and at least one cylsphere** —
//!   `CObjCell::find_cell_list` over one sphere per cylsphere: §3.8's
//!   neighbourhood of each, [`outside_cells`] — the ONE
//!   `add_all_outside_cells(spheres)` body, which the walk in `ac-physics`
//!   re-exports (item DOOR4);
//! * every other static — `find_bbox_cell_list`: the object's own cell, then
//!   `add_all_outside_cells(parts)`'s RECTANGLE, computed once.
//!
//! **The indoor half is not built here** — and is not missing: the worklist's
//! building arm (`CSortCell::find_transit_cells` offering a building's interior
//! cells, §3.8.1(d)) and the interior vslot (§3.8.1(d′)) need the visible
//! table, which (d″) step 1 fills BEFORE any landblock static registers, and a
//! block load runs before it. Item DOOR3: `acre::residency` runs the WHOLE
//! array for every landblock and scenery static once the core's stablist cells
//! are resident — the box arm through `ac_physics::collide::registration::
//! bbox_cell_list` (the one `find_bbox_cell_list` body), the cylsphere arm
//! through `ac_physics::collide::dynamic_cells_of` (the sphere `find_cell_list`)
//! — and keeps the interior half on the block
//! (`LoadedBlock::static_env_cells`). The land half stays the block load's
//! answer, this module's cells.

use crate::block::{DrawablePart, StaticInstance, StaticKind};
use crate::physgeom::Sphere;
use ac_dat::setup::{CylSphere, Frame};
use ac_types::position::{gid_to_lcoord, lcoord_to_gid, Position};

/// What §3.8.1's box arm reads off ONE part: its frame in the block, its
/// GfxObj's all-vertex box, the two sphere radii and `Always2D` — the
/// [`DrawablePart`] fields without the mesh, so the collision surface can
/// register a static without building one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegPart {
    pub cell: u32,
    pub frame: Frame,
    pub bbox: ([f32; 3], [f32; 3]),
    pub physics_radius: Option<f32>,
    pub drawing_radius: Option<f32>,
    pub always_2d: bool,
}

impl From<&DrawablePart> for RegPart {
    fn from(p: &DrawablePart) -> RegPart {
        RegPart {
            cell: p.cell,
            // §3.8.1 (item ST2): the registration never sees the scale — the part
            // frame composed at 1.0, not the drawn one.
            frame: p.reg_frame,
            bbox: p.bbox,
            physics_radius: p.physics_radius,
            drawing_radius: p.mesh.drawing_sphere.map(|(_, r)| r),
            always_2d: always_2d(p),
        }
    }
}

/// `24.0`, the land cell's side — the `.data` float §3.8.1(e) divides by.
const CELL_SIDE: f32 = 24.0;

/// `add_cell_block`'s world grid: 255 blocks × 8 cells, `[0, 0x7F8)`.
const GRID: i32 = 0x7F8;

/// A GLOBAL land-cell coordinate pair `(x, y)` — x east, y north: the block
/// coordinate × 8 plus the cell within the block.
pub type GlobalCell = (i32, i32);

/// The global cell holding a block-local point of `block_id`'s landblock —
/// `floor(coord / 24.0)` against the block's origin, a TRUE floor (the CRT
/// import), so a point west or south of its own block lands in the right
/// neighbour. `block_id` is any id of the block (`0xXXYYnnnn`).
pub fn global_cell(block_id: u32, x: f32, y: f32) -> GlobalCell {
    let bx = ((block_id >> 24) & 0xFF) as i32;
    let by = ((block_id >> 16) & 0xFF) as i32;
    (
        bx * 8 + (x / CELL_SIDE).floor() as i32,
        by * 8 + (y / CELL_SIDE).floor() as i32,
    )
}

/// `add_cell_block`'s id composition (§3.8.1(e)):
/// `((((x & ~7) << 5) | (y >> 3)) << 16) | ((y & 7) + (x & 7)·8 + 1)` —
/// `world/cells.md` §3.1's layout inverted. `None` outside `[0, 0x7F8)`: the
/// coordinate is dropped, never clamped.
pub fn cell_id((x, y): GlobalCell) -> Option<u32> {
    if !(0..GRID).contains(&x) || !(0..GRID).contains(&y) {
        return None;
    }
    let (x, y) = (x as u32, y as u32);
    Some(((((x & !7) << 5) | (y >> 3)) << 16) | ((y & 7) + (x & 7) * 8 + 1))
}

/// `CLandCell::add_cell_block(x0, y0, x1, y1)`: two integer loops, both
/// inclusive, every coordinate outside the world grid dropped.
pub fn add_cell_block(lo: GlobalCell, hi: GlobalCell) -> Vec<u32> {
    let mut out = Vec::new();
    for x in lo.0..=hi.0 {
        for y in lo.1..=hi.1 {
            if let Some(id) = cell_id((x, y)) {
                out.push(id);
            }
        }
    }
    out
}

/// `CPhysicsPart::Always2D` (§3.8.1(e), A·R126):
/// `degrades != NULL && num_degrades != 0 && degrades[0].degrade_mode != 1` —
/// level 0's billboard mode (`world/envcell.md` §3.13.1a), fixed at load.
pub fn always_2d(part: &DrawablePart) -> bool {
    part.degrade
        .as_ref()
        .and_then(|d| d.levels.first())
        .is_some_and(|l| l.mode != 1)
}

/// `BBox::LocalToGlobal` (§3.8.1(e)): all EIGHT corners of the part's box
/// through the part's own frame (a `CLandCell`'s Position is the block's
/// identity frame, so the transform reduces to the part's placement), re-fit
/// as an axis-aligned box. Not `BBox::ConvertToGlobal`'s seven.
fn box_to_block_xy(p: &RegPart) -> ([f32; 2], [f32; 2]) {
    let (mn, mx) = p.bbox;
    let mut lo = [f32::INFINITY; 2];
    let mut hi = [f32::NEG_INFINITY; 2];
    for i in 0..8 {
        let c = [
            if i & 1 == 0 { mn[0] } else { mx[0] },
            if i & 2 == 0 { mn[1] } else { mx[1] },
            if i & 4 == 0 { mn[2] } else { mx[2] },
        ];
        let r = crate::assembly::rotate(p.frame.quat, c);
        let w = [r[0] + p.frame.origin[0], r[1] + p.frame.origin[1]];
        for a in 0..2 {
            lo[a] = lo[a].min(w[a]);
            hi[a] = hi[a].max(w[a]);
        }
    }
    (lo, hi)
}

/// `CLandCell::add_all_outside_cells(num_parts, parts, array)` (§3.8.1(e)):
/// the base cell is the FIRST part's; four integer accumulators seeded ZERO (so
/// the base cell is always inside); per part either the `2r` square about the
/// part ORIGIN (`Always2D`, `r` the physics sphere's radius else the drawing
/// sphere's) or the eight-corner re-fit of its box; `floor(coord / 24.0) −
/// base` into the accumulators; ONE `add_cell_block`.
pub fn outside_rectangle(parts: &[DrawablePart]) -> Vec<u32> {
    let view: Vec<RegPart> = parts.iter().map(RegPart::from).collect();
    outside_rectangle_of(&view)
}

/// [`outside_rectangle`] over the light part view.
pub fn outside_rectangle_of(parts: &[RegPart]) -> Vec<u32> {
    let Some(first) = parts.first() else {
        return Vec::new();
    };
    let (gx, gy) = global_cell(first.cell, first.frame.origin[0], first.frame.origin[1]);
    let (mut dx0, mut dy0, mut dx1, mut dy1) = (0i32, 0i32, 0i32, 0i32);
    for p in parts {
        let (lo, hi) = if p.always_2d {
            // A part with neither sphere cannot reach this arm in retail (the
            // dereference would fault); skip it rather than invent a radius.
            let Some(r) = p.physics_radius.or(p.drawing_radius) else {
                continue;
            };
            let o = p.frame.origin;
            ([o[0] - r, o[1] - r], [o[0] + r, o[1] + r])
        } else {
            box_to_block_xy(p)
        };
        let l = global_cell(p.cell, lo[0], lo[1]);
        let h = global_cell(p.cell, hi[0], hi[1]);
        dx0 = dx0.min(l.0 - gx);
        dy0 = dy0.min(l.1 - gy);
        dx1 = dx1.max(h.0 - gx);
        dy1 = dy1.max(h.1 - gy);
    }
    add_cell_block((gx + dx0, gy + dy0), (gx + dx1, gy + dy1))
}

/// `CLandCell::add_all_outside_cells(pos, n, spheres, array)` +
/// `check_add_cell_boundary` (§3.8, A·R432) — the SPHERE form, ONE body (item
/// DOOR4) for the transition's touched-cell array, a dynamic's registration
/// (`ac_physics::collide::dynamic_cells_of`, §3.8.1(h)) and the block load's
/// cylsphere static ([`cells_of`], §3.8.1(b) row 2). Per sphere:
/// `adjust_to_outside` the centre (`frame.md` §3.6: the `F_EPSILON` snap, then
/// the `floor` owner) and add that landcell, then the eight arms in the fixed
/// order E, NE, SE, W, NW, SW, N, S — E iff the square-local `x > 24 − r`, W
/// iff `x < r`, N/S likewise on `y`, the diagonals nested in their E/W parent;
/// each arm is its own compare, so a sphere of `r ≥ 12` may fire both sides of
/// an axis, and one that crosses one `x` line and one `y` line reaches at
/// most four cells. `spheres` are in `base`'s block frame. Cells are added with
/// `CELLARRAY::add_cell`'s early return on a match (§3.12.1(a)), so the array
/// keeps its ADD order and never holds a cell twice — the order §3.8's
/// last-land-hit-wins pick reads.
pub fn outside_cells(base: u32, spheres: &[Sphere], cells: &mut Vec<u32>) {
    let mut add_cell = |id: u32| {
        if !cells.contains(&id) {
            cells.push(id);
        }
    };
    for s in spheres {
        let Some(id) = Position::new(
            ac_types::LandcellId(base),
            ac_types::frame::Frame::from_origin(s.center),
        )
        .outside_cell_id() else {
            continue;
        };
        add_cell(id);
        let Some((lx, ly)) = gid_to_lcoord(id) else {
            continue;
        };
        let x = s.center.x - (s.center.x / 24.0).floor() * 24.0;
        let y = s.center.y - (s.center.y / 24.0).floor() * 24.0;
        let r = s.radius;
        let east = x > 24.0 - r;
        let west = x < r;
        let north = y > 24.0 - r;
        let south = y < r;
        let mut add = |dx: i64, dy: i64| {
            let (nx, ny) = (lx as i64 + dx, ly as i64 + dy);
            if nx < 0 || ny < 0 {
                return;
            }
            if let Some(nid) = lcoord_to_gid(nx as u32, ny as u32) {
                add_cell(nid);
            }
        };
        // Item PE1 — `check_add_cell_boundary`'s fixed order (§3.8, A·R432): E, NE, SE, W, NW,
        // SW, N, S — the diagonals nested in their E / W parent, then N / S. With the
        // inclusive 2-D test (`point_in_poly2D` rejects `s > 0` only) the last land hit wins, so
        // a point on a cell line or corner resolves to its −x / −y neighbour.
        if east {
            add(1, 0);
            if north {
                add(1, 1);
            }
            if south {
                add(1, -1);
            }
        }
        if west {
            add(-1, 0);
            if north {
                add(-1, 1);
            }
            if south {
                add(-1, -1);
            }
        }
        if north {
            add(0, 1);
        }
        if south {
            add(0, -1);
        }
    }
}

/// Which of §3.8.1(b)/(f)'s arms a static takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arm {
    /// A building shell: its origin's sort cell alone (§3.8.1(f)).
    Building,
    /// No physics BSP and at least one cylsphere: one sphere per cylsphere.
    Cylspheres,
    /// `find_bbox_cell_list`: the own cell, then the rectangle.
    Box,
}

/// §3.8.1(b)'s choice for a STATIC. `HAS_PHYSICS_BSP_PS` is raised iff some
/// part's GfxObj carries a physics BSP; a physics-BSP object takes the box arm
/// whatever its cylspheres.
pub fn arm(inst: &StaticInstance) -> Arm {
    if inst.placement.kind == StaticKind::Building {
        return Arm::Building;
    }
    let has_bsp = inst.parts.iter().any(|p| p.has_physics_bsp);
    if !has_bsp && !inst.cylspheres.is_empty() {
        Arm::Cylspheres
    } else {
        Arm::Box
    }
}

/// The land cells a landblock static is registered in (`add_shadows_to_cells`'
/// array, outdoor half), in the order its builder adds them, each once.
///
/// The cylsphere arm's sphere is the cylsphere's LOW POINT carried through the
/// object's frame (`Position::localtoglobal`, a rotate-and-translate), with the
/// cylsphere's own **RADIUS** — `CCylSphere+0x10`, `dat/setup.md` §3.5's disk
/// word 4, copied as a raw dword — as its radius (§3.8.1(b), corrected by
/// A·R129). **No scale enters any arm** (§3.8.1(b)/(e), `scenery.md` §3.7 step
/// 5): the cylspheres are the shared Setup's, the part box the shared GfxObj's,
/// and a scenery object registers before `SetScaleStatic`, so
/// [`StaticInstance::scale`] is never read here.
/// The CELLARRAY's `(id, cell)` entries (`collision.md` §3.8.1(e),
/// `cells.md` §3.10(i) point 3): each id with its live cell, or NULL where the
/// lookup refused it — a block not resident, or not at full detail. The id is
/// still tracked; `add_shadows_to_cells` stores the NULL in that shadow and
/// adds nothing to any cell.
pub fn resolve(cells: &[u32], live: impl Fn(u32) -> bool) -> Vec<Option<u32>> {
    cells.iter().map(|&c| live(c).then_some(c)).collect()
}

/// `CPhysicsObj::is_completely_visible` (`cells.md` §3.10(i)): 0 with no
/// shadow objects, 0 if ANY shadow's cell is NULL, 1 otherwise. (Its first
/// test, "no `cell`", cannot fail for a landblock static: its own cell is in
/// its own full-detail block.) Nothing else — not the terrain, the detail, the
/// view or the geometry.
pub fn is_completely_visible(shadows: &[Option<u32>]) -> bool {
    !shadows.is_empty() && shadows.iter().all(Option::is_some)
}

pub fn static_cells(inst: &StaticInstance) -> Vec<u32> {
    let view: Vec<RegPart> = inst.parts.iter().map(RegPart::from).collect();
    cells_of(
        inst.placement.kind,
        inst.placement.cell,
        &inst.placement.frame,
        &view,
        &inst.cylspheres,
    )
}

/// [`static_cells`] over the light part view — what the collision surface
/// registers a static by (item CO1), one arithmetic with the draw side's.
/// `HAS_PHYSICS_BSP_PS` is raised iff some part has a physics sphere
/// (`physics_radius`), which the record carries iff it has a physics section.
pub fn cells_of(
    kind: StaticKind,
    cell: u32,
    f: &Frame,
    parts: &[RegPart],
    cylspheres: &[CylSphere],
) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    let mut add = |id: u32| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    let has_bsp = parts.iter().any(|p| p.physics_radius.is_some());
    let arm = if kind == StaticKind::Building {
        Arm::Building
    } else if !has_bsp && !cylspheres.is_empty() {
        Arm::Cylspheres
    } else {
        Arm::Box
    };
    match arm {
        Arm::Building => {
            if let Some(id) = cell_id(global_cell(cell, f.origin[0], f.origin[1])) {
                add(id);
            }
        }
        // `find_cell_list` clamps the count to 10 (§3.8.1(b)); retail Setups
        // carry 0–7 (`dat/setup.md` §3.2). ONE `add_all_outside_cells` over the
        // whole sphere array — the body the walk shares (item DOOR4).
        Arm::Cylspheres => {
            let spheres: Vec<Sphere> = cylspheres
                .iter()
                .take(10)
                .map(|c| {
                    let r = crate::assembly::rotate(f.quat, c.low_pt);
                    Sphere {
                        center: ac_types::frame::Vec3::new(
                            r[0] + f.origin[0],
                            r[1] + f.origin[1],
                            r[2] + f.origin[2],
                        ),
                        radius: c.radius,
                    }
                })
                .collect();
            outside_cells(cell, &spheres, &mut out);
        }
        Arm::Box => {
            // `a.add_cell(this->cell->id)` — the object's own cell first.
            if let Some(id) = cell_id(global_cell(cell, f.origin[0], f.origin[1])) {
                add(id);
            }
            for id in outside_rectangle_of(parts) {
                add(id);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    //! REGRESSION PINS (ADR 0009 §2), item Y4 — `physics/collision.md`
    //! §3.8.1's arithmetic on hand-built inputs. The forge-pose table
    //! (`world/portals.md` §4.3.2(j)) is checked on the DAT by `world-shot`.
    use super::*;

    /// `add_cell_block`'s id is `cells.md` §3.1 inverted: Holtburg 0xA9B4's cell
    /// (5, 3) is 0xA9B4002C.
    #[test]
    fn the_cell_id_is_the_block_word_and_x8_plus_y_plus_1() {
        let g = global_cell(0xA9B4_0001, 5.0 * 24.0 + 1.0, 3.0 * 24.0 + 1.0);
        assert_eq!(g, (0xA9 * 8 + 5, 0xB4 * 8 + 3));
        assert_eq!(cell_id(g), Some(0xA9B4_002C));
        assert_eq!(cell_id((-1, 3)), None);
        assert_eq!(cell_id((GRID, 3)), None);
        // A point west of its own block lands in the neighbour.
        assert_eq!(
            cell_id(global_cell(0xA9B4_0001, -0.5, 1.0)),
            Some(0xA8B4_0039)
        );
    }

    /// §3.8's neighbourhood, with §4.3.2(j)'s corrected object 40 numbers
    /// (A·R129): local x 20.575 against the cylsphere's 0.282 m RADIUS stays in
    /// (6, 1); the same point against a 5 m sphere reaches the east neighbour.
    /// Through the ONE `add_all_outside_cells(spheres)` body (item DOOR4).
    #[test]
    fn a_cylsphere_reaches_a_neighbour_only_by_its_radius() {
        let at = |x: f32, y: f32, r: f32| {
            let mut cells = Vec::new();
            let s = Sphere {
                center: ac_types::frame::Vec3::new(x, y, 0.0),
                radius: r,
            };
            outside_cells(0xA9B4_0001, &[s], &mut cells);
            cells
        };
        // Cell (6, 1) of 0xA9B4: x in [144, 168), y in [24, 48).
        let c = at(144.0 + 20.575, 24.0 + 10.0, 0.282);
        assert_eq!(c, vec![0xA9B4_0032]);
        let c = at(144.0 + 20.575, 24.0 + 10.0, 5.0);
        assert_eq!(c, vec![0xA9B4_0032, 0xA9B4_003A]);
        // Object 113's shape: a 2.597 m radius centred 3.08 m inside (1, 5).
        let c = at(24.0 + 3.08, 5.0 * 24.0 + 12.0, 2.597);
        assert_eq!(c, vec![0xA9B4_000E]);
        // A corner: E, NE, N after the base — four, in §3.8's order.
        let c = at(23.0, 23.0, 2.0);
        assert_eq!(c, vec![0xA9B4_0001, 0xA9B4_0009, 0xA9B4_000A, 0xA9B4_0002]);
    }

    /// `add_cell_block` is inclusive on both axes and drops off-grid cells.
    #[test]
    fn add_cell_block_is_inclusive_and_drops_off_grid() {
        assert_eq!(add_cell_block((10, 10), (11, 11)).len(), 4);
        assert_eq!(add_cell_block((-1, 0), (0, 0)).len(), 1);
    }
}

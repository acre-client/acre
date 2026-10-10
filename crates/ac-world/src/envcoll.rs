//! The collision **surface** of one indoor cell: an `EnvCell`'s physics
//! polygons with their planes, the two BSP trees that index them, its portals
//! and its visible-cell list — the data `specs/physics/collision.md` §3.12 and
//! `specs/physics/bsp.md` test a moving body against.
//!
//! This module extracts geometry; it does **not** simulate. The tree walks, the
//! contact law and the cell hand-off are `ac-physics`' — the same split
//! [`crate::collide`] makes outdoors, and for the same reason.
//!
//! # What is different from the outdoor surface, and why the types are new
//!
//! * **A cell polygon is an N-gon, not a triangle.** `envcell.md` §3.9 records
//!   3–24 points; [`crate::collide::CollPoly`] is three by construction.
//! * **Its plane keeps the record's own winding.** `CollPoly::new` orients
//!   every normal *upward* for the heightfield, whose triangles are the
//!   client's own; a static's physics polygon keeps its winding too since item
//!   DD2 (`CollPoly::from_winding`). A BSP polygon's normal sense is load-bearing —
//!   `pos_hits_sphere` rejects a face unless the motion vector's dot with it is
//!   negative, and `walkable_hits_sphere` gates on `up·N` — so flipping it
//!   would silently change which faces collide (`bsp.md` §3.7).
//! * **The geometry lives in the cell's own frame**, not the block's. An
//!   `EnvCell` carries an arbitrary placement `Frame` and the path spheres are
//!   re-based into it at scale 1.0 (`collision.md` §3.12(a) step 4); nothing is
//!   pre-multiplied here, because the *cell* frame is what the walk needs.
//!
//! # The plane is not on disk
//!
//! `CPolygon::make_plane` derives it from the vertices at load (`world/envcell.md`
//! §3.9, A·R381): a triangle fan from vertex 0, normalised, the plane through the
//! vertex CENTROID — [`make_plane`], the one body the collision and pick polygons share
//! (item ST2).

use ac_dat::envcell::{CellStruct, EnvCell};
use ac_dat::gfxobj::{BspLeaf, BspNode, GfxObj, Polygon, Vertex};

use crate::collide::CollStatic;

/// `CPolygon::make_plane` (`world/envcell.md` §3.9, A·R381; item ST2), over the vertices in
/// winding order: for `i = 1 … n − 2`, `N += (v[i] − v[0]) × (v[i+1] − v[0])` — a triangle
/// fan from vertex 0, the edges spilled to `float`, the sum on the x87's wider stack; then
/// `N̂ = N · (1 / √(N·N))`; then `d = −(Σ N̂ · v[i]) / n` — the plane passes through the
/// vertex CENTROID. Answers `(N̂, d)`.
///
/// [DERIVED — §3.9 states no zero guard (a degenerate polygon gets an inf / NaN plane and
/// fewer than three vertices skip the fan, `N = 0`); this answers `None` for both and the
/// polygon is dropped, so a NaN plane never reaches a sphere-path or a pick. Wrong → a
/// degenerate polygon retail keeps (with a plane every comparison fails) is absent here.]
pub fn make_plane(verts: &[[f32; 3]]) -> Option<([f32; 3], f32)> {
    let n = verts.len();
    let mut acc = [0.0f64; 3];
    for i in 1..n.saturating_sub(1) {
        let a = sub(verts[i], verts[0]);
        let b = sub(verts[i + 1], verts[0]);
        let (a, b) = (a.map(f64::from), b.map(f64::from));
        acc[0] += a[1] * b[2] - a[2] * b[1];
        acc[1] += a[2] * b[0] - a[0] * b[2];
        acc[2] += a[0] * b[1] - a[1] * b[0];
    }
    let inv = 1.0 / (acc[0] * acc[0] + acc[1] * acc[1] + acc[2] * acc[2]).sqrt();
    let normal = [
        (acc[0] * inv) as f32,
        (acc[1] * inv) as f32,
        (acc[2] * inv) as f32,
    ];
    if n < 3 || !normal.iter().all(|c| c.is_finite()) {
        return None;
    }
    let sum: f64 = verts
        .iter()
        .map(|v| {
            f64::from(normal[0]) * f64::from(v[0])
                + f64::from(normal[1]) * f64::from(v[1])
                + f64::from(normal[2]) * f64::from(v[2])
        })
        .sum();
    Some((normal, -(sum / n as f64) as f32))
}

/// `a − b`, componentwise, in `f32` (the x87 spill `make_plane` rounds through).
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// One convex collision polygon of a cell, in the cell's **own** frame, with the
/// plane `CPolygon::make_plane` derives from it (§3.9).
#[derive(Debug, Clone, PartialEq)]
pub struct EnvPoly {
    /// The corners, in the record's stored winding order (`vertex_ids`).
    pub verts: Vec<[f32; 3]>,
    /// Unit normal in the record's own winding — **not** re-oriented upward.
    pub normal: [f32; 3],
    /// `d` of `n·p + d = 0`.
    pub d: f32,
}

impl EnvPoly {
    /// The polygon with its [`make_plane`] plane. `None` for a degenerate polygon.
    pub fn from_verts(verts: Vec<[f32; 3]>) -> Option<EnvPoly> {
        let (normal, d) = make_plane(&verts)?;
        Some(EnvPoly { verts, normal, d })
    }

    /// The signed height of a point over the plane.
    pub fn dist(&self, p: [f32; 3]) -> f32 {
        self.normal[0] * p[0] + self.normal[1] * p[1] + self.normal[2] * p[2] + self.d
    }

    /// The polygon's centroid — the average of its corners.
    pub fn centroid(&self) -> [f32; 3] {
        let n = self.verts.len() as f32;
        let mut c = [0.0f32; 3];
        for v in &self.verts {
            c[0] += v[0];
            c[1] += v[1];
            c[2] += v[2];
        }
        [c[0] / n, c[1] / n, c[2] / n]
    }
}

/// One BSP node, laid out as `BSPNODE` is (`bsp.md` §3.0): the sphere, the
/// splitting plane, the tag, the polygon list and the two children — with
/// `BSPLEAF`'s `solid` beside them, because a leaf *derives from* a node and its
/// polygon list and sphere are the **inherited** ones.
///
/// One struct rather than an enum on purpose: every walk in `bsp.md` §3.2 is
/// written against `BSPNODE`'s fields and dispatches on the virtual slot, so
/// the shape a re-implementation wants is the base class plus a leaf flag.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvBspNode {
    /// The tag in memory order (`BPnN`, `LEAF`, …). Carried for the gate's tag
    /// census; no walk reads it.
    pub tag: [u8; 4],
    /// The splitting plane. 0xCD fill on a childless GfxObj tag; real data on
    /// every retail CELL-tree terminator (`bsp.md` §3.3).
    pub plane: [f32; 4],
    /// `CSphere` — the prune every sphere walk opens with. `None` on a CELL
    /// node, which has none at all (`bsp.md` §4).
    pub sphere: Option<[f32; 4]>,
    /// `in_polys` — indices into [`EnvCellCollision::polys`]. Non-empty only on
    /// physics-tree leaves.
    pub polys: Vec<u16>,
    /// `BSPLEAF::solid`. Meaningless unless [`Self::is_leaf`].
    pub solid: bool,
    pub is_leaf: bool,
    pub pos: Option<Box<EnvBspNode>>,
    pub neg: Option<Box<EnvBspNode>>,
}

/// One `CCellPortal`, with its hole resolved to a polygon (`envcell.md` §3.4).
#[derive(Debug, Clone, PartialEq)]
pub struct EnvPortal {
    /// `block | low`, or `0xFFFF_FFFF` when the portal opens to nowhere — the
    /// marker `collision.md` §3.12(d) re-arms the outdoor neighbourhood on.
    pub other_cell_id: u32,
    /// Index of the matching portal in the other cell; `< 0` short-circuits
    /// `check_building_transit` (§3.12(e)).
    pub other_portal_id: i16,
    pub exact_match: bool,
    /// `portal_side = ((~flags) >> 1) & 1` — **true means `NEGATIVE`** on the
    /// `Sidedness` enum `envcell.md` §3.9 names (`0 POSITIVE, 1 NEGATIVE`).
    /// The `phys-indoor` gate settles this polarity from the data rather than
    /// leaving it read off an enum: for every portal whose neighbour is
    /// resident it asks which side of the portal plane that neighbour's own
    /// cell BSP actually occupies, and requires the flag to agree.
    pub side_negative: bool,
    /// The hole itself, in the owning cell's frame. `None` when
    /// `CCellStruct::get_portal` finds no polygon with that `poly_id`.
    pub poly: Option<EnvPoly>,
}

/// One indoor cell's whole collision content.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvCellCollision {
    /// The full cell id (`block | selector`) — the `cell_id` **field**, which
    /// §4 says to trust over the record's own DataId.
    pub id: u32,
    /// The cell's placement frame: origin and (w, x, y, z) quaternion.
    pub origin: [f32; 3],
    pub quat: [f32; 4],
    /// The physics polygon set, in record order — what the physics tree indexes.
    pub polys: Vec<EnvPoly>,
    /// `structure->physics_bsp`. Always present: the record always carries a
    /// serialized tree, and the client's NULL check (`collision.md` §3.12(a)
    /// step 3, "a cell with no physics BSP contributes no environment
    /// collision") has **no observable form in the record** — two of the 3,168
    /// retail cellstructs carry a tree over an empty polygon list, and such a
    /// tree collides with nothing anyway, which is the same behaviour. An
    /// earlier draft here mapped the NULL onto "no physics polygons" and
    /// dropped those two trees; the tag census caught it.
    pub physics_bsp: EnvBspNode,
    /// Whether the cell has any collidable environment geometry at all — the
    /// question §3.12(a) step 3 is really asking.
    pub has_physics_geometry: bool,
    /// The cell's boundary — a `pos`-child-only chain of half-space planes
    /// (`bsp.md` §3.3).
    pub cell_bsp: EnvBspNode,
    pub portals: Vec<EnvPortal>,
    /// The visible-cell list, expanded to full cell ids (`envcell.md` §3.5).
    pub stab_list: Vec<u32>,
    /// `CObjCell::seen_outside` — flags bit 0 (`envcell.md` §3.3): can this
    /// cell see out? `collision.md` §3.12.1(e)'s `AdjustPosition` reads it
    /// before it will let a position fall to the landcell.
    pub seen_outside: bool,
    /// **The cell's own static objects, placed in the block's frame** —
    /// `envcell.md` §3.6's list, one entry per static (`objects[i]` is the record's
    /// `static_objects[i]`), read off the CELL record's ONE part arrays exactly as an
    /// outdoor cell's statics are (`crate::collide::static_of`, item ST8; the record is
    /// [`crate::envcell::LoadedCell`], whose physics face this is). An entry with no
    /// physics part, cylsphere or sphere collides with nothing.
    ///
    /// `collision.md` §3.12(a) is explicit that `CEnvCell::find_collisions`
    /// runs `CObjCell::find_obj_collisions` — §3.9's shadow-object loop,
    /// *unchanged* — after the cell's own BSP, so a room's furniture and its
    /// STAIRS collide exactly as a landscape static does. They are not cell
    /// geometry: measured 2026-09-10 over Holtburg, the basement staircase in
    /// `0xa9b40147` is Setup `0x020001b4`, 22 walkable collision polygons
    /// spanning z 90.995..94.000, and **no cell's physics BSP anywhere in that
    /// building carries a walkable polygon between 91.0 and 94.0**. A client
    /// that walks the cell trees alone has no stairs at all.
    ///
    /// Empty when the cell declares no statics, or when nothing it declares
    /// resolves to collision geometry. `index` is the record's list position.
    pub objects: Vec<CollStatic>,
    /// `CObjCell::restriction_obj` — the record's field 15 (`envcell.md` §3.2,
    /// flags bit 3): the house object this cell belongs to, or 0
    /// (`physics/collision.md` §3.16.1, item HB1).
    pub restriction_obj: u32,
}

/// Build one cell's collision content from the two records that carry it: the
/// `EnvCell` (frame, portals, stab list) and the `CCellStruct` its
/// `environment DID + cell_struct` pair selects (geometry and trees).
pub fn cell_collision(cell: &EnvCell, cs: &CellStruct) -> EnvCellCollision {
    let block = cell.block();
    let polys: Vec<EnvPoly> = cs
        .physics_polygons
        .iter()
        .map(|p| poly_of(p, &cs.vertices))
        .collect();

    EnvCellCollision {
        id: cell.cell_id,
        origin: cell.position.origin,
        quat: cell.position.quat,
        polys,
        physics_bsp: bsp_of(&cs.physics_bsp),
        has_physics_geometry: !cs.physics_polygons.is_empty(),
        cell_bsp: bsp_of(&cs.cell_bsp),
        portals: cell_portals(cell, cs),
        stab_list: cell
            .visible_cells
            .iter()
            .map(|low| block | u32::from(*low))
            .collect(),
        seen_outside: cell.flags & ac_dat::envcell::FLAG_SEEN_OUTSIDE != 0,
        restriction_obj: cell.restriction_obj.unwrap_or(0),
        // Resolving a static reads the PORTAL file, and this function is pure;
        // `CellManager::ensure` fills them in off the record's part arrays (item ST8).
        objects: Vec::new(),
    }
}

/// A GfxObj's physics section as the walks read it: the root sphere, the
/// polygons through the record's own vertex array, and the tree — `None`
/// when the record carries no physics section (§3.9's "no geometry" arm for
/// that part).
pub fn gfx_physics(g: &GfxObj) -> Option<(Option<[f32; 4]>, Vec<EnvPoly>, EnvBspNode)> {
    let section = g.physics.as_ref()?;
    let polys = section
        .polygons
        .iter()
        .map(|p| poly_of(p, &g.vertices))
        .collect();
    Some((
        section.bsp.sphere().map(sphere_of),
        polys,
        bsp_of(&section.bsp),
    ))
}

/// One cell's portals, in the CELL's own frame (`envcell.md` §3.4).
///
/// Factored out of [`cell_collision`] so the DRAW side can have them without
/// building a whole collision surface: `portals.md` §5.6's walk reads exactly
/// these four fields and the hole polygon, and two readings of the record — one
/// for collision, one for drawing — is the second source of truth the client
/// keeps refusing to have. `CellManager::ensure` calls this and transforms the
/// result into world space.
pub fn cell_portals(cell: &EnvCell, cs: &CellStruct) -> Vec<EnvPortal> {
    let block = cell.block();
    cell.portals
        .iter()
        .map(|p| EnvPortal {
            other_cell_id: p.other_cell_id(block),
            other_portal_id: p.other_portal_id,
            exact_match: p.exact_match(),
            side_negative: p.portal_side(),
            // §3.4: a SEARCH by `poly_id` over the portal polygons, never
            // `polygons[polygon_id]`.
            poly: cs
                .portal_polygon(p.polygon_id)
                .map(|q| poly_of(q, &cs.vertices)),
        })
        .collect()
}

/// A polygon's corners pulled through the cellstruct's shared vertex array
/// (`envcell.md` §3.9: `pack_verts` is the cellstruct's own array). An index
/// past the end contributes no corner — the client reads with no bounds check,
/// and a re-implementation that panicked there would refuse a record the client
/// loads.
fn poly_of(p: &Polygon, verts: &[Vertex]) -> EnvPoly {
    let pts: Vec<[f32; 3]> = p
        .vertex_ids
        .iter()
        .filter_map(|i| verts.get(*i as usize))
        .map(|v| v.origin)
        .collect();
    EnvPoly::from_verts(pts).unwrap_or(EnvPoly {
        verts: Vec::new(),
        normal: [0.0, 0.0, 0.0],
        d: 0.0,
    })
}

fn bsp_of(n: &BspNode) -> EnvBspNode {
    match n {
        BspNode::Interior(i) => EnvBspNode {
            tag: i.tag,
            plane: plane_of(&i.plane),
            sphere: i.sphere.as_ref().map(sphere_of),
            // A physics/cell interior node carries no polygon list; a drawing
            // one does, and nothing in this file walks a drawing tree.
            polys: i.poly_indices.clone().unwrap_or_default(),
            solid: false,
            is_leaf: false,
            pos: i.pos.as_ref().map(|c| Box::new(bsp_of(c))),
            neg: i.neg.as_ref().map(|c| Box::new(bsp_of(c))),
        },
        BspNode::Leaf(l) => leaf_of(l),
        // `bsp.md` §1: BSPPORTAL overrides no collision virtual, so a PORT node
        // splits space exactly like an interior node and its portal list is
        // invisible to every walk here.
        BspNode::Portal(p) => EnvBspNode {
            tag: *b"PORT",
            plane: plane_of(&p.plane),
            sphere: p.drawing.as_ref().map(|d| sphere_of(&d.sphere)),
            polys: p
                .drawing
                .as_ref()
                .map(|d| d.poly_indices.clone())
                .unwrap_or_default(),
            solid: false,
            is_leaf: false,
            pos: Some(Box::new(bsp_of(&p.pos))),
            neg: Some(Box::new(bsp_of(&p.neg))),
        },
    }
}

fn leaf_of(l: &BspLeaf) -> EnvBspNode {
    let (solid, sphere, polys) = match &l.physics {
        Some(p) => (
            p.solid != 0,
            Some(sphere_of(&p.sphere)),
            p.poly_indices.clone(),
        ),
        None => (false, None, Vec::new()),
    };
    EnvBspNode {
        tag: *b"LEAF",
        // A leaf has no splitting plane of its own; no walk reads one.
        plane: [0.0, 0.0, 0.0, 0.0],
        sphere,
        polys,
        solid,
        is_leaf: true,
        pos: None,
        neg: None,
    }
}

fn plane_of(p: &ac_dat::gfxobj::Plane) -> [f32; 4] {
    [p.normal[0], p.normal[1], p.normal[2], p.d]
}

fn sphere_of(s: &ac_dat::gfxobj::Sphere) -> [f32; 4] {
    [s.center[0], s.center[1], s.center[2], s.radius]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_plane_takes_the_recorded_winding_and_does_not_orient_upward() {
        // A unit square wound counter-clockwise seen from +Z: normal is +Z.
        let up = EnvPoly::from_verts(vec![
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ])
        .unwrap();
        assert!((up.normal[2] - 1.0).abs() < 1e-6, "{:?}", up.normal);
        assert!(up.d.abs() < 1e-6);
        // Reversed winding is the *other* face and must stay pointing down —
        // this is the assertion `CollPoly::new`'s upward orientation would fail.
        let down = EnvPoly::from_verts(vec![
            [0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, 0.0],
        ])
        .unwrap();
        assert!((down.normal[2] + 1.0).abs() < 1e-6, "{:?}", down.normal);
    }

    #[test]
    fn a_degenerate_polygon_has_no_plane() {
        assert!(EnvPoly::from_verts(vec![[0.0; 3], [1.0, 0.0, 0.0]]).is_none());
        assert!(EnvPoly::from_verts(vec![[0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]]).is_none());
    }

    #[test]
    fn d_puts_the_first_vertex_on_the_plane() {
        let p =
            EnvPoly::from_verts(vec![[3.0, 1.0, 5.0], [4.0, 1.0, 5.0], [4.0, 2.0, 5.5]]).unwrap();
        for v in &p.verts {
            assert!(p.dist(*v).abs() < 1e-5, "{v:?} off its own plane");
        }
    }
}

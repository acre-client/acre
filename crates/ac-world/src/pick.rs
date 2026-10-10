//! The selection ray — retail's 3D pick, from `specs/render/pipeline.md` §3.9.
//!
//! Retail has no 2D "nearest projected origin" pick. The object under the
//! pointer is found by casting **one** world-space ray through the geometry the
//! frame is drawing, inside the draw itself: `RenderDeviceD3D::DrawMesh` calls
//! `Render::GfxObjUnderSelectionRay` on every mesh that survives the view-cone
//! reject, and the frame ends holding the nearest hit (§3.9.3).
//!
//! This module is the geometry half — the per-mesh test (§3.9.5) and the
//! two-record accumulator that resolves depth (§3.9.6). It deliberately owns
//! **no** policy about which meshes are in the set: that is the caller's draw
//! list, and §3.9.3's whole point is that the pick set is exactly what the
//! frame draws. Two consequences the caller must honour and this module cannot
//! enforce:
//!
//! - **terrain, cell and building geometry never reach `DrawMesh`, so the
//!   landscape is not pickable** — a click on open ground answers 0, not "the
//!   terrain";
//! - the player's own model, and anything drawn as a child under its own id,
//!   **is** an ordinary member of the set (§3.9.8).
//!
//! What is tested is the `CGfxObj`'s **drawing** sphere and **drawing**
//! polygons — never the parallel `physics_*` set, and never a BSP (§3.9.5):
//! *the thing you can click is the thing you can see, not the thing you collide
//! with.*

use ac_dat::gfxobj::GfxObj;
use ac_dat::setup::Frame;
use ac_types::DataId;

/// `F_EPSILON` — the client's own float epsilon (`dat/setup.md` §3.3: the
/// `.rdata` constant is 0.0002). §3.9.5's sphere test requires `dd ≥ F_EPSILON`.
///
/// Re-exported, not restated: `ac_types::frame` reads the same `.rdata`
/// constant, and `ac_physics::time` already takes it from there.
pub use ac_types::frame::F_EPSILON;

/// One drawing polygon reduced to what the ray test reads (§3.9.5): its plane,
/// its corners and its sidedness. The plane is **not** stored on disk — the
/// client recomputes it from the vertices at load (`dat/gfxobj.md` §3.5).
#[derive(Debug, Clone, PartialEq)]
pub struct PickPoly {
    /// `sides_type`: 0 single-sided, 1/2 double-sided (`dat/gfxobj.md` §3.5).
    /// Only 0 is back-face rejected.
    pub sides_type: u32,
    /// Unit plane normal, in the winding's own orientation — **not** re-oriented
    /// upward the way `collide::CollPoly` orients a walkable one, because the
    /// back-face test reads its sign.
    pub normal: [f32; 3],
    /// `d` of `n·p + d = 0`.
    pub d: f32,
    /// The corner positions, in stored winding order.
    pub verts: Vec<[f32; 3]>,
}

/// A `CGfxObj`'s pick geometry: the drawing sphere and the drawing polygons,
/// in model space. Built once per DID and shared (§3.9.5's two parallel
/// geometry sets — this is the **drawing** one).
#[derive(Debug, Clone, PartialEq)]
pub struct PickGeom {
    pub did: DataId,
    /// `drawing_sphere` — the drawing BSP **root node's** sphere, which is what
    /// the client points `drawing_sphere` at (`dat/gfxobj.md` §3.2/§3.6).
    /// `None` for a record whose root kind stores no sphere on disk; such a
    /// mesh fails stage 1 and is unpickable, which is what retail's null
    /// pointer would do.
    pub sphere: Option<([f32; 3], f32)>,
    pub polys: Vec<PickPoly>,
}

impl PickGeom {
    /// Reduce a parsed record to its pick geometry. A record with no drawing
    /// section has nothing to draw and so nothing to pick.
    pub fn build(g: &GfxObj) -> PickGeom {
        let Some(drawing) = &g.drawing else {
            return PickGeom {
                did: g.id,
                sphere: None,
                polys: Vec::new(),
            };
        };
        let sphere = drawing.bsp.sphere().map(|s| (s.center, s.radius));
        let mut polys = Vec::with_capacity(drawing.polygons.len());
        for p in &drawing.polygons {
            let verts: Vec<[f32; 3]> = p
                .vertex_ids
                .iter()
                .filter_map(|&i| g.vertices.get(i as usize).map(|v| v.origin))
                .collect();
            // A polygon that lost a corner to a bad index, or that is
            // degenerate, spans no plane and can be hit by nothing.
            let Some((normal, d)) = plane_of(&verts) else {
                continue;
            };
            polys.push(PickPoly {
                sides_type: p.sides_type,
                normal,
                d,
                verts,
            });
        }
        PickGeom {
            did: g.id,
            sphere,
            polys,
        }
    }
}

/// The plane through a polygon's corners — `CPolygon::make_plane`
/// (`world/envcell.md` §3.9, item ST2): [`crate::envcoll::make_plane`], the one body.
/// The winding's own orientation is kept — §3.9.5's back-face test is a sign test on
/// this normal. `None` for a degenerate polygon.
fn plane_of(verts: &[[f32; 3]]) -> Option<([f32; 3], f32)> {
    crate::envcoll::make_plane(verts)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `CSphere::sphere_intersects_ray` (§3.9.5), verbatim.
///
/// `b = −(origin−centre)·dir`, `c = |origin−centre|² − r²`, `dd = |dir|²`;
/// requires **`c > 0`** — the ray origin must be *strictly outside* the sphere,
/// so a mesh whose drawing sphere encloses the camera never registers — plus
/// `dd ≥ F_EPSILON` and a non-negative discriminant. It answers `(b−s)/dd` when
/// `b > s`, else `(b+s)/dd`.
///
/// It has **no in-front-of-origin test**: a sphere behind the viewer answers a
/// negative `t`, and only the caller's view-cone reject (§3.9.3) keeps such
/// meshes out of the loop.
// The `c > 0` and `t_sphere <= t_closestPolygon` compares are written as
// NEGATIONS deliberately: a NaN must fail them, and `c <= 0.0` / `ts > poly.t`
// are *true* only for ordered values, so the naive rewrite would let a NaN
// through. The spec's own wording is the positive form; the reject is its
// complement.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn sphere_intersects_ray(
    center: [f32; 3],
    radius: f32,
    origin: [f32; 3],
    dir: [f32; 3],
) -> Option<f32> {
    let oc = [
        origin[0] - center[0],
        origin[1] - center[1],
        origin[2] - center[2],
    ];
    let b = -dot(oc, dir);
    let c = dot(oc, oc) - radius * radius;
    let dd = dot(dir, dir);
    if !(c > 0.0) || dd < F_EPSILON {
        return None;
    }
    let disc = b * b - c * dd;
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    Some(if b > s { (b - s) / dd } else { (b + s) / dd })
}

/// `CPolygon::polygon_hits_ray` (§3.9.5): reject a **single-sided** polygon
/// (`sides_type == 0`) whose plane normal has a positive dot with the ray
/// direction (back-face), then take `Plane::compute_time_of_intersection` and
/// accept if `point_in_polygon` holds at `origin + t·dir`.
pub fn polygon_hits_ray(p: &PickPoly, origin: [f32; 3], dir: [f32; 3]) -> Option<f32> {
    let nd = dot(p.normal, dir);
    if p.sides_type == 0 && nd > 0.0 {
        return None;
    }
    // `Plane::compute_time_of_intersection`: t = −(n·o + d) / (n·dir). A ray
    // parallel to the plane never meets it.
    if nd.abs() < f32::EPSILON {
        return None;
    }
    let t = -(dot(p.normal, origin) + p.d) / nd;
    if !t.is_finite() {
        return None;
    }
    let hit = [
        origin[0] + t * dir[0],
        origin[1] + t * dir[1],
        origin[2] + t * dir[2],
    ];
    point_in_polygon(&p.verts, p.normal, hit).then_some(t)
}

/// `CPolygon::point_in_polygon` (`render/pipeline.md` §3.9) — containment of a
/// point already known to lie on the polygon's plane.
///
/// **It drops no axis, and it is ONE strict sign (A·R81).** For every edge
/// `e = v[i] − v[i−1]` — the walk is *closed and starts from the last vertex* —
/// it forms the in-plane inward normal `N × e` from the polygon's own stored
/// plane normal, and rejects when `(P − v[i−1]) · (N × e) < 0`, or when that
/// dot is NaN. Exactly on an edge counts as **inside**; a polygon with **no
/// vertices contains every point**.
///
/// Two consequences a two-axis projection cannot reproduce, and they are the
/// reason this is not a cosmetic rewrite:
///
/// - **A polygon wound clockwise about its stored normal tests as OUTSIDE
///   everywhere.** One strict sign has a handedness; a consistent-sidedness
///   test accepts either winding, so it hits back-wound polygons retail never
///   picks.
/// - **An empty vertex list is inside, not outside** — the loop simply never
///   runs. The old guard answered `false` for anything under three vertices.
///
/// (This dropped the normal's dominant axis and ran a consistent-sidedness test
/// in the surviving two until A·R81. The projection is also where a
/// near-edge-on polygon lost precision, which the 3-D form never does.)
// `!(s >= 0.0)` is written as a NEGATION for the same reason `sphere_intersects_ray`'s
// `c > 0` is: a NaN must REJECT, and `s < 0.0` is *true* only for ordered values, so
// the naive rewrite would let a NaN through as a hit.
#[allow(clippy::neg_cmp_op_on_partial_ord)]
pub fn point_in_polygon(verts: &[[f32; 3]], normal: [f32; 3], pt: [f32; 3]) -> bool {
    if verts.is_empty() {
        // No edges to reject on. The body's loop is the whole test.
        return true;
    }
    let mut prev = verts[verts.len() - 1];
    for &v in verts {
        let e = [v[0] - prev[0], v[1] - prev[1], v[2] - prev[2]];
        // The in-plane inward normal, `N × e`.
        let n = [
            normal[1] * e[2] - normal[2] * e[1],
            normal[2] * e[0] - normal[0] * e[2],
            normal[0] * e[1] - normal[1] * e[0],
        ];
        let d = [pt[0] - prev[0], pt[1] - prev[1], pt[2] - prev[2]];
        let s = d[0] * n[0] + d[1] * n[1] + d[2] * n[2];
        // `< 0` rejects, and a NaN rejects with it: `!(s >= 0.0)` is the compare
        // the image makes, not `s < 0.0`, which a NaN passes.
        if !(s >= 0.0) {
            return false;
        }
        prev = v;
    }
    true
}

/// One of `m_MouseSelectData`'s two records (§3.9.6): `{found, t, objectID,
/// partIndex}`. `found` is this being `Some`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickRecord {
    pub t: f32,
    pub object_id: u32,
    pub part_index: u32,
}

/// Take a world-space ray into one drawn part's own model space (§3.9.5).
///
/// The part's placement is `T(world.origin) · R(world.quat) · S(scale)`, so the
/// inverse is `S⁻¹ · Rᵀ` applied to the direction and to `(origin − world.origin)`.
/// `None` for a part with a zero component in its scale, which collapses the
/// model space and can be hit by nothing.
///
/// [DERIVED] §3.9.5 says the direction goes through `Frame::globaltolocalvec`
/// (rotation only) and is then multiplied by a single `1 / |gfxobj_scale|`,
/// naming no transform for the origin at all. This applies the full inverse
/// placement, component-wise, to both. The two agree exactly for a uniform
/// scale; they differ for a non-uniform one, where retail's own arithmetic is
/// what §3.9.5's "Units caution" declines to fix, and reproducing it needs the
/// exact meaning of `gfxobj_scale`.
///
/// Note what this preserves: because the same `S⁻¹·Rᵀ` divides origin and
/// direction alike, a hit at model-space parameter `t` sits at world-space
/// parameter `t` on the original unit-direction ray — so §3.9.6's cross-part
/// `t` comparisons are a true depth ordering here.
pub fn part_ray(
    world: &Frame,
    scale: [f32; 3],
    origin: [f32; 3],
    dir: [f32; 3],
) -> Option<([f32; 3], [f32; 3])> {
    if scale.iter().any(|c| c.abs() < 1e-12 || !c.is_finite()) {
        return None;
    }
    // Rᵀ·v — the transpose of `assembly::rotation_matrix`, i.e. global→local
    // (`Frame::globaltolocalvec`, `render/pipeline.md` §3.1).
    let r = crate::assembly::rotation_matrix(world.quat);
    let inv_rot = |v: [f32; 3]| {
        [
            r[0][0] * v[0] + r[1][0] * v[1] + r[2][0] * v[2],
            r[0][1] * v[0] + r[1][1] * v[1] + r[2][1] * v[2],
            r[0][2] * v[0] + r[1][2] * v[1] + r[2][2] * v[2],
        ]
    };
    let rel = [
        origin[0] - world.origin[0],
        origin[1] - world.origin[1],
        origin[2] - world.origin[2],
    ];
    let o = inv_rot(rel);
    let d = inv_rot(dir);
    Some((
        [o[0] / scale[0], o[1] / scale[1], o[2] / scale[2]],
        [d[0] / scale[0], d[1] / scale[1], d[2] / scale[2]],
    ))
}

/// `Render::m_MouseSelectData` — the two independent records the frame
/// accumulates, and the rules that resolve them (§3.9.6).
///
/// The accumulator is fed **in draw order**: [`MouseSelect::test`] must be
/// called for each drawn mesh in the order the frame draws it, because both
/// record updates are *strict*, so **a depth tie is kept by whichever mesh was
/// drawn first** — the tiebreak is draw order, not any geometric rule.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MouseSelect {
    pub sphere: Option<PickRecord>,
    pub polygon: Option<PickRecord>,
}

impl MouseSelect {
    pub fn new() -> MouseSelect {
        MouseSelect::default()
    }

    /// `Render::GfxObjUnderSelectionRay(gfxobj)` for one drawn mesh, with the
    /// ray already in that mesh's own model space.
    ///
    /// `want_polygons` is `check_curr_object_polys` — the third argument of
    /// `set_selection_cursor`, which **the mouse pick always passes true**
    /// (§3.9.1); the flag exists because other callers arm a sphere-only pick.
    ///
    /// The three steps, in this order (§3.9.6):
    ///
    /// 1. **skip the mesh entirely** unless the sphere hit *and* (no polygon
    ///    found yet **or** `t_sphere ≤ t_closestPolygon`) — the compare is
    ///    `≤`, so a tie survives the reject;
    /// 2. update the SPHERE record iff no sphere found yet **or**
    ///    `t_sphere < t_closestSphere`;
    /// 3. when the polygon pass is armed, update the POLYGON record iff no
    ///    polygon found yet **or** `t_polygon < t_closestPolygon`.
    #[allow(clippy::neg_cmp_op_on_partial_ord)]
    pub fn test(
        &mut self,
        geom: &PickGeom,
        origin: [f32; 3],
        dir: [f32; 3],
        object_id: u32,
        part_index: u32,
        want_polygons: bool,
    ) {
        let Some((center, radius)) = geom.sphere else {
            return;
        };
        let Some(ts) = sphere_intersects_ray(center, radius, origin, dir) else {
            return;
        };
        // Step 1 — the skip gate, `<=`.
        if let Some(poly) = self.polygon {
            if !(ts <= poly.t) {
                return;
            }
        }
        // Step 2 — strict.
        if self.sphere.map_or(true, |s| ts < s.t) {
            self.sphere = Some(PickRecord {
                t: ts,
                object_id,
                part_index,
            });
        }
        if !want_polygons {
            return;
        }
        // Stage 2 of the per-mesh test: **the first** polygon that hits, in
        // array order — not the nearest one within the mesh (§3.9.5).
        let Some(tp) = geom
            .polys
            .iter()
            .find_map(|p| polygon_hits_ray(p, origin, dir))
        else {
            return;
        };
        // Step 3 — strict.
        if self.polygon.map_or(true, |p| tp < p.t) {
            self.polygon = Some(PickRecord {
                t: tp,
                object_id,
                part_index,
            });
        }
    }

    /// [`MouseSelect::test`] for a **placed** part: takes the world-space ray
    /// into the part's model space ([`part_ray`]) first. This is the whole of
    /// what `RenderDeviceD3D::DrawMesh` does per mesh.
    #[allow(clippy::too_many_arguments)]
    pub fn test_part(
        &mut self,
        geom: &PickGeom,
        world: &Frame,
        scale: [f32; 3],
        origin: [f32; 3],
        dir: [f32; 3],
        object_id: u32,
        part_index: u32,
        want_polygons: bool,
    ) {
        let Some((o, d)) = part_ray(world, scale, origin, dir) else {
            return;
        };
        self.test(geom, o, d, object_id, part_index, want_polygons);
    }

    /// `Render::GetMouseSelectionObjectID()` / `GetMouseSelectionPartIndex()`
    /// (§3.9.6): the **POLYGON** record when its found flag is set, otherwise
    /// the SPHERE record masked by its own found flag, otherwise **0**.
    ///
    /// So a polygon hit beats a sphere hit **regardless of `t`** — the sphere
    /// record exists only as the fallback for a mesh whose polygons all missed
    /// (or whose polygon pass was not armed).
    pub fn answer(&self) -> Option<PickRecord> {
        self.polygon.or(self.sphere)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(z: f32, sides_type: u32) -> PickPoly {
        quad_at(0.0, z, sides_type)
    }

    /// A unit square in the z = `z` plane centred at x = `x`, wound so the
    /// normal is +Z.
    fn quad_at(x: f32, z: f32, sides_type: u32) -> PickPoly {
        let verts = vec![
            [x - 1.0, -1.0, z],
            [x + 1.0, -1.0, z],
            [x + 1.0, 1.0, z],
            [x - 1.0, 1.0, z],
        ];
        let (normal, d) = plane_of(&verts).unwrap();
        assert!(normal[2] > 0.9, "{normal:?}");
        PickPoly {
            sides_type,
            normal,
            d,
            verts,
        }
    }

    fn geom(polys: Vec<PickPoly>, center: [f32; 3], radius: f32) -> PickGeom {
        PickGeom {
            did: DataId::new(0x0100_0001),
            sphere: Some((center, radius)),
            polys,
        }
    }

    /// The ray origin must be **strictly outside** the sphere: a mesh whose
    /// drawing sphere encloses the camera never registers (§3.9.5's `c > 0`).
    #[test]
    fn a_sphere_containing_the_origin_never_registers() {
        assert_eq!(
            sphere_intersects_ray([0.0, 0.0, 0.0], 5.0, [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
            None
        );
        // …and one that does not contain it does.
        let t = sphere_intersects_ray([0.0, 0.0, 10.0], 1.0, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        assert_eq!(t, Some(9.0));
    }

    /// There is no in-front-of-origin test: a sphere behind the viewer answers
    /// a **negative** t rather than a miss (§3.9.5).
    #[test]
    fn a_sphere_behind_the_origin_answers_a_negative_t() {
        let t = sphere_intersects_ray([0.0, 0.0, -10.0], 1.0, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0])
            .unwrap();
        assert!(t < 0.0, "{t}");
    }

    /// A single-sided polygon is rejected from behind; a double-sided one is
    /// not (§3.9.5's back-face clause reads `sides_type`).
    #[test]
    fn sidedness_decides_the_back_face_reject() {
        let one = quad(5.0, 0);
        let two = quad(5.0, 1);
        // Travelling +Z at a +Z-facing plane is a back-face approach.
        let down = [0.0, 0.0, 1.0];
        assert_eq!(polygon_hits_ray(&one, [0.0, 0.0, 0.0], down), None);
        assert_eq!(polygon_hits_ray(&two, [0.0, 0.0, 0.0], down), Some(5.0));
        // From the front, both hit.
        let up = [0.0, 0.0, -1.0];
        assert_eq!(polygon_hits_ray(&one, [0.0, 0.0, 10.0], up), Some(5.0));
    }

    /// The point must be inside the polygon, not merely on its plane.
    #[test]
    fn a_ray_through_the_plane_outside_the_polygon_misses() {
        let p = quad(5.0, 1);
        assert_eq!(polygon_hits_ray(&p, [9.0, 0.0, 0.0], [0.0, 0.0, 1.0]), None);
        assert_eq!(
            polygon_hits_ray(&p, [0.5, 0.5, 0.0], [0.0, 0.0, 1.0]),
            Some(5.0)
        );
    }

    /// **A polygon hit beats a sphere hit regardless of `t`** (§3.9.6's
    /// accessor): here the sphere-only mesh is nearer and still loses.
    #[test]
    fn the_polygon_record_wins_regardless_of_depth() {
        let mut ms = MouseSelect::new();
        // Drawn first: a near mesh whose sphere is hit but whose one polygon is
        // off to the side, so it contributes a SPHERE record only.
        let near = geom(vec![quad_at(10.0, 2.0, 1)], [0.0, 0.0, 2.0], 1.5);
        ms.test(&near, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0x1111, 0, true);
        assert!(ms.sphere.is_some() && ms.polygon.is_none());
        // Drawn second: a far mesh whose polygon is hit.
        let far = geom(vec![quad(50.0, 1)], [0.0, 0.0, 50.0], 2.0);
        ms.test(&far, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0x2222, 0, true);
        assert_eq!(ms.answer().unwrap().object_id, 0x2222);
        assert!(ms.sphere.unwrap().t < ms.polygon.unwrap().t);
    }

    /// Both record updates are strict, so **a depth tie goes to the mesh drawn
    /// first** (§3.9.6). The skip gate is `<=`, so the tie still reaches the
    /// update.
    #[test]
    fn a_depth_tie_goes_to_the_first_drawn_mesh() {
        let a = geom(vec![quad(5.0, 1)], [0.0, 0.0, 5.0], 1.0);
        let b = geom(vec![quad(5.0, 1)], [0.0, 0.0, 5.0], 1.0);
        let mut ms = MouseSelect::new();
        ms.test(&a, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xAAAA, 0, true);
        ms.test(&b, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xBBBB, 0, true);
        assert_eq!(ms.answer().unwrap().object_id, 0xAAAA);
        // Drawn the other way round, the other one keeps it — the tiebreak is
        // draw order and nothing else.
        let mut ms = MouseSelect::new();
        ms.test(&b, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xBBBB, 0, true);
        ms.test(&a, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xAAAA, 0, true);
        assert_eq!(ms.answer().unwrap().object_id, 0xBBBB);
    }

    /// Step 1's skip gate: a mesh whose sphere is farther than the closest
    /// polygon is not tested at all — so it cannot even leave a sphere record.
    #[test]
    fn a_mesh_behind_the_closest_polygon_is_skipped_whole() {
        let mut ms = MouseSelect::new();
        let near = geom(vec![quad(5.0, 1)], [0.0, 0.0, 5.0], 1.0);
        ms.test(&near, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xAAAA, 0, true);
        let behind = geom(vec![quad(50.0, 1)], [0.0, 0.0, 50.0], 1.0);
        ms.test(&behind, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xBBBB, 0, true);
        assert_eq!(ms.sphere.unwrap().object_id, 0xAAAA);
        assert_eq!(ms.answer().unwrap().object_id, 0xAAAA);
    }

    /// The **first** polygon in array order wins inside one mesh, not the
    /// nearest (§3.9.5 stage 2).
    #[test]
    fn the_first_polygon_in_array_order_wins_within_a_mesh() {
        let mut ms = MouseSelect::new();
        // Far quad authored first, near quad second.
        let g = geom(vec![quad(50.0, 1), quad(5.0, 1)], [0.0, 0.0, 25.0], 20.0);
        ms.test(&g, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xAAAA, 0, true);
        assert_eq!(ms.polygon.unwrap().t, 50.0);
    }

    /// With the polygon pass unarmed the sphere record is all there is —
    /// `check_curr_object_polys` is a separate flag from `check_selection`.
    #[test]
    fn without_the_polygon_pass_only_the_sphere_record_fills() {
        let mut ms = MouseSelect::new();
        let g = geom(vec![quad(5.0, 1)], [0.0, 0.0, 5.0], 1.0);
        ms.test(&g, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xAAAA, 3, false);
        assert!(ms.polygon.is_none());
        assert_eq!(ms.answer().unwrap().part_index, 3);
    }

    /// A placed part is hit through its own inverse placement, and the `t` that
    /// comes back is the **world-space** parameter — which is what makes
    /// §3.9.6's cross-part depth compare mean anything.
    #[test]
    fn a_placed_part_is_tested_in_its_own_model_space() {
        // The mesh is a quad at model z = 0; the part is turned a quarter turn
        // about +Z (which cannot move a z-plane) and stood 30 m north.
        // Wound so the normal is +Z — which is the FRONT face for a ray
        // travelling −Z (§3.9.5 rejects a single-sided polygon whose normal has
        // a positive dot with the direction).
        let verts = vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ];
        let (normal, d) = plane_of(&verts).unwrap();
        assert!(normal[2] > 0.9, "{normal:?}");
        let g = PickGeom {
            did: DataId::new(0x0100_0003),
            sphere: Some(([0.0, 0.0, 0.0], 1.5)),
            polys: vec![PickPoly {
                sides_type: 0,
                normal,
                d,
                verts,
            }],
        };
        let world = Frame {
            origin: [0.0, 30.0, 0.0],
            quat: [
                (std::f32::consts::FRAC_PI_4).cos(),
                0.0,
                0.0,
                (std::f32::consts::FRAC_PI_4).sin(),
            ],
        };
        let mut ms = MouseSelect::new();
        // A ray from 10 m south of the part, aimed north along +Y at z = 0, is
        // PARALLEL to the quad's plane, so the polygon pass finds nothing — and
        // the mesh still answers, off its drawing sphere, at 10 − 1.5 m. That is
        // §3.9.6's fallback record doing its job, not a miss.
        ms.test_part(
            &g,
            &world,
            [1.0; 3],
            [0.0, 20.0, 0.0],
            [0.0, 1.0, 0.0],
            0xC0FF_EE00,
            2,
            true,
        );
        assert!(ms.polygon.is_none());
        assert!((ms.answer().unwrap().t - 8.5).abs() < 1e-4);
        // Aimed down at it from above, the polygon answers instead.
        let mut ms = MouseSelect::new();
        ms.test_part(
            &g,
            &world,
            [1.0; 3],
            [0.0, 30.0, 5.0],
            [0.0, 0.0, -1.0],
            0xC0FF_EE00,
            2,
            true,
        );
        let hit = ms.answer().unwrap();
        assert_eq!((hit.object_id, hit.part_index), (0xC0FF_EE00, 2));
        // 5 m above the part's own origin — the world-space distance, not a
        // model-space one.
        assert!((hit.t - 5.0).abs() < 1e-4, "{}", hit.t);
    }

    /// Scale divides origin and direction alike, so `t` stays world-space: the
    /// same part at 4× is hit at the same distance, through a bigger quad.
    #[test]
    fn a_scaled_part_keeps_a_world_space_t() {
        let g = geom(vec![quad(0.0, 1)], [0.0, 0.0, 0.0], 1.5);
        let world = Frame {
            origin: [0.0, 0.0, 0.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let mut ms = MouseSelect::new();
        ms.test_part(
            &g,
            &world,
            [4.0; 3],
            [3.5, 0.0, 9.0],
            [0.0, 0.0, -1.0],
            0xAAAA,
            0,
            true,
        );
        // x = 3.5 is outside the unit quad but inside the 4× one.
        let hit = ms.answer().unwrap();
        assert!((hit.t - 9.0).abs() < 1e-4, "{}", hit.t);
        // At unit scale the same ray misses the polygon (it is outside), and the
        // sphere is too small to catch it either.
        let mut ms = MouseSelect::new();
        ms.test_part(
            &g,
            &world,
            [1.0; 3],
            [3.5, 0.0, 9.0],
            [0.0, 0.0, -1.0],
            0xAAAA,
            0,
            true,
        );
        assert_eq!(ms.answer(), None);
    }

    /// A record with no drawing section is unpickable, and so is one whose
    /// root stores no sphere: stage 1 has nothing to test.
    #[test]
    fn a_mesh_with_no_drawing_sphere_is_never_picked() {
        let mut ms = MouseSelect::new();
        let g = PickGeom {
            did: DataId::new(0x0100_0002),
            sphere: None,
            polys: vec![quad(5.0, 1)],
        };
        ms.test(&g, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0], 0xAAAA, 0, true);
        assert_eq!(ms.answer(), None);
    }

    /// **`point_in_polygon` is ONE strict per-edge sign in 3-D, no axis dropped
    /// (`render/pipeline.md` §3.9, A·R81).** For every edge `e = v[i] − v[i−1]`
    /// — closed, starting from the LAST vertex — it forms `N × e` and rejects when
    /// `(P − v[i−1]) · (N × e) < 0`.
    ///
    /// Two things a consistent-sidedness test over a dropped axis cannot reproduce,
    /// and they are the reason this had to change:
    ///
    /// 1. **winding is handedness.** A polygon wound CLOCKWISE about its stored
    ///    normal is outside EVERYWHERE. Sidedness accepts either winding, so it hit
    ///    back-wound polygons retail never picks.
    /// 2. **an empty vertex list is INSIDE** — the loop never runs. The old guard
    ///    answered `false` for anything under three vertices.
    #[test]
    fn point_in_polygon_is_one_strict_sign_and_winding_matters() {
        let n = [0.0, 0.0, 1.0];
        // A unit square in the z = 0 plane, wound COUNTER-clockwise about +Z.
        let ccw = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ];
        assert!(
            point_in_polygon(&ccw, n, [0.5, 0.5, 0.0]),
            "the centre is in"
        );
        assert!(
            !point_in_polygon(&ccw, n, [1.5, 0.5, 0.0]),
            "outside is out"
        );
        assert!(!point_in_polygon(&ccw, n, [-0.5, 0.5, 0.0]));
        // Exactly ON an edge counts as inside: the reject is `< 0`, and a point on
        // the edge gives exactly 0.
        assert!(
            point_in_polygon(&ccw, n, [0.0, 0.5, 0.0]),
            "on an edge is in"
        );
        assert!(
            point_in_polygon(&ccw, n, [0.0, 0.0, 0.0]),
            "on a vertex is in"
        );

        // **The same square wound the other way is outside everywhere** — including
        // at its own centre. This is the whole difference from a sidedness test,
        // which would call both windings a containment.
        let cw: Vec<[f32; 3]> = ccw.iter().rev().copied().collect();
        assert!(!point_in_polygon(&cw, n, [0.5, 0.5, 0.0]), "CW is outside");

        // No vertices: every point is inside.
        assert!(point_in_polygon(&[], n, [99.0, 99.0, 99.0]));

        // No axis is dropped, so a polygon EDGE-ON to the projection plane the old
        // code would have chosen still tests exactly. This square lies in the x = 0
        // plane with normal +X; the old code dropped X and tested (y, z).
        let edge_on = [
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 1.0, 1.0],
            [0.0, 0.0, 1.0],
        ];
        let nx = [1.0, 0.0, 0.0];
        assert!(point_in_polygon(&edge_on, nx, [0.0, 0.5, 0.5]));
        assert!(!point_in_polygon(&edge_on, nx, [0.0, 1.5, 0.5]));

        // A NaN rejects rather than passing: the compare is `!(s >= 0.0)`.
        assert!(!point_in_polygon(&ccw, n, [f32::NAN, 0.5, 0.0]));
    }
}

//! **Item ST6 — a GfxObj record's collision face, in the form the walk reads.**
//!
//! `world/objects.md` §3.8.0: one `DBOCache` per record type — one GFXOBJ store — and
//! `physics/collision.md` §3.9: a part collides against its GfxObj record's own
//! `physics_bsp` (`CGfxObj` `+0x78`). The record lives in this crate's GFXOBJ store
//! ([`crate::block::MeshCache`]); the walk lives in `ac-physics`, which depends on this
//! crate and never the reverse (`client/CLAUDE.md`'s dependency direction). So the
//! record's collision face is built HERE, at the record's load, in the types the walk
//! reads — the plane, the sphere, the polygon with its plane and the BSP node — and
//! `ac-physics` names them (`pub use`) and walks the store's own copy. Until ST6 the
//! walk held a converted copy per GfxObj (`WorldLandscape::geoms`, never evicted) and
//! per door (`Door.geoms`); there is no second copy now.
//!
//! The walk's ALGORITHMS stay in `ac-physics` (as traits over these types); only the
//! data, and the geometry that needs no physics constant, is here.

use ac_dat::gfxobj::GfxObj;
use ac_types::frame::Vec3;
use ac_types::DataId;

use crate::envcoll::{gfx_physics, EnvBspNode, EnvPoly};

/// A plane `n·p + d = 0`, normal oriented upward for every surface a body stands on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub d: f32,
}

impl Plane {
    pub fn new(normal: Vec3, d: f32) -> Plane {
        Plane { normal, d }
    }

    /// The signed height of `p` over the plane.
    pub fn dist(&self, p: Vec3) -> f32 {
        self.normal.dot(p) + self.d
    }

    /// `Plane::operator==` (`physics/movement.md` §3.9.3 (b) 6, A·R479): componentwise — never a
    /// dot product or an angle — with the three normal components **inclusive** (`|ΔN| ≤
    /// F_EPSILON`) and the distance **strict** (`|Δd| < F_EPSILON`), each difference taken wider
    /// than f32 (retail's x87) on the stored f32 values. A NaN component compares unequal; the
    /// flipped plane (−N, −d) is unequal. The derived `PartialEq` is exact and is not this.
    pub fn is_equal(&self, o: &Plane) -> bool {
        let eps = f64::from(ac_types::frame::F_EPSILON);
        let d = |a: f32, b: f32| (f64::from(a) - f64::from(b)).abs();
        d(self.normal.x, o.normal.x) <= eps
            && d(self.normal.y, o.normal.y) <= eps
            && d(self.normal.z, o.normal.z) <= eps
            && d(self.d, o.d) < eps
    }

    /// The plane's own z at `(x, y)`. `None` for a vertical plane, which has none.
    pub fn z_at(&self, x: f32, y: f32) -> Option<f32> {
        if self.normal.z.abs() < 1e-6 {
            return None;
        }
        Some(-(self.normal.x * x + self.normal.y * y + self.d) / self.normal.z)
    }
}

/// A collision sphere: the scaled setup sphere of `collision.md` §3.1, or a BSP
/// node's / a GfxObj's bounding sphere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub center: Vec3,
    pub radius: f32,
}

/// A convex collision polygon: its corners in the record's own winding, and the
/// plane `make_plane` derived from them. The normal is **not** re-oriented
/// upward — the sense is what `pos_hits_sphere` and `walkable_hits_sphere` read.
#[derive(Debug, Clone, PartialEq)]
pub struct NPoly {
    pub verts: Vec<Vec3>,
    pub plane: Plane,
}

/// One `BSPNODE`, laid out as `bsp.md` §3.0 lays it out. `BSPLEAF` derives from
/// it and adds only `solid`, so a leaf's polygon list and sphere are the
/// **inherited** fields — which is why this is one struct and not an enum.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub plane: Plane,
    /// `None` on a CELL node, which carries none at all (§4).
    pub sphere: Option<Sphere>,
    /// `in_polys` — indices into the owning cell's polygon list.
    pub polys: Vec<u16>,
    pub solid: bool,
    pub leaf: bool,
    pub pos: Option<Box<Node>>,
    pub neg: Option<Box<Node>>,
}

/// **A GfxObj record's physics section** (`bsp.md` §3.0): the polygon set the tree
/// indexes, the tree, and the root's sphere — `CGfxObj::physics_sphere`, the prune
/// §3.9 applies before the walk. Built once, at the record's load, and held by the
/// GFXOBJ store; every part that names the record holds the store's `Arc`.
#[derive(Debug, Clone, PartialEq)]
pub struct PartGeom {
    pub gfx: DataId,
    pub sphere: Option<Sphere>,
    pub polys: Vec<NPoly>,
    pub bsp: Node,
    /// The physics polygons fanned to triangles in mesh space — what a door's or a
    /// creature's placed part puts on the surface (`partcoll::place_parts`). A polygon with
    /// an index outside the vertex array contributes none (`dat/gfxobj.md` §4's two
    /// broken records).
    pub tris: Vec<[[f32; 3]; 3]>,
}

/// The record's physics section, `None` when it carries none — built by the GFXOBJ
/// store at load ([`crate::block::MeshCache::physics`]).
pub fn part_geom(gfx: DataId, g: &GfxObj) -> Option<PartGeom> {
    gfx_physics(g).map(|(sphere, polys, bsp)| PartGeom {
        gfx,
        sphere: sphere.map(|s| Sphere {
            center: Vec3::new(s[0], s[1], s[2]),
            radius: s[3],
        }),
        polys: polys.iter().map(npoly).collect(),
        bsp: node(&bsp),
        tris: physics_tris(g),
    })
}

/// A record polygon (`envcoll`'s form) as the walk reads it.
pub fn npoly(p: &EnvPoly) -> NPoly {
    NPoly {
        verts: p.verts.iter().map(|v| Vec3::from_array(*v)).collect(),
        plane: Plane::new(Vec3::from_array(p.normal), p.d),
    }
}

/// A record BSP node (`envcoll`'s form) as the walk reads it.
pub fn node(n: &EnvBspNode) -> Node {
    Node {
        plane: Plane::new(Vec3::new(n.plane[0], n.plane[1], n.plane[2]), n.plane[3]),
        sphere: n.sphere.map(|s| Sphere {
            center: Vec3::new(s[0], s[1], s[2]),
            radius: s[3],
        }),
        polys: n.polys.clone(),
        solid: n.solid,
        leaf: n.is_leaf,
        pos: n.pos.as_deref().map(|c| Box::new(node(c))),
        neg: n.neg.as_deref().map(|c| Box::new(node(c))),
    }
}

fn physics_tris(g: &GfxObj) -> Vec<[[f32; 3]; 3]> {
    let Some(section) = &g.physics else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for poly in &section.polygons {
        if poly.vertex_ids.len() < 3 {
            continue;
        }
        // Two retail records ship broken indices (`dat/gfxobj.md` §4); a polygon
        // that points outside the vertex array contributes nothing rather than
        // panicking, exactly as the static path does.
        if poly
            .vertex_ids
            .iter()
            .any(|i| *i as usize >= g.vertices.len())
        {
            continue;
        }
        let p = |k: usize| g.vertices[poly.vertex_ids[k] as usize].origin;
        let a = p(0);
        for k in 1..poly.vertex_ids.len() - 1 {
            out.push([a, p(k), p(k + 1)]);
        }
    }
    out
}

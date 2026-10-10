//! The collision placement laws over an object's ONE part array (item ST7c — the
//! record's parts, `world/objects.md` §3.6): its parts' physics polygons at each part's
//! own frame, so an animated part moves them (`physics/collision.md` §3.13), and the
//! Setup's cylspheres / spheres for an object without a physics BSP.
//!
//! `collide::build_collision` bakes a static's parts into one world-space
//! triangle list at the resting pose, which is exactly right for a static: it
//! never moves, so the pose it was placed at is the pose it collides at
//! forever. A door is the opposite case. §3.13:
//!
//! > `CPhysicsPart::find_obj_collisions` collides against the **part's own
//! > `pos`**, not the object's frame. `CPartArray::UpdateParts` rewrites exactly
//! > that field every tick […] **So an opening door stops blocking because its
//! > leaf physically moves out of the sweep.**
//!
//! So the triangles have to survive in the part's own space, with the frame
//! supplied per tick by whatever is clocking the animation. That is the whole
//! difference between this module and `collide::place_static`, and it is why the
//! two exist side by side rather than one calling the other.
//!
//! **What is NOT scaled here.** [`place`] composes the part frame with the
//! object frame through [`crate::assembly::combine`], which applies the object
//! scale to the part frame's *origin* and not to the mesh vertices — the same
//! split the drawable path records (`DrawablePart::scale` is "applied at the
//! device matrix, never baked into the vertex buffer") and the same one
//! `collide::place_static` already makes for statics. `collision.md` §3.13 does
//! not say which the collision walk uses; a door's `object_scale` is 1.0 in
//! every create the spec's census covers, so the two readings do not differ for
//! the case this was built for. Recorded rather than guessed away.

use ac_dat::setup::Frame;
use ac_dat::SetupModel;

use crate::collide::{CollPoly, CollShape};
use crate::physgeom::PartGeom;

/// **`collision.md` §3.9's BSP arm over an object's ONE part array** (item ST7c —
/// `world/objects.md` §3.6: the collision walks the parts the draw composes): each part
/// that carries a physics section, at its own frame (`part->pos`, which `UpdateParts`
/// wrote) and its `gfxobj_scale.z`, puts its record's physics polygons on the surface.
///
/// `collision.md` §3.9 / §3.10.1 (items ST2, ST3; A·R415): `find_obj_collisions` hands
/// `cache_localspace_sphere` `gfxobj_scale.z` ALONE and the mover's spheres are divided by
/// it in the part frame — the same as placing the part's polygons multiplied, uniformly,
/// by that one component (a per-axis `default_scale` scales the drawn mesh per axis, the
/// BSP test by z only).
pub fn place_parts<'a>(
    parts: impl IntoIterator<Item = (Frame, f32, &'a PartGeom)>,
    out: &mut Vec<CollShape>,
) {
    for (world, gz, geom) in parts {
        let sc = |v: [f32; 3]| [v[0] * gz, v[1] * gz, v[2] * gz];
        for t in &geom.tris {
            let a = place_point(&world, sc(t[0]));
            let b = place_point(&world, sc(t[1]));
            let c = place_point(&world, sc(t[2]));
            if let Some(p) = CollPoly::new(a, b, c) {
                out.push(CollShape::Poly(p));
            }
        }
    }
}

/// **§3.9's arm for an object WITHOUT `HAS_PHYSICS_BSP_PS`**: the Setup's own
/// cylspheres, else its spheres, at the object's frame and `m_scale`. `collision.md`
/// §3.9 / §3.8.1's A/B (A·R129): the cylsphere and sphere arms are handed `m_scale` —
/// five `FMUL`s before `collides_with_sphere` — so the target is placed SCALED (the
/// registration arm alone is unscaled). Nothing animates them.
pub fn place_setup_shapes(
    setup: &SetupModel,
    object: &Frame,
    scale: [f32; 3],
    out: &mut Vec<CollShape>,
) {
    for s in &setup_shapes(setup) {
        out.push(place_shape(object, scale, s));
    }
}

/// Does the Setup carry §3.9's non-BSP arm (a cylsphere or a sphere)?
pub fn setup_has_shapes(setup: &SetupModel) -> bool {
    !setup.cylspheres.is_empty() || !setup.spheres.is_empty()
}

/// The Setup's cylspheres, else its spheres, object-local.
fn setup_shapes(s: &SetupModel) -> Vec<CollShape> {
    if !s.cylspheres.is_empty() {
        s.cylspheres
            .iter()
            .map(|c| CollShape::Cyl {
                low_pt: c.low_pt,
                radius: c.radius,
                height: c.height,
                // Object-local: the identity; `place_shape` gives it the
                // object's own frame.
                quat: [1.0, 0.0, 0.0, 0.0],
            })
            .collect()
    } else {
        s.spheres
            .iter()
            .map(|sp| CollShape::Sphere {
                center: sp.center,
                radius: sp.radius,
            })
            .collect()
    }
}

fn place_point(f: &Frame, p: [f32; 3]) -> [f32; 3] {
    let r = crate::assembly::rotate(f.quat, p);
    [r[0] + f.origin[0], r[1] + f.origin[1], r[2] + f.origin[2]]
}

fn place_shape(f: &Frame, scale: [f32; 3], s: &CollShape) -> CollShape {
    let sc = |p: [f32; 3]| [p[0] * scale[0], p[1] * scale[1], p[2] * scale[2]];
    match s {
        CollShape::Sphere { center, radius } => CollShape::Sphere {
            center: place_point(f, sc(*center)),
            radius: *radius * scale[0],
        },
        CollShape::Cyl {
            low_pt,
            radius,
            height,
            ..
        } => CollShape::Cyl {
            low_pt: place_point(f, sc(*low_pt)),
            radius: *radius * scale[0],
            height: *height * scale[2],
            // The rest shape is object-local (identity), so the placed
            // rotation is the object's frame — `localspace_pos` (U54).
            quat: f.quat,
        },
        CollShape::Poly(p) => CollShape::Poly(
            CollPoly::new(
                place_point(f, p.verts[0]),
                place_point(f, p.verts[1]),
                place_point(f, p.verts[2]),
            )
            .unwrap_or(*p),
        ),
    }
}

#[cfg(test)]
mod tests;

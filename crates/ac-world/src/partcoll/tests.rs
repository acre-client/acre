//! The collision placement laws — the property that matters is that the
//! triangles MOVE with the part frame, which is `collision.md` §3.13's whole
//! mechanism for an opening door.

use super::*;
use crate::assembly::combine;
use crate::collide::CollShape;
use crate::physgeom::{Node, Plane};
use std::sync::Arc;

fn frame(origin: [f32; 3], quat: [f32; 4]) -> Frame {
    Frame { origin, quat }
}

const IDENT: [f32; 4] = [1.0, 0.0, 0.0, 0.0];

/// A Setup record with no parts and no shapes — the SETUP store's record a
/// test array points at.
fn setup(id: u32) -> SetupModel {
    let zero = ac_dat::gfxobj::Sphere {
        center: [0.0; 3],
        radius: 0.0,
    };
    SetupModel {
        id: ac_types::DataId(id),
        flags: 0,
        parts: vec![],
        parent_index: None,
        default_scale: None,
        holding_locations: vec![],
        connection_points: vec![],
        placement_frames: vec![],
        cylspheres: vec![],
        spheres: vec![],
        height: 0.0,
        radius: 0.0,
        step_up_height: 0.0,
        step_down_height: 0.0,
        sorting_sphere: zero,
        selection_sphere: zero,
        lights: vec![],
        default_anim: None,
        default_script: None,
        default_mtable: None,
        default_stable: None,
        default_phstable: None,
    }
}

/// A GFXOBJ record's physics section carrying `tris` (an empty tree: these tests
/// read the triangles only).
fn geom(gfx: u32, tris: Vec<[[f32; 3]; 3]>) -> Arc<PartGeom> {
    Arc::new(PartGeom {
        gfx: ac_types::DataId(gfx),
        sphere: None,
        polys: vec![],
        bsp: Node {
            plane: Plane::new(ac_types::frame::Vec3::ZERO, 0.0),
            sphere: None,
            polys: vec![],
            solid: false,
            leaf: true,
            pos: None,
            neg: None,
        },
        tris,
    })
}

/// A leaf whose polygon is a unit triangle in the XY plane at z = 0, offset a metre
/// out along +X in part space.
fn leaf() -> Arc<PartGeom> {
    geom(
        0x0100_0001,
        vec![[[1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, 1.0, 0.0]]],
    )
}

fn poly_verts(s: &CollShape) -> [[f32; 3]; 3] {
    match s {
        CollShape::Poly(p) => p.verts,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_part_frame_places_the_triangles() {
    let g = leaf();
    let mut out = Vec::new();
    place_parts([(frame([10.0, 20.0, 5.0], IDENT), 1.0, &*g)], &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(poly_verts(&out[0])[0], [11.0, 20.0, 5.0]);
}

#[test]
fn a_moved_part_frame_moves_the_geometry_and_nothing_else_has_to_change() {
    // §3.13: "an opening door stops blocking because its leaf physically moves
    // out of the sweep". The object frame is fixed; only the PART frame moves.
    let g = leaf();
    let object = frame([10.0, 20.0, 5.0], IDENT);
    let rest = combine(&object, &frame([0.0, 0.0, 0.0], IDENT), [1.0; 3]);
    let mut at_rest = Vec::new();
    place_parts([(rest, 1.0, &*g)], &mut at_rest);
    // A quarter turn about +Z, applied to the part.
    let s = std::f32::consts::FRAC_1_SQRT_2;
    let swung = combine(&object, &frame([0.0, 0.0, 0.0], [s, 0.0, 0.0, s]), [1.0; 3]);
    let mut open = Vec::new();
    place_parts([(swung, 1.0, &*g)], &mut open);
    let a = poly_verts(&at_rest[0])[0];
    let b = poly_verts(&open[0])[0];
    assert!((a[0] - 11.0).abs() < 1e-5 && (a[1] - 20.0).abs() < 1e-5);
    // The same vertex is now a metre along +Y instead of +X — the leaf has
    // swung out of where it was.
    assert!((b[0] - 10.0).abs() < 1e-5, "{b:?}");
    assert!((b[1] - 21.0).abs() < 1e-5, "{b:?}");
}

#[test]
fn a_part_with_no_physics_polygons_contributes_nothing() {
    let g = geom(0x0100_0002, vec![]);
    let mut out = Vec::new();
    place_parts([(frame([0.0, 0.0, 0.0], IDENT), 1.0, &*g)], &mut out);
    assert!(out.is_empty());
}

#[test]
fn the_setup_fallback_shapes_are_placed_at_the_object_frame() {
    // §3.9's other arm: no HAS_PHYSICS_BSP_PS, so the Setup's own cylspheres
    // stand in. Nothing animates them.
    let mut s = setup(0x0200_0002);
    s.cylspheres = vec![ac_dat::setup::CylSphere {
        low_pt: [0.0, 0.0, 0.0],
        radius: 0.5,
        height: 2.0,
    }];
    assert!(setup_has_shapes(&s));
    let mut out = Vec::new();
    place_setup_shapes(&s, &frame([3.0, 4.0, 5.0], IDENT), [1.0; 3], &mut out);
    match out.as_slice() {
        [CollShape::Cyl { low_pt, .. }] => assert_eq!(*low_pt, [3.0, 4.0, 5.0]),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_setup_with_only_a_sphere_places_the_sphere() {
    let mut s = setup(0x0200_0001);
    assert!(!setup_has_shapes(&s));
    s.spheres = vec![ac_dat::gfxobj::Sphere {
        center: [0.0, 0.0, 0.994],
        radius: 0.994,
    }];
    let mut out = Vec::new();
    place_setup_shapes(&s, &frame([0.0, 0.0, 0.0], IDENT), [1.0; 3], &mut out);
    assert_eq!(out.len(), 1);
}

//! **Every server-placed object on the collision surface** — `collision.md`
//! §3.15 (A·R204): *there is no creature path*. A creature, a lifestone, a
//! forge, an NPC, another player and the local player's own body are shadow
//! objects in their cells exactly as a door is (§3.13), reached by the one
//! `CObjCell::find_obj_collisions` loop with §3.15.1's three skips and
//! nothing else. Until item CO2 the only registry feeding that loop was
//! `acre::doors`, which admits `BF_DOOR` alone — so 42 of the 44 objects
//! at the Drudge Hideout fight, and the lifestone, the forge and every NPC in
//! Holtburg, were never on the list at all (`cargo xtask object-collision`).
//!
//! This module is the bookkeeping for the NON-door objects: each object's ONE
//! part array — its RECORD (`App::dyn_records`, `world/objects.md` §3.6; item
//! ST7c) — placed at the object's current pose — for a tracked creature the pose its own
//! motion sim holds this tick, for anything else the directory's — and the
//! weenie's five predicates off the create (§3.15.3). Doors keep their own
//! module because their geometry is ANIMATED (§3.13's swing); the two lists
//! are merged into one `set_dynamics` and the walk never learns which module
//! an entry came from.

use crate::scene::DynRecord;
use ac_dat::setup::Frame;
use ac_physics::collide::{DynObject, Shape, Sphere, Weenie};
use ac_types::position::Position;

/// One object as the tick sees it: the create's words and its current pose.
#[derive(Debug, Clone)]
pub struct Shadow {
    pub id: u32,
    /// `PhysicsDesc.state` — the whole word (§3.13/§3.15.2 read its bits).
    pub state: u32,
    pub weenie: Weenie,
    /// `PhysicsDesc.parent` present — §3.15.1's second skip.
    pub parent: bool,
    pub cell: u32,
    pub frame: Frame,
    pub scale: f32,
    pub setup: Option<u32>,
}

/// The objects that resolved to no geometry. (Item ST5: no per-Setup map — each
/// object's part array is its own, `play::world::ShadowReg::parts`.)
#[derive(Debug, Default)]
pub struct Shadows {
    /// Objects whose Setup put nothing on the surface — counted, not retried
    /// every tick.
    pub without_geometry: usize,
    /// **SABOTAGE (`parity object-collision` [g]) — the pre-CO2 registry:**
    /// only `acre::doors` (`BF_DOOR` admits) feeds the shadow list and
    /// this module lists nothing, so the lifestone, the forge, every NPC and
    /// every creature are walked through. Never set in production.
    pub pre_co2_doors_only: bool,
}

impl Shadows {
    pub fn new() -> Shadows {
        Shadows::default()
    }

    /// The shadow-list entry for one object — §3.9's arm by the create's
    /// word: `HAS_PHYSICS_BSP_PS` → its parts' physics polygons, else the Setup's
    /// cylspheres, else its spheres, SCALED (`CCylSphere::intersects_sphere(pos, scale,
    /// …)`); `None` when it has no record or no geometry (§3.15.2 row 6d: no collision).
    ///
    /// **Item ST7c:** `rec` is the OBJECT's record — its ONE part array
    /// (`world/objects.md` §3.6): its parts as `UpdateParts` last composed them, carried
    /// rigidly from the record's frame to the body's frame this sweep (`sh.frame`), and
    /// its Setup's shapes.
    pub fn dyn_object(&self, rec: Option<&DynRecord>, sh: &Shadow) -> Option<DynObject> {
        if self.pre_co2_doors_only {
            return None;
        }
        let rec = rec?;
        let has_bsp = sh.state & ac_physics::collide::dyn_state::HAS_PHYSICS_BSP != 0;
        if !rec.collides(has_bsp) {
            return None;
        }
        let mut placed = Vec::new();
        let from = rec.frame();
        rec.place_collision(has_bsp, &sh.frame, sh.scale, Some(&from), &mut placed);
        let shapes: Vec<Shape> = placed.iter().map(shape_of).collect();
        if shapes.is_empty() {
            return None;
        }
        Some(DynObject {
            id: sh.id,
            weenie: sh.weenie,
            parent: sh.parent,
            state: sh.state,
            shapes,
        })
    }

    /// The local player's own body on the list — his Setup's spheres at his live
    /// position — so a creature's walk stops at HIM (§3.15.6: the ring). His own
    /// transition skips it by id (§3.15.1's third skip).
    ///
    /// **Item PB3** — `collision.md` §3.1: *"the object's setup supplies a sphere list
    /// (≤ 2 used) … scaled by `m_scale`"* — the same Setup his registration reads, through
    /// the one body builder ([`crate::bodies::body_of`]), never a hard-coded pair.
    pub fn player(
        id: u32,
        weenie: Weenie,
        pos: &Position,
        setup: Option<&ac_dat::setup::SetupModel>,
        scale: f32,
    ) -> DynObject {
        let body = crate::bodies::body_of(setup, scale);
        DynObject {
            id,
            weenie,
            parent: false,
            state: 0,
            shapes: body
                .spheres
                .iter()
                .map(|s| {
                    Shape::Sphere(Sphere {
                        center: pos.frame.origin + pos.frame.local_to_global_vec(s.center),
                        radius: s.radius,
                    })
                })
                .collect(),
        }
    }
}

/// `ac_world`'s shape vocabulary into `ac_physics`' — the same conversion the
/// door module makes, kept beside it rather than shared because `ac-physics`
/// must not learn `ac-world`'s types.
pub(crate) fn shape_of(s: &ac_world::collide::CollShape) -> Shape {
    use ac_world::collide::CollShape;
    match s {
        CollShape::Sphere { center, radius } => Shape::Sphere(Sphere {
            center: glam::Vec3::from_array(*center),
            radius: *radius,
        }),
        CollShape::Cyl {
            low_pt,
            radius,
            height,
            quat,
        } => Shape::Cyl {
            low_pt: glam::Vec3::from_array(*low_pt),
            radius: *radius,
            height: *height,
            // `ac_world`'s quaternion is (w, x, y, z).
            rot: glam::Quat::from_xyzw(quat[1], quat[2], quat[3], quat[0]),
        },
        CollShape::Poly(p) => Shape::Poly(ac_physics::collide::Poly {
            verts: p.verts.map(glam::Vec3::from_array),
            plane: ac_physics::collide::Plane::new(glam::Vec3::from_array(p.normal), p.d),
        }),
    }
}

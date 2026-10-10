//! Collision: gravity, the ground-contact law, and the transition machine.
//!
//! Implemented from `specs/physics/collision.md` — §3.2 (gravity, integration,
//! friction, rest), §3.3–§3.4 (the transition machine and its stepping loop), §3.5
//! (the terrain contact law and water), §3.6 (the walkable gates, step-down/step-up,
//! the slide family), §3.7 (validate/adopt, contact bits, landing, bounce), §3.8
//! (outdoor cell transition), §3.9 (statics), §3.10 (insertion) and §3.11 (jump and
//! landing wiring).
//!
//! # The shape of it
//!
//! Every physics step produces a *candidate* frame — animation offset plus the
//! ballistic integration — and [`transition::Transition`] walks the offset from the old
//! position to the candidate in **sphere-radius-sized steps**, inserting the body's
//! spheres into every touched cell. Each cell contributes collisions: an outdoor
//! landcell tests its two terrain triangles ([`LandCell::terrain_poly`]) through
//! [`transition::Transition::validate_walkable`] — the contact law — and then its
//! statics. The result is a contact plane (or none), which decides the object's
//! `CONTACT` / `ON_WALKABLE` bits, which decide whether gravity is on.
//!
//! # The two laws worth reading before touching anything here
//!
//! * **Standing puts the first sphere's bottom exactly on the plane.** For the player
//!   body that is `origin_z = plane_z + 0.005` — the sphere bottom is 5 mm *below* the
//!   origin (§3.1/§3.5). A client that puts the origin on the plane is 5 mm off from
//!   every retail position, which is measurable and is measured (`phys-ground` C1).
//! * **`floor_z` is a shipped bug and must be reproduced.** A surface is walkable iff
//!   `N.z ≥ cos(3437.746770784939 rad) = 0.6641741` (≈ 48.4°). The original source
//!   meant `cos(60°)` and multiplied by 180/π instead of dividing. Hardcode the value,
//!   never `cos(60°)` (§3.6/§4).
//!
//! # Scope
//!
//! Terrain and statics, outdoors; indoor `CEnvCell` collision since B.8; and, since
//! A·R102, **one dynamic object in the body's path** — [`DynObject`] and §3.13's
//! three-arm state table, scoped to the case that matters first, a closed door.
//! **Not** here, and deliberately (`collision.md` §5, NARROWED and not ticked):
//! the BSP tree walk inside a static's physics section (its *polygons* are tested
//! directly, which is the same surface for the standing and step-down purposes §3.9
//! pins), creature-vs-creature and player-vs-creature dynamics beyond §3.13's two
//! gates, missile semantics, and the `ObjCollisionProfile` payloads. (The
//! `ethereal_check_for_collisions` retry cadence IS built — `acre::doors`, §3.13.1
//! step 5's `CHECK_ETHEREAL_TS` — over [`placement_collides`] here, item DS1.) Where this module reads more into
//! the spec than the spec states, the comment says DERIVED and names the alternative
//! that was rejected.

use ac_types::frame::Frame;
use glam::{Quat, Vec3};

pub mod ballistic;
pub mod bsp;
pub mod doors;
pub mod registration;
pub mod transition;
mod world;

pub use bsp::NPolyWalk;
pub use transition::{Transition, TransitionResult, TransitionState};
pub use world::{block_owner, cell_owner, frame_of, WorldLandscape};

/// The constants §3.2/§3.5/§3.6/§3.10 name. Every one of them is asserted against the
/// spec's own value by the `phys-ground` parity check's [A] group.
pub mod consts {
    /// `PhysicsGlobals::gravity` (§3.2).
    pub const GRAVITY: f32 = -9.8;
    /// The hard velocity cap `set_velocity` applies (§3.2).
    pub const MAX_VELOCITY: f32 = 50.0;
    /// `small_velocity` — the rest cut, and the "escaping the ground" friction gate.
    pub const SMALL_VELOCITY: f32 = 0.25;
    /// `PhysicsGlobals::floor_z` = `cos(3437.746770784939 rad)` (§3.6). **The
    /// radians/degrees bug is the shipped behaviour**: the value, not `cos(60°)`.
    pub const FLOOR_Z: f32 = 0.664_174_15;
    /// The *landing* allowance — anything less vertical than ≈ 85° can stop a fall,
    /// even though only `FLOOR_Z` can hold a stand (§3.6).
    pub const Z_FOR_LANDING: f32 = 0.0871557;
    /// `DEFAULT_FRICTION` / `DEFAULT_ELASTICITY` (§3.1).
    pub const DEFAULT_FRICTION: f32 = 0.95;
    pub const DEFAULT_ELASTICITY: f32 = 0.05;
    /// The sledding gates (§3.2): full stop below 1.25 m/s, icy slide above 2.5 m/s on
    /// a slope flatter than `cos 10°`.
    pub const SLED_STOP_SPEED_SQ: f32 = 1.5625;
    pub const SLED_FAST_SPEED_SQ: f32 = 6.25;
    pub const SLED_SLOPE_GATE: f32 = 0.984_807_7;
    pub const SLED_FAST_FRICTION: f32 = 0.2;
    /// `TRANSITIONAL_PERCENT_OF_RADIUS` — the sweep's step length, in radii (§3.4).
    pub const TRANSITIONAL_PERCENT_OF_RADIUS: f32 = 1.0;
    /// The three retail water depths (§3.5): entirely-water cell, a water corner
    /// vertex, a solid corner vertex.
    pub const WATER_DEPTH_ENTIRELY: f32 = 0.9;
    pub const WATER_DEPTH_WATER: f32 = 0.45;
    pub const WATER_DEPTH_SOLID: f32 = 0.1;
    /// The step-down height a *falling* body probes with (§3.4).
    pub const FALLING_STEP_DOWN: f32 = 0.04;
    /// `DEFAULT_ALLOWED_SLIDE` (§3.10; item RC2). `CheckPositionInternal`'s clamp
    /// is ONE-SIDED (§3.10's CONTRADICTION, `remote-objects.md` §7 item 1):
    /// `found.x − requested.x ≥ 0.05` or `found.y − requested.y ≥ 0.05` fails, any
    /// −x / −y displacement passes, z is never tested, a changed cell fails — and
    /// only a `SetPosition` WITHOUT `SLIDE` meets it. Every placement in this client
    /// is a `SLIDE` one (the create's `enter_world(1)`, the blip, the re-place of an
    /// unplaced object, a body's `place`), so nothing here applies it.
    pub const DEFAULT_ALLOWED_SLIDE: f32 = 0.05;
    /// The default step heights of a setup-less object (§3.1).
    pub const DEFAULT_STEP_HEIGHT: f32 = 0.01;
}

pub use ac_types::frame::F_EPSILON;

/// A plane `n·p + d = 0` and a collision sphere — **item ST6:** the types the GFXOBJ
/// record's collision face is built in (`ac_world::physgeom`), so the walk reads the
/// store's own copy.
pub use ac_world::physgeom::{Plane, Sphere};

/// §3.6: `is_valid_walkable` over the record's plane (item ST6).
pub trait PlaneWalk {
    /// Can a body *stand* on this surface?
    fn is_walkable(&self) -> bool;
}

impl PlaneWalk for Plane {
    fn is_walkable(&self) -> bool {
        self.normal.z >= consts::FLOOR_Z
    }
}

/// A collision triangle with its plane — a terrain polygon or a static's physics
/// polygon (§3.5/§3.9).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Poly {
    pub verts: [Vec3; 3],
    pub plane: Plane,
}

impl Poly {
    /// `CPolygon::point_in_poly2D` (§3.5): the XY half-plane test that picks which of a
    /// cell's two triangles owns a point. Winding-agnostic, because the plane's normal
    /// is oriented upward rather than by winding.
    pub fn contains_xy(&self, x: f32, y: f32) -> bool {
        let side = |a: Vec3, b: Vec3| (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x);
        let s = [
            side(self.verts[0], self.verts[1]),
            side(self.verts[1], self.verts[2]),
            side(self.verts[2], self.verts[0]),
        ];
        const EPS: f32 = 1e-4;
        s.iter().all(|v| *v >= -EPS) || s.iter().all(|v| *v <= EPS)
    }

    /// **`CPolygon::point_in_poly2D(p, POSITIVE)`** (`collision.md` §3.8, A·R432; item PE1): the
    /// edges walked `v0→v[n−1]`, `v[n−1]→v[n−2]`, …, `v1→v0` (`a` the previous vertex, `b` this
    /// one), `s = (a.y − b.y)(p.x − b.x) + (b.x − a.x)(p.y − b.y)`, rejected ONLY on `s > 0` —
    /// no epsilon, inclusive on every edge and vertex (an unordered compare passes). The land
    /// triangles keep `world/cells.md` §3.3's stored order, which this sign assumes.
    pub fn point_in_poly2d_positive(&self, x: f32, y: f32) -> bool {
        let [v0, v1, v2] = self.verts;
        [(v0, v2), (v2, v1), (v1, v0)].iter().all(|(a, b)| {
            let s = (a.y - b.y) * (x - b.x) + (b.x - a.x) * (y - b.y);
            s.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater)
        })
    }

    /// The closest point of the triangle to `p` — the sphere test's workhorse.
    pub fn closest_point(&self, p: Vec3) -> Vec3 {
        let [a, b, c] = self.verts;
        let ab = b - a;
        let ac = c - a;
        let ap = p - a;
        let d1 = ab.dot(ap);
        let d2 = ac.dot(ap);
        if d1 <= 0.0 && d2 <= 0.0 {
            return a;
        }
        let bp = p - b;
        let d3 = ab.dot(bp);
        let d4 = ac.dot(bp);
        if d3 >= 0.0 && d4 <= d3 {
            return b;
        }
        let vc = d1 * d4 - d3 * d2;
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let v = d1 / (d1 - d3);
            return a + ab * v;
        }
        let cp = p - c;
        let d5 = ab.dot(cp);
        let d6 = ac.dot(cp);
        if d6 >= 0.0 && d5 <= d6 {
            return c;
        }
        let vb = d5 * d2 - d1 * d6;
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let w = d2 / (d2 - d6);
            return a + ac * w;
        }
        let va = d3 * d6 - d5 * d4;
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
            return b + (c - b) * w;
        }
        let denom = 1.0 / (va + vb + vc);
        a + ab * (vb * denom) + ac * (vc * denom)
    }

    /// `CPolygon::polygon_hits_sphere_slow_but_sure` for a static's triangle —
    /// the same `r − F_EPSILON` band [`bsp::NPoly::hits_sphere`] uses, through
    /// the same [`bsp::band_hit`] so the two cannot drift (`bsp.md` §3.7,
    /// A·R107).
    pub fn hits_sphere(&self, s: &Sphere) -> bool {
        bsp::band_hit(self.closest_point(s.center) - s.center, s.radius)
    }

    /// `CPolygon::check_small_walkable` for a static's triangle — `bsp.md`
    /// §3.7.1's footprint test with the `r/2` in-plane slack, through the same
    /// [`bsp::footprint_inside`] the cell BSP's polygons use.
    ///
    /// Reached by `collision.md` §3.6's confirmation probe, which runs over
    /// **every touched cell AND static**: a room's stairs are statics, so a
    /// footprint test that only knew about cell geometry would confirm nothing
    /// indoors.
    pub fn check_small_walkable(&self, s: &Sphere, up: Vec3) -> bool {
        bsp::footprint_inside(&self.verts, self.plane, s, up, s.radius * s.radius * 0.25)
    }
}

/// A static's collision geometry (§3.9's three cases).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Sphere(Sphere),
    /// A setup cylsphere: radius `r`, standing on `low_pt`, `height` tall —
    /// and `rot`, the TARGET object's own frame rotation (`collision.md`
    /// §3.9.1's `localspace_pos`, cached by `cache_localspace_sphere`), which
    /// the climb arm rotates its normal through (`localtoglobalvec`) before
    /// `CTransition::step_up` (item LG2, U54). Identity for an unrotated
    /// static; the door's and a creature's current heading otherwise.
    Cyl {
        low_pt: Vec3,
        radius: f32,
        height: f32,
        rot: Quat,
    },
    Poly(Poly),
}

impl DynObject {
    /// Move the object's sphere and cylsphere shapes by `d` (item CO5's
    /// same-tick overlay). A `Poly` shape is left where it is: no creature
    /// carries one, and nothing the queue moves does.
    pub fn translate(&mut self, d: Vec3) {
        for sh in self.shapes.iter_mut() {
            match sh {
                Shape::Sphere(sp) => sp.center += d,
                Shape::Cyl { low_pt, .. } => *low_pt += d,
                Shape::Poly(_) => {}
            }
        }
    }
}

impl Shape {
    /// Does `s` overlap this shape? The same three tests
    /// `Transition::dyn_shape_collision` runs for a dynamic object, as a
    /// question rather than a verdict. (Item DS1: the door re-solidify probe no longer
    /// asks this — it is [`placement_collides`], `collision.md` §3.13.2's PLACEMENT
    /// test against the door's part BSPs.)
    pub fn overlaps(&self, s: &Sphere) -> bool {
        match self {
            Shape::Poly(p) => {
                (s.center - p.closest_point(s.center)).length() < s.radius - F_EPSILON
            }
            Shape::Sphere(t) => (s.center - t.center).length() < s.radius + t.radius - F_EPSILON,
            Shape::Cyl {
                low_pt,
                radius,
                height,
                ..
            } => {
                if s.center.z + s.radius <= low_pt.z || s.center.z - s.radius >= low_pt.z + height {
                    return false;
                }
                let d = Vec3::new(s.center.x - low_pt.x, s.center.y - low_pt.y, 0.0);
                d.length() < s.radius + radius - F_EPSILON
            }
        }
    }
}

/// **A weenie's five one-line predicates** (`collision.md` §3.15.3): what
/// `FindObjCollisions` asks of the TARGET and `OBJECTINFO::init` of the
/// MOVER. A door, a chest and a lifestone answer no to all five; a creature
/// `IsCreature`; a player `IsPlayer` (+ PK/PK-lite/impenetrable from its
/// `PublicWeenieDesc._bitfield`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Weenie {
    /// `IsCreature()` — `InqType() & TYPE_CREATURE (0x10)`.
    pub creature: bool,
    /// `IsPlayer()` — `_bitfield & BF_PLAYER (0x8)`.
    pub player: bool,
    /// `IsImpenetrable()` — `_bitfield & BF_FREE_PKSTATUS (0x200000)`.
    pub impenetrable: bool,
    /// `IsPK()` — `_bitfield & BF_PLAYER_KILLER (0x20)`.
    pub pk: bool,
    /// `IsPKLite()` — `_bitfield & BF_PKLITE_PKSTATUS (0x2000000)`.
    pub pklite: bool,
}

impl Weenie {
    /// `PublicWeenieDesc._bitfield` bits, as §3.15.3's table names them.
    pub const BF_PLAYER: u32 = 0x8;
    pub const BF_PLAYER_KILLER: u32 = 0x20;
    pub const BF_FREE_PKSTATUS: u32 = 0x20_0000;
    pub const BF_PKLITE_PKSTATUS: u32 = 0x200_0000;
    /// `ITEM_TYPE::TYPE_CREATURE`.
    pub const TYPE_CREATURE: u32 = 0x10;

    /// The five predicates off a create's `_bitfield` and `object_type`.
    pub fn from_create(bitfield: u32, object_type: u32) -> Weenie {
        Weenie {
            creature: object_type & Self::TYPE_CREATURE != 0,
            player: bitfield & Self::BF_PLAYER != 0,
            impenetrable: bitfield & Self::BF_FREE_PKSTATUS != 0,
            pk: bitfield & Self::BF_PLAYER_KILLER != 0,
            pklite: bitfield & Self::BF_PKLITE_PKSTATUS != 0,
        }
    }
}

/// **A dynamic object in the body's path** — `collision.md` §3.13.
///
/// There is no door path in retail and there is none here: a door is an
/// ordinary non-`STATIC_PS` object sitting in its cell's shadow-object list
/// exactly like a landblock static, reached on §3.9's same one loop. What makes
/// it behave like a door is entirely §3.13's three-arm table over its own
/// `PhysicsState` word, which is why this type carries the *word* and not a
/// "kind".
///
/// `shapes` is the object's collision geometry **already placed in the cell's
/// block frame at its CURRENT pose**. §3.13:
///
/// > `CPhysicsPart::find_obj_collisions` collides against the **part's own
/// > `pos`** […] `CPartArray::UpdateParts` rewrites exactly that field every
/// > tick […] **So an opening door stops blocking because its leaf physically
/// > moves out of the sweep.**
///
/// So the caller rebuilds these each tick from the animation
/// (`ac_world::seq` + `ac_world::animpose` + `ac_world::partcoll::place_parts`), and
/// this crate never learns that an animation exists. That is the same division
/// `Landscape` already makes for terrain: geometry in, verdict out.
#[derive(Debug, Clone, PartialEq)]
pub struct DynObject {
    /// The object id, so a caller can say WHAT stopped the body — and so the
    /// mover can skip ITSELF (§3.15.1's third skip).
    pub id: u32,
    /// The target's weenie, as §3.15.2–§3.15.4 read it: `IsCreature()`,
    /// `IsPlayer()`, `IsImpenetrable()`, `IsPK()`, `IsPKLite()`.
    pub weenie: Weenie,
    /// `obj->parent != 0` — a held, wielded or worn thing never collides on
    /// its own (§3.15.1's second skip).
    pub parent: bool,
    /// The object's `PhysicsState` word AS THE OBJECT HOLDS IT NOW. §3.13's
    /// table reads `ETHEREAL_PS 0x4` and `IGNORE_COLLISIONS_PS 0x10`. A door's
    /// word never changes over the wire after its create (`messages-inbound.md`
    /// §3.7.11) — but its swing sets and clears `ETHEREAL_PS` locally
    /// (§3.13.1's `EtherealHook`), and THAT is what lets a body through: the
    /// caller hands in the create's word with the swing's bit applied.
    pub state: u32,
    /// The current collision geometry, in the block frame of `cell`.
    pub shapes: Vec<Shape>,
}

/// The `PhysicsState` bits §3.13's three-arm table reads.
pub mod dyn_state {
    /// `ETHEREAL_PS`.
    pub const ETHEREAL: u32 = 0x4;
    /// `IGNORE_COLLISIONS_PS`.
    pub const IGNORE_COLLISIONS: u32 = 0x10;
    /// `STATIC_PS` — the bit that sends the recording tail to
    /// `collided_with_environment` instead of `add_object`. A dynamic object
    /// does not carry it, by definition; it is named so the split is legible.
    pub const STATIC: u32 = 0x1;
    /// `HAS_PHYSICS_BSP_PS` — §3.9's dispatch key. Set: the target collides
    /// through its parts' physics BSPs and **nothing else**; clear: through the
    /// Setup's cylspheres, else its spheres, else nothing. Every retail door
    /// create carries it (`messages-inbound.md` §3.7.11), so a door whose
    /// parts have no physics section collides with nothing at all — its Setup
    /// sphere is the arm the bit skips.
    pub const HAS_PHYSICS_BSP: u32 = 0x10000;
    /// `MISSILE_PS` — §3.15.2 row 5: a missile target is `is_creature` for
    /// the sphere arm's two short-circuits (nothing stands on it).
    pub const MISSILE: u32 = 0x200;
}

impl DynObject {
    /// §3.13 row 1: `ETHEREAL_PS ∧ IGNORE_COLLISIONS_PS` returns `OK_TS`
    /// **before touching any geometry**.
    ///
    /// The order is the code's — `test al,4` / JZ past the pair arm, then
    /// `test al,0x10` / JNZ to the `OK_TS` return — so **both** bits are
    /// required for the silent arm. A client that took either one would let a
    /// body through the 42,193 solid doors that carry `IGNORE_COLLISIONS_PS`
    /// alone (§3.13's own unexplained tail).
    pub fn passes_silently(&self) -> bool {
        self.state & dyn_state::ETHEREAL != 0 && self.state & dyn_state::IGNORE_COLLISIONS != 0
    }

    /// §3.13 row 2: `ETHEREAL_PS` alone — the geometry is still tested, but the
    /// result is overwritten with `OK_TS` and only reported.
    pub fn is_ethereal(&self) -> bool {
        self.state & dyn_state::ETHEREAL != 0
    }

    /// §3.9's dispatch key: does this object collide through its parts'
    /// physics BSPs (set) or through its Setup's cylsphere/sphere lists
    /// (clear)? The caller that builds [`DynObject::shapes`] reads this to
    /// choose which geometry to place; the verdict side never needs it.
    pub fn has_physics_bsp(&self) -> bool {
        self.state & dyn_state::HAS_PHYSICS_BSP != 0
    }

    /// §3.15.2 row 5: `is_creature := target MISSILE_PS ∨ target weenie
    /// IsCreature()` — the sphere arm's "a creature or a missile is simply
    /// not there" flag for the step-down and landing arms.
    pub fn is_creature(&self) -> bool {
        self.state & dyn_state::MISSILE != 0 || self.weenie.creature
    }

    /// `STATIC_PS` — §3.15.2 row 7's split of the recording tail.
    pub fn is_static(&self) -> bool {
        self.state & dyn_state::STATIC != 0
    }
}

/// **One STATIC in a cell's shadow-object list** — `collision.md` §3.9's
/// target, placed in the cell's block frame. A landblock static, a scenery
/// object and a cell static are all this (`scenery.md` §3.7 step 6: "there is
/// no separate scenery list"), and a building's shell is too.
///
/// §3.9 dispatches on the object's `HAS_PHYSICS_BSP_PS`, which
/// `CacheHasPhysicsBSP` raises iff some part's GfxObj carries a physics BSP
/// (§3.8.1(b)): set, the parts' trees are walked and NOTHING else; clear, the
/// Setup's cylspheres, else its spheres. So [`Self::parts`] holds exactly the
/// parts with a physics section, and [`Self::shapes`] is consulted only when
/// there are none — the same `DynRecord::collides` (the record, item ST7c) split the
/// door path already makes.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticObj {
    /// The Setup/GfxObj DID — so a refusal can NAME the static.
    pub did: u32,
    /// The static's index in its block's or cell's list, for the same reason.
    pub index: u32,
    /// **Item BC1** — which object this is a SHADOW of: [`block_owner`] /
    /// [`cell_owner`], the same key in every cell the object is filed in, so
    /// a re-registration (`calc_cross_cells_static` removes the old shadows) and a
    /// release (`release_objects`) can find each one. 0 for a synthetic static.
    pub owner: u64,
    /// The parts carrying a physics BSP, in part order (§3.9's
    /// `CPartArray::FindObjCollisions` loop).
    pub parts: Vec<StaticPart>,
    /// §3.9's cylsphere/sphere family, already in the block frame and
    /// SCALED (`CCylSphere::intersects_sphere(pos, scale, …)` — §3.8.1's
    /// A/B: the five `FMUL`s by `m_scale`). Read only when [`Self::parts`]
    /// is empty.
    pub shapes: Vec<Shape>,
    /// A building — `bsp.md` §3.1's `bldg_check`: `CBuildingObj::find_building_collisions`
    /// sets `sphere_path.bldg_check = 1` around THIS object's part collision and
    /// clears it after, so its trees take `solid_check = !hits_interior_cell`
    /// (item CR1).
    pub building: bool,
}

/// **Item ST8 — one entry of a cell's `shadow_object_list`** (`collision.md` §3.8.1 (g):
/// `add_shadows_to_cells` appends a `CShadowObj` naming the OBJECT to every registered
/// cell): the object itself — ONE shared [`StaticObj`], the same `Arc` in every cell it is
/// filed in, never a per-cell copy — and its HOME cell, the cell its position names, whose
/// block its frames are local to. A reader in another block's cell takes the block offset
/// at the read (`get_block_offset(.., home)`, `camera.md` §3.13), as a `Position` is read.
/// Derefs to the object.
#[derive(Debug, Clone, PartialEq)]
pub struct ShadowObj {
    pub obj: std::sync::Arc<StaticObj>,
    pub home: u32,
}

impl std::ops::Deref for ShadowObj {
    type Target = StaticObj;
    fn deref(&self) -> &StaticObj {
        &self.obj
    }
}

impl ShadowObj {
    /// A synthetic entry (a test's, a probe's): the object filed in its own cell.
    pub fn own(obj: StaticObj, cell_id: u32) -> ShadowObj {
        ShadowObj {
            obj: std::sync::Arc::new(obj),
            home: cell_id,
        }
    }

    /// The offset from a frame block-local to `cell_id`'s block to this object's frames —
    /// zero for an object of the cell's own block.
    pub fn shift(&self, cell_id: u32) -> Vec3 {
        ac_types::position::get_block_offset(cell_id, self.home)
    }
}

impl StaticObj {
    /// `HAS_PHYSICS_BSP_PS` (§3.8.1(b)): some part carries a physics BSP.
    pub fn has_physics_bsp(&self) -> bool {
        !self.parts.is_empty()
    }

    /// A synthetic static of one part whose tree is a single LEAF over
    /// `polys` — for tests and probes that want a face in the world without a
    /// DAT record. The part frame is the block's identity, scale 1, the
    /// physics sphere the polygons' bounding sphere.
    pub fn from_polys(did: u32, index: u32, polys: Vec<bsp::NPoly>) -> StaticObj {
        let pts: Vec<Vec3> = polys.iter().flat_map(|p| p.verts.iter().copied()).collect();
        let sphere = if pts.is_empty() {
            None
        } else {
            let c = pts.iter().copied().sum::<Vec3>() / pts.len() as f32;
            let r = pts.iter().map(|p| (*p - c).length()).fold(0.0, f32::max);
            Some(Sphere {
                center: c,
                radius: r,
            })
        };
        let node = bsp::Node {
            plane: Plane::new(Vec3::Z, 0.0),
            sphere,
            polys: (0..polys.len() as u16).collect(),
            solid: false,
            leaf: true,
            pos: None,
            neg: None,
        };
        StaticObj {
            did,
            index,
            owner: 0,
            parts: vec![StaticPart {
                frame: Frame::IDENTITY,
                scale: 1.0,
                geom: std::sync::Arc::new(PartGeom {
                    gfx: ac_types::DataId::new(did),
                    sphere,
                    polys,
                    bsp: node,
                    tris: Vec::new(),
                }),
            }],
            shapes: Vec::new(),
            building: false,
        }
    }

    /// The parts' polygons carried into the block frame (rotated, scaled,
    /// translated) — a probe's eye on what the trees index. Not a collision
    /// path: the transition walks the trees in the parts' own frames.
    pub fn polys_in_block(&self) -> Vec<bsp::NPoly> {
        let mut out = Vec::new();
        for part in &self.parts {
            for p in &part.geom.polys {
                let verts: Vec<Vec3> = p
                    .verts
                    .iter()
                    .map(|v| part.frame.origin + part.frame.local_to_global_vec(*v * part.scale))
                    .collect();
                let n = part.frame.local_to_global_vec(p.plane.normal);
                let d = verts.first().map_or(0.0, |a| -n.dot(*a));
                out.push(bsp::NPoly {
                    verts,
                    plane: Plane::new(n, d),
                });
            }
        }
        out
    }

    /// Signed clearance of `s` (block frame) from the nearest geometry — `<= 0`
    /// is touching. A probe's question; the transition never asks it.
    pub fn clearance(&self, s: &Sphere) -> f32 {
        let mut best = f32::INFINITY;
        for p in self.polys_in_block() {
            best = best.min((p.closest_point(s.center) - s.center).length() - s.radius);
        }
        for sh in &self.shapes {
            let d = match sh {
                Shape::Poly(p) => (p.closest_point(s.center) - s.center).length() - s.radius,
                Shape::Sphere(t) => (t.center - s.center).length() - t.radius - s.radius,
                Shape::Cyl {
                    low_pt,
                    radius,
                    height,
                    ..
                } => {
                    let c = s.center;
                    let dz = (low_pt.z - c.z).max(c.z - (low_pt.z + height)).max(0.0);
                    let dxy = ((c.truncate() - low_pt.truncate()).length() - radius).max(0.0);
                    (dz * dz + dxy * dxy).sqrt() - s.radius
                }
            };
            best = best.min(d);
        }
        best
    }

    /// A BSP-less static: §3.9's sphere/cylsphere arm alone.
    pub fn from_shapes(did: u32, index: u32, shapes: Vec<Shape>) -> StaticObj {
        StaticObj {
            did,
            index,
            owner: 0,
            parts: Vec::new(),
            shapes,
            building: false,
        }
    }

    /// Does `s` (block frame) overlap any of this static's geometry? A
    /// question rather than a verdict — the re-solidify probe's and a gate's.
    /// A part answers through its physics sphere then `hits_sphere` over its
    /// polygons; a shape through [`Shape::overlaps`].
    pub fn overlaps(&self, s: &Sphere) -> bool {
        if self.has_physics_bsp() {
            self.parts.iter().any(|p| {
                let local = p.to_local(s, Vec3::ZERO);
                p.geom.sphere.map_or(true, |ps| {
                    (ps.center - local.center).length() <= ps.radius + local.radius
                }) && p.geom.polys.iter().any(|poly| poly.hits_sphere(&local))
            })
        } else {
            self.shapes.iter().any(|sh| sh.overlaps(s))
        }
    }
}

/// One part of a static that carries a physics BSP: its frame in the block
/// (the object's placement composed with the part's own placement frame, the
/// part offset scaled — `assembly::combine`), the object's uniform scale, and
/// the record's geometry shared across every placement of that GfxObj.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticPart {
    pub frame: Frame,
    pub scale: f32,
    pub geom: std::sync::Arc<PartGeom>,
}

impl StaticPart {
    /// §3.9's `cache_localspace_sphere`: a path sphere into the part's frame,
    /// divided by the scale. `off` is the block delta from the sphere's block
    /// to the part's.
    pub fn to_local(&self, s: &Sphere, off: Vec3) -> Sphere {
        let base = off + self.frame.origin;
        Sphere {
            center: self.frame.global_to_local_vec(s.center - base) / self.scale,
            radius: s.radius / self.scale,
        }
    }
}

/// **Item DS1 — the re-solidify probe's test** (`collision.md` §3.13.2 (2),
/// `CTransition::check_collisions` → the door's `FindObjCollisions` under
/// `PLACEMENT_INSERT`): does the OTHER body — its spheres `spheres`, in the block frame
/// the parts' `off` is measured from — overlap any of the door's part physics BSPs at
/// their current pose? Per part, in part order, the first hit wins:
/// `CGfxObj::find_obj_collisions`' pre-reject on the part's physics sphere (a part is
/// asked only when some path sphere has `|Δc|² − (r₁ + r₂)² < F_EPSILON` against it), then
/// `BSPTREE::find_collisions`' PLACEMENT arm with `solid_check = 1` — each sphere, carried
/// into part space (`cache_localspace_sphere`, ÷ the part's scale), through
/// `sphere_intersects_solid` (`bsp.md` §3.2): a centre in a solid leaf, or a polygon
/// penetrated beyond `F_EPSILON`. Touching is not overlap. A door's cylspheres are never
/// asked (§3.13.2 (2): the ELSE of the `HAS_PHYSICS_BSP_PS` test).
/// **§3.15.4's PLAIN OVERLAP** — the PLACEMENT / ethereal row (and the `check_walkable`
/// row) of `CSphere::` / `CCylSphere::intersects_sphere`: the path spheres (≤ 2, each
/// `center − off` in the target's frame) against a sphere — `|Δc|² ≤ (r_t + r_s − ε)²` — or
/// a cylsphere — the XY gate `≤ ((r_c − ε) + r_s)²` and the cap band `|h − dz| ≤ (r_s − ε) +
/// h`, `h = height/2`. A polygon never answers here. Item RB2 shares it between the
/// transition and the door's ELSE arm (`collision.md` §3.13.2 (2)).
pub fn placement_overlaps_shape(shape: &Shape, spheres: &[Sphere], off: Vec3) -> bool {
    let path = spheres.iter().take(2).map(|s| Sphere {
        center: s.center - off,
        radius: s.radius,
    });
    match shape {
        Shape::Poly(_) => false,
        Shape::Sphere(t) => path.into_iter().any(|s| {
            let radsum = (t.radius + s.radius) - F_EPSILON;
            (s.center - t.center).length_squared() <= radsum * radsum
        }),
        Shape::Cyl {
            low_pt,
            radius,
            height,
            ..
        } => {
            let h = height * 0.5;
            path.into_iter().any(|s| {
                let disp = s.center - *low_pt;
                let radsum = (radius - F_EPSILON) + s.radius;
                disp.x * disp.x + disp.y * disp.y <= radsum * radsum
                    && (h - disp.z).abs() <= (s.radius - F_EPSILON) + h
            })
        }
    }
}

pub fn placement_collides(parts: &[StaticPart], spheres: &[Sphere], off: Vec3) -> bool {
    parts.iter().any(|p| {
        let local: Vec<Sphere> = spheres.iter().map(|s| p.to_local(s, off)).collect();
        if let Some(ps) = p.geom.sphere {
            let reached = local.iter().any(|s| {
                (ps.center - s.center).length_squared() - (ps.radius + s.radius).powi(2) < F_EPSILON
            });
            if !reached {
                return false;
            }
        }
        local
            .iter()
            .any(|s| bsp::sphere_intersects_solid(&p.geom.bsp, &p.geom.polys, s, true))
    })
}

/// A GfxObj's physics section as the walks read it (`bsp.md` §3.0) — **item ST6:** the
/// GFXOBJ store's own record (`ac_world::physgeom::PartGeom`), never a copy.
pub use ac_world::physgeom::PartGeom;

/// §3.5: a cell's water classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Water {
    NotWater,
    Partially,
    Entirely,
}

/// One landcell's collision content, in **its own block's frame** (`frame.md` §3.6 —
/// the frame every `Position::origin` lives in). A body in another block reaches it
/// through `get_block_offset`, exactly as §3.5 step 2 does.
#[derive(Debug, Clone, PartialEq)]
pub struct LandCell {
    pub id: u32,
    /// The cell's two terrain triangles (§3.5 step 3).
    pub polys: [Poly; 2],
    pub water: Water,
    /// The cell's BLOCK classification, `CLandBlockStruct::water_type` (`world/cells.md`
    /// §3.9(b)) — what `get_block_water_type` answers for §3.5 step 4. `Entirely` only
    /// when all 64 cells of the block are.
    pub block_water: Water,
    /// Corner water flags in code order (T00, T10, T11, T01) — the nearest-vertex
    /// depth rule (§3.5).
    pub corner_water: [bool; 4],
    /// The statics registered to this cell (§3.9's shadow objects; §3.8.1's
    /// registration decides membership) — each the OBJECT ([`ShadowObj`], item ST8).
    pub statics: Vec<ShadowObj>,
    /// The `CBldPortal` entries of every building standing in this cell — what
    /// makes it a `CSortCell` in §3.12(e)'s sense. Empty for the overwhelming
    /// majority of landcells, which carry no building at all.
    pub bld_portals: Vec<BldTransit>,
    /// `CObjCell::restriction_obj` (`collision.md` §3.16.1, item HB1): the IID of
    /// the HOUSE object whose access record admits a player into this cell, or
    /// 0. Outdoors it is `CLandBlockInfo::GetRestrictionIID(cell id)` — the
    /// LandBlockInfo table's entry for this cell (`dat/landblock.md` §3.7), filled
    /// once at block load; a house restricts exactly one 24 m square this way.
    pub restriction_obj: u32,
}

/// One `CBldPortal` as the OUT→IN door needs it (§3.12(e)): the interior cell a
/// building's portal opens into, and the index of the matching portal in that
/// cell.
///
/// The building's own frame is deliberately absent. `check_building_transit`
/// transforms the path spheres into the **interior cell's** frame and asks that
/// cell's own BSP — "a body walking through a doorway is captured by the
/// interior cell's cell BSP, not by the door polygon" — so the building
/// contributes the *list* of candidate cells and nothing geometric.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BldTransit {
    pub other_cell_id: u32,
    /// **Negative short-circuits the transit** (§3.12(e): `check_building_transit`
    /// "returns immediately if `other_portal_id < 0`").
    pub other_portal_id: i16,
}

impl LandCell {
    /// `CLandCell::find_terrain_poly` (§3.5 step 3; §3.8, A·R432): triangle 0 then triangle 1,
    /// each asked `point_in_poly2D(p, POSITIVE)` — inclusive — the first hit returned. A miss
    /// means the point belongs to a neighbouring cell.
    pub fn terrain_poly(&self, p: Vec3) -> Option<&Poly> {
        self.polys
            .iter()
            .find(|t| t.point_in_poly2d_positive(p.x, p.y))
    }

    /// `CObjCell::get_water_depth` / `CLandBlockStruct::calc_water_depth` (§3.5): the
    /// depth a body stands **below** the terrain surface here. Quantized, never
    /// interpolated: the nearest corner vertex decides between 0.45 and 0.1.
    pub fn water_depth(&self, p: Vec3) -> f32 {
        match self.water {
            Water::NotWater => 0.0,
            Water::Entirely => consts::WATER_DEPTH_ENTIRELY,
            Water::Partially => {
                // The quadrant compare against the cell centre `(2c+1)·12`, in the
                // cell's own block frame.
                let cx = ((self.id & 0xFFFF) - 1) / 8;
                let cy = ((self.id & 0xFFFF) - 1) % 8;
                let (mx, my) = (cx as f32 * 24.0 + 12.0, cy as f32 * 24.0 + 12.0);
                // The comparison's *operators* are not in the spec, only "quadrant
                // compare against the cell centre". A point exactly on the centre is
                // therefore a tie, and the captures decide it: a body standing at the
                // exact centre of a cell whose southern corners are water stands at the
                // water depth, so a tie resolves to the **low** corner.
                let corner = match (p.x > mx, p.y > my) {
                    (false, false) => 0, // T00
                    (true, false) => 1,  // T10
                    (true, true) => 2,   // T11
                    (false, true) => 3,  // T01
                };
                if self.corner_water[corner] {
                    consts::WATER_DEPTH_WATER
                } else {
                    consts::WATER_DEPTH_SOLID
                }
            }
        }
    }

    /// `CObjCell::get_block_water_type` (`world/cells.md` §3.9(c)): the cell's block's
    /// classification. §3.5 step 4's wall asks this, never the cell's own `water`.
    pub fn block_water_type(&self) -> Water {
        self.block_water
    }
}

/// One indoor cell's collision content, in **its own placement frame**
/// (`collision.md` §3.12(a) step 4: the path spheres are re-based into it at
/// scale 1.0, which is the step with no outdoor analogue).
#[derive(Debug, Clone, PartialEq)]
pub struct EnvCell {
    pub id: u32,
    /// `CEnvCell::pos` — the cell's placement in its own block's frame.
    pub frame: ac_types::frame::Frame,
    /// The physics polygon set, in record order; the tree indexes it.
    pub polys: Vec<bsp::NPoly>,
    pub physics_bsp: bsp::Node,
    /// False when the cell carries no physics geometry: §3.12(a) step 3's
    /// "contributes no environment collision".
    pub has_geometry: bool,
    /// The cell's **boundary** — a chain of half-space planes, not its walls
    /// and not its portals (`bsp.md` §3.3).
    pub cell_bsp: bsp::Node,
    pub portals: Vec<EnvPortal>,
    /// The visible-cell list: §3.12(c)'s hard bound on which cells a transition
    /// may touch in the no-load mode.
    pub stab_list: Vec<u32>,
    /// `CObjCell::seen_outside` (`world/envcell.md` §3.3, flags bit 0): the
    /// gate on `AdjustPosition`'s fall to the landcell (§3.12.1(e)).
    pub seen_outside: bool,
    /// **The cell's static objects** (`world/envcell.md` §3.6), placed in the
    /// block's frame — §3.12(a)'s `CObjCell::find_obj_collisions`, the same
    /// shadow-object loop [`LandCell::statics`] carries outdoors.
    ///
    /// A room's furniture and its STAIRS are here and not in
    /// [`Self::physics_bsp`]: measured over Holtburg 2026-09-10, the basement
    /// staircase is a cell static (22 walkable polygons spanning 3 m) and no
    /// cell's physics BSP in that building carries a walkable polygon between
    /// the two floors at all.
    ///
    /// Each the OBJECT ([`ShadowObj`], item ST8): the cell's own statics and every other
    /// object registered into it.
    pub statics: Vec<ShadowObj>,
    /// `CObjCell::restriction_obj` (`collision.md` §3.16.1, item HB1): the EnvCell
    /// record's field 15 (`world/envcell.md` §3.2, flags bit 3) — the house object
    /// every cell of a building names, or 0.
    pub restriction_obj: u32,
}

/// **The house object a restricted cell names, as the barrier reads it**
/// (`collision.md` §3.16.2, item HB1): the three weenie fields
/// `ACCWeenieObject::CanMoveInto` consults — `house_owner_iid`, the
/// `RestrictionDB *_db` and `_pscript`. The surface holds one per KNOWN object
/// (`CPhysicsObj::GetObject(restriction_obj)` — an object the client has not been
/// sent is `None`, and §3.16.3 step 5 refuses every player for it, the owner too).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HouseAccess {
    /// `house_owner_iid` — 0 is an unowned house, which restricts nobody.
    pub owner: u32,
    /// `_db` — `None` is a NULL pointer, which ADMITS (§3.16.3 `CanMoveInto` step 4).
    pub db: Option<HouseDb>,
    /// `_pscript` — the `PScriptType` played on a refused mover (§3.16.7); 0 is
    /// `PS_Invalid`, which plays nothing.
    pub pscript: u16,
}

/// `RestrictionDB` as `IsAllowedIn` reads it (`collision.md` §3.16.2–§3.16.3): the
/// open bit, the admitted monarch, and the table's KEYS — *"the client never reads
/// the table's values, only whether a key is present"*.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HouseDb {
    /// `_bitmask & 1` — open house.
    pub open: bool,
    /// `_monarch_iid` — the monarch whose allegiance is admitted, 0 for none.
    pub monarch: u32,
    /// The table's character ids, in wire order.
    pub keys: Vec<u32>,
}

impl HouseDb {
    /// `RestrictionDB::IsAllowedIn(id, monarch)` (§3.16.3, `[B4]`): `_bitmask & 1`
    /// → true; `_monarch_iid ≠ 0` and `monarch == _monarch_iid` → true; `id ≠ 0` and
    /// `id` a key of the table → true; else false.
    pub fn is_allowed_in(&self, id: u32, monarch: u32) -> bool {
        if self.open {
            return true;
        }
        if self.monarch != 0 && monarch == self.monarch {
            return true;
        }
        id != 0 && self.keys.contains(&id)
    }
}

impl HouseAccess {
    /// `ACCWeenieObject::CanMoveInto(mover)` (§3.16.3, `[B2]`), the admission
    /// half only — steps 2–5; the caller owns step 6's effect. The mover is
    /// its id (`+0x8`) and its PWD `_monarch` (`+0x128`); step 1's null mover
    /// cannot arise here (every transition has one).
    pub fn can_move_into(&self, mover_id: u32, mover_monarch: u32) -> bool {
        if self.owner == 0 {
            return true;
        }
        if self.owner == mover_id {
            return true;
        }
        match &self.db {
            None => true,
            Some(db) => db.is_allowed_in(mover_id, mover_monarch),
        }
    }
}

/// One `CCellPortal` as the transit walk needs it (`collision.md` §3.12(d)).
#[derive(Debug, Clone, PartialEq)]
pub struct EnvPortal {
    /// `0xFFFF_FFFF` re-arms the outdoor 8-neighbourhood.
    pub other_cell_id: u32,
    pub other_portal_id: i16,
    /// `((~flags) >> 1) & 1`. **True (= `NEGATIVE`) means the neighbour lies on
    /// the plane's POSITIVE side** — read off §3.12(d)'s own two arms and then
    /// settled from the data: `phys-indoor` [C] agrees with the neighbour's own
    /// cell BSP on 368,592 of 368,592 resident-neighbour portals.
    pub side_negative: bool,
    /// The hole, in the owning cell's frame.
    pub poly: Option<bsp::NPoly>,
}

/// `CObjCell::find_cell_list`'s indoor WORKLIST over the sphere-taking
/// `find_transit_cells` (vslot `+0x80`) — `collision.md` §3.12(c)/(d),
/// §3.12.1(a) and §3.8.1(h) points 3–4, one body for the transition machine
/// and for a dynamic's registration alike.
///
/// `cells` arrives seeded (the start cell alone indoors) and is grown in
/// place: for every entry, in order, each portal of the entry's cell is
/// offered `spheres` (given in `base`'s block frame) and
///
/// * a **resident** neighbour joins when `CCellStruct::sphere_intersects_cell`
///   against ITS OWN cell BSP, in its own frame, is anything but `OUTSIDE`
///   (tolerance `r + 0.01`, `bsp.md` §3.3) — never the portal polygon;
/// * an **absent** neighbour is tracked by id when a sphere lies on the
///   portal plane's admitting side within `F_EPSILON + r`, the side chosen by
///   `portal_side` (`true` = `NEGATIVE` admits the plane's positive side);
/// * a `0xFFFFFFFF` portal whose plane a sphere straddles within
///   `F_EPSILON + r` latches the "outside" answer, which the caller acts on.
///
/// The bound is re-read every pass, so a cell the loop appends is itself
/// visited — the array is the transitive closure over portals, deduplicated
/// as `CELLARRAY::add_cell` does. Returns whether an outside portal was
/// straddled.
pub fn transit_closure(
    land: &dyn Landscape,
    base: u32,
    spheres: &[Sphere],
    cells: &mut Vec<u32>,
) -> bool {
    let mut i = 0;
    let mut outside = false;
    while i < cells.len() {
        let id = cells[i];
        i += 1;
        let Some(ec) = land.env_cell(id) else {
            continue;
        };
        let off = ac_types::position::get_block_offset(base, id);
        // The spheres in THIS cell's own frame (§3.12(a) step 4).
        let local: Vec<Sphere> = spheres
            .iter()
            .map(|s| Sphere {
                center: ec
                    .frame
                    .global_to_local_vec(s.center - off - ec.frame.origin),
                radius: s.radius,
            })
            .collect();
        let mut add: Vec<u32> = Vec::new();
        for p in &ec.portals {
            let Some(poly) = &p.poly else { continue };
            if p.other_cell_id == 0xFFFF_FFFF {
                if local
                    .iter()
                    .any(|s| poly.plane.dist(s.center).abs() < F_EPSILON + s.radius)
                {
                    outside = true;
                }
                continue;
            }
            match land.env_cell(p.other_cell_id) {
                Some(nb) => {
                    let noff = ac_types::position::get_block_offset(base, nb.id);
                    let hit = spheres.iter().any(|s| {
                        let c = nb
                            .frame
                            .global_to_local_vec(s.center - noff - nb.frame.origin);
                        bsp::sphere_intersects_cell(
                            &nb.cell_bsp,
                            &Sphere {
                                center: c,
                                radius: s.radius,
                            },
                        ) != bsp::CellHit::Outside
                    });
                    if hit {
                        add.push(nb.id);
                    }
                }
                None => {
                    let hit = local.iter().any(|s| {
                        let d = poly.plane.dist(s.center);
                        let tol = F_EPSILON + s.radius;
                        if p.side_negative {
                            d > -tol
                        } else {
                            d < tol
                        }
                    });
                    if hit {
                        add.push(p.other_cell_id);
                    }
                }
            }
        }
        for id in add {
            if !cells.contains(&id) {
                cells.push(id);
            }
        }
    }
    outside
}

/// **Which indoor cells a DYNAMIC object is registered in** —
/// `collision.md` §3.8.1(h): `calc_cross_cells` on a body with no physics BSP
/// and no cylspheres takes `GetSortingSphere()` → `CObjCell::find_cell_list(pos,
/// sphere, array, NULL)` with ONE sphere, **the setup's `sorting_sphere`** (the
/// human setup: centre `(0, 0, 0.9125)`, r 0.9175 — not a collision sphere);
/// indoors the seed is the cell alone, the array grows by
/// [`transit_closure`], and the stab-list prune of §3.12(c) does NOT apply
/// (`do_not_load_cells` is 0 on the dynamic path). The list this returns is
/// the one `add_shadows_to_cells` writes: every cell that draws the body
/// (`world/portals.md` §5.6.2).
///
/// `sphere` is the sorting sphere already placed in `objcell`'s block frame.
///
/// Outdoors it is `CObjCell::find_cell_list`'s outdoor arm (§3.8, §3.8.1(b)
/// last row, §3.8.1(e)): the 8-neighbourhood the sphere overlaps — at most
/// four land cells for one sphere — then every array cell's `find_transit_cells`
/// (vslot +0x80): a landcell's is `add_all_outside_cells` (already done) plus
/// `CSortCell::find_transit_cells`, the building's interior cells the sphere
/// reaches ([`building_transit`]), and an interior cell's is §3.12(d)'s closure.
/// An indoor cell this surface does not hold is returned alone (§3.8: the id
/// is tracked, the cell contributes nothing).
///
/// The one-sphere `find_cell_list` (§3.8.1(b′) step 3, row 4) — [`dynamic_cells_of`]
/// over that sphere alone.
pub fn dynamic_cells(land: &dyn Landscape, objcell: u32, sphere: Sphere) -> Vec<u32> {
    dynamic_cells_of(land, objcell, &[sphere])
}

/// [`dynamic_cells`] over a SPHERE ARRAY — `CObjCell::find_cell_list`'s
/// sphere-array overload, which both dynamic rows of `collision.md` §3.8.1(b)
/// reach: row 4 hands it the one sorting sphere, row 2 (item QM3, §3.8.1(b′)
/// step 2) one sphere per cylsphere — its LOW POINT through the object's frame,
/// its own radius, at most ten. Outdoors `add_all_outside_cells` per sphere (the
/// neighbourhood each overlaps, in add order), then every array cell's
/// `find_transit_cells` — a building's interior cells ANY sphere reaches, and
/// the portal closure; indoors the cell alone and the closure. `spheres` are
/// already placed in `objcell`'s block frame.
pub fn dynamic_cells_of(land: &dyn Landscape, objcell: u32, spheres: &[Sphere]) -> Vec<u32> {
    let mut cells = Vec::new();
    if ac_types::position::is_outdoor_cell(objcell) {
        outside_cells(objcell, spheres, &mut cells);
    } else {
        cells.push(objcell);
        if land.env_cell(objcell).is_none() {
            return cells;
        }
    }
    // Item PE1 — `CObjCell::find_cell_list`'s worklist, the SAME fixpoint
    // `Transition::touched_cells` runs (§3.8: the loop bound re-read while the array grows):
    // every LAND entry's building transit, every ENV entry's closure — and a portal to the
    // outside adds the outside cells (`add_all_outside_cells`) — until nothing is added.
    // [DERIVED — `collision.md` §3.12 (c) (item PE1): the stab-list prune the transition applies
    // under `do_not_load_cells` is not applied to a dynamic's registration; whether
    // `calc_cross_cells` runs in that mode is not stated.]
    loop {
        let before = cells.len();
        building_transit(land, objcell, spheres, &mut cells);
        if transit_closure(land, objcell, spheres, &mut cells) {
            outside_cells(objcell, spheres, &mut cells);
        }
        if cells.len() == before {
            break;
        }
    }
    cells
}

/// `CLandCell::add_all_outside_cells` + `check_add_cell_boundary` (§3.8) — ONE body,
/// `ac_world::registration::outside_cells` (item DOOR4), shared by the transition's
/// touched-cell array, a dynamic's registration ([`dynamic_cells`], §3.8.1(h)) and the
/// block load's cylsphere static (`ac_world::registration::cells_of`), which sits below
/// this crate.
pub use ac_world::registration::outside_cells;

/// `CSortCell::find_transit_cells` → `CBuildingObj::find_building_transit_cells`
/// → `CEnvCell::check_building_transit` (§3.12(e), the OUT→IN half of the
/// boundary), run over every LANDCELL already in `cells`: for each building
/// standing in it, walk its `CBldPortal` array — a portal whose
/// `other_portal_id` is negative returns at once; otherwise the interior cell is
/// resolved (`CEnvCell::GetVisible` — here, is it resident; an absent one is
/// skipped, there is no portal-plane fallback on this side), the spheres are
/// carried into THAT cell's frame and asked `CCellStruct::sphere_intersects_cell`,
/// and anything but `OUTSIDE` adds the cell. **The interior cell's own cell BSP
/// is the boundary, not the door polygon.** Returns whether any interior cell
/// was added — `check_building_transit` sets `hits_interior_cell` on the cell it
/// adds, so the flag and the entry are one event. `spheres` are in `base`'s
/// block frame.
pub fn building_transit(
    land: &dyn Landscape,
    base: u32,
    spheres: &[Sphere],
    cells: &mut Vec<u32>,
) -> bool {
    let mut add: Vec<u32> = Vec::new();
    for i in 0..cells.len() {
        let id = cells[i];
        if !ac_types::position::is_outdoor_cell(id) {
            continue;
        }
        let Some(cell) = land.cell(id) else {
            continue;
        };
        for p in &cell.bld_portals {
            if p.other_portal_id < 0 {
                continue;
            }
            if add.contains(&p.other_cell_id) || cells.contains(&p.other_cell_id) {
                continue;
            }
            let Some(ec) = land.env_cell(p.other_cell_id) else {
                continue;
            };
            let origin = ac_types::position::get_block_offset(base, ec.id) + ec.frame.origin;
            let hit = spheres.iter().any(|s| {
                let c = ec.frame.global_to_local_vec(s.center - origin);
                bsp::sphere_intersects_cell(
                    &ec.cell_bsp,
                    &Sphere {
                        center: c,
                        radius: s.radius,
                    },
                ) != bsp::CellHit::Outside
            });
            if hit {
                add.push(ec.id);
            }
        }
    }
    let any = !add.is_empty();
    cells.extend(add);
    any
}

/// The collision surface a simulation runs over: outdoor landcells by id, and
/// indoor `EnvCell`s beside them.
///
/// The trait is what keeps `ac-physics` testable without any world data — a unit test
/// builds a slope or a ledge in three lines, and the real one comes from
/// [`WorldLandscape`] over `ac-world`'s terrain and statics.
pub trait Landscape {
    /// The cell with this id, or `None` when the block is not loaded. An unloaded cell
    /// contributes no collisions (retail tracks the id with a NULL cell — §3.8).
    fn cell(&self, cell_id: u32) -> Option<&LandCell>;

    /// The indoor cell with this id, or `None` when it is not loaded.
    ///
    /// Defaulted to `None` so a test landscape built from two triangles stays
    /// three lines long; a body indoors on such a landscape is simply in an
    /// unloaded cell, which §3.8 already has an answer for.
    fn env_cell(&self, _cell_id: u32) -> Option<&EnvCell> {
        None
    }

    /// Every interior cell id this surface holds.
    ///
    /// Defaulted empty for the same reason [`Landscape::env_cell`] is: a test
    /// landscape built from two triangles has none. Its one consumer is
    /// [`crate::collide::doors`], which has to ask "is this body inside ANY
    /// cell" and cannot get there from a single id.
    fn resident_env_cells(&self) -> Vec<u32> {
        Vec::new()
    }

    /// The **dynamic** objects registered to this cell — `collision.md` §3.13.
    ///
    /// Defaulted empty for the same reason [`Landscape::env_cell`] is: a test
    /// landscape built from two triangles has none, and every existing caller
    /// is unaffected. It is asked of BOTH cell kinds, outdoor and indoor,
    /// because §3.9's shadow-object list belongs to `CObjCell` and a door hangs
    /// in a building's interior cell as readily as in a landcell.
    fn dynamics(&self, _cell_id: u32) -> &[DynObject] {
        &[]
    }

    /// `CObjectMaint::GetObjectA(id)` → the object's `PhysicsState` word, or `None`
    /// when no such object exists (`collision.md` §3.7.1: the two whole-table
    /// sweeps resolve each record's key this way and skip an id that no longer
    /// exists). A dynamic the surface does not hold answers `None`. Item TOUCH1.
    fn object_state(&self, _id: u32) -> Option<u32> {
        None
    }

    /// `CPhysicsObj::GetObject(restriction_obj)` → its weenie's three barrier
    /// fields (`collision.md` §3.16.3 step 5, item HB1): the house object a
    /// restricted cell names, or `None` when the client holds no such object —
    /// which COLLIDES every player. Defaulted `None` so a test landscape's
    /// restricted cell refuses everyone, as retail's does before the create arrives.
    fn house(&self, _iid: u32) -> Option<&HouseAccess> {
        None
    }

    /// The terrain surface z under a position (its own cell's polygon), already
    /// lowered by the cell's water depth — i.e. the plane a body's sphere bottom rests
    /// on. `None` when the cell is not loaded or the point is outside its triangles.
    fn ground_z(&self, pos: &ac_types::position::Position) -> Option<f32> {
        let id = pos.outside_cell_id().unwrap_or(pos.objcell.raw());
        let cell = self.cell(id)?;
        let p = pos.origin();
        let poly = cell.terrain_poly(p)?;
        Some(poly.plane.z_at(p.x, p.y)? - cell.water_depth(p))
    }

    /// How far the body at `pos` is **inside** the terrain or a static, metres. Zero
    /// when it is not — this is the invariant `phys-ground`'s scripted walk asserts,
    /// and it is here rather than in the harness so any caller can assert it.
    fn penetration(&self, pos: &ac_types::position::Position, body: &Body) -> f32 {
        let id = pos.outside_cell_id().unwrap_or(pos.objcell.raw());
        let Some(cell) = self.cell(id) else {
            return 0.0;
        };
        let off = ac_types::position::get_block_offset(pos.objcell.raw(), cell.id);
        let origin = pos.origin() - off;
        let mut worst = 0.0f32;
        // Terrain: the low point may not be below the surface it stands over.
        if let Some(poly) = cell.terrain_poly(origin) {
            let low = origin + body.low_point();
            let d = poly.plane.dist(low) + cell.water_depth(origin);
            worst = worst.max(-d);
        }
        // Statics: no body sphere may be inside one (each in its own block's frame).
        for st in &cell.statics {
            let o = origin - st.shift(cell.id);
            for sphere in body.spheres_at(o) {
                worst = worst.max(static_penetration(st, &sphere));
            }
        }
        worst
    }
}

/// How deep `sphere` (block frame) is inside `st` (0 when clear): its shapes
/// through [`shape_penetration`]; a part's polygons in the part's own frame,
/// "inside" meaning the sphere has SUNK INTO a walkable face whose footprint
/// holds it — its bottom below the face while its centre is still within a
/// radius of it. A face more than a radius overhead (a bridge deck, a roof)
/// is not a surface the body is inside.
pub fn static_penetration(st: &StaticObj, sphere: &Sphere) -> f32 {
    let mut worst = 0.0f32;
    for sh in &st.shapes {
        worst = worst.max(shape_penetration(sh, sphere));
    }
    for part in &st.parts {
        let local = part.to_local(sphere, Vec3::ZERO);
        let up = part.frame.global_to_local_vec(Vec3::Z);
        for p in &part.geom.polys {
            if up.dot(p.plane.normal) <= consts::FLOOR_Z || !p.check_small_walkable(&local, up) {
                continue;
            }
            if p.plane.dist(local.center).abs() >= local.radius {
                continue;
            }
            let d = p.plane.dist(local.center - up * local.radius);
            worst = worst.max(-d * part.scale);
        }
    }
    worst
}

/// How deep `sphere` is inside `shape` (0 when clear).
pub fn shape_penetration(shape: &Shape, sphere: &Sphere) -> f32 {
    match shape {
        Shape::Sphere(t) => {
            let d = (sphere.center - t.center).length();
            (sphere.radius + t.radius - d).max(0.0)
        }
        Shape::Cyl {
            low_pt,
            radius,
            height,
            ..
        } => {
            // Outside the slab: not inside the cylinder at all.
            let top = low_pt.z + height;
            if sphere.center.z + sphere.radius <= low_pt.z || sphere.center.z - sphere.radius >= top
            {
                return 0.0;
            }
            let d = ((sphere.center.x - low_pt.x).powi(2) + (sphere.center.y - low_pt.y).powi(2))
                .sqrt();
            (sphere.radius + radius - d).max(0.0)
        }
        Shape::Poly(p) => {
            // A polygon is a surface, not a solid: "inside" means the sphere centre is
            // below a walkable face it overlaps. Steep faces are walls — a sphere that
            // *touches* one is resting against it, not inside it, so only the walkable
            // case can report penetration.
            if !p.plane.is_walkable() {
                return 0.0;
            }
            if !p.contains_xy(sphere.center.x, sphere.center.y) {
                return 0.0;
            }
            let d = p
                .plane
                .dist(sphere.center - Vec3::new(0.0, 0.0, sphere.radius));
            (-d).max(0.0)
        }
    }
}

/// The collision body: the object's scaled sphere list and its step heights (§3.1).
#[derive(Debug, Clone, PartialEq)]
pub struct Body {
    /// At most two, as `SPHEREPATH::init_sphere` clamps (§3.1).
    pub spheres: Vec<Sphere>,
    pub step_up_height: f32,
    pub step_down_height: f32,
}

impl Body {
    /// The player: human setup `0x02000001` (§3.1). The values are the spec's own —
    /// two spheres `{(0,0,0.475), 0.48}` and `{(0,0,1.35), 0.48}`, `step_up 0.6`,
    /// `step_down 1.5` — and `phys-ground`'s [A] group asserts them against the DAT
    /// record itself, so a drift in either is a failure rather than a silent guess.
    pub fn player() -> Body {
        Body {
            spheres: vec![
                Sphere {
                    center: Vec3::new(0.0, 0.0, 0.475),
                    radius: 0.48,
                },
                Sphere {
                    center: Vec3::new(0.0, 0.0, 1.35),
                    radius: 0.48,
                },
            ],
            step_up_height: 0.6,
            step_down_height: 1.5,
        }
    }

    /// `dummy_sphere` — the body of an object with no setup geometry (§3.1).
    pub fn dummy() -> Body {
        Body {
            spheres: vec![Sphere {
                center: Vec3::new(0.0, 0.0, 0.1),
                radius: 0.1,
            }],
            step_up_height: consts::DEFAULT_STEP_HEIGHT,
            step_down_height: consts::DEFAULT_STEP_HEIGHT,
        }
    }

    /// A body of one sphere of `radius` sitting on the origin — the simplest thing a
    /// unit test can stand on a plane.
    pub fn ball(radius: f32) -> Body {
        Body {
            spheres: vec![Sphere {
                center: Vec3::new(0.0, 0.0, radius),
                radius,
            }],
            step_up_height: 0.6,
            step_down_height: 1.5,
        }
    }

    pub fn radius(&self) -> f32 {
        self.spheres.first().map_or(0.1, |s| s.radius)
    }

    /// `GetNumSphere() == 0` — no `CSetup` sphere (or no part array): the body
    /// `physics/quantum.md` §3.4 Arm A never runs a transition for (item NS1).
    pub fn is_sphereless(&self) -> bool {
        self.spheres.is_empty()
    }

    /// The body a TRANSITION is built with — `collision.md` §3.15.10 (a):
    /// `init_sphere(GetNumSphere(), GetSphere(), m_scale)` *"or the one-radius
    /// `dummy_sphere` at scale 1.0 when the object has no `CPartArray` or no
    /// spheres"*; §3.10: `SetPosition` builds its transition the same way. The
    /// dummy sphere lives HERE, in the transition's sphere path, and nowhere
    /// else: the object's own [`Body`] keeps its empty list, which is what the
    /// per-quantum step reads for Arm A (item NS1).
    pub fn for_transition(&self) -> Body {
        if self.spheres.is_empty() {
            Body {
                spheres: Body::dummy().spheres,
                step_up_height: self.step_up_height,
                step_down_height: self.step_down_height,
            }
        } else {
            self.clone()
        }
    }

    /// The first sphere's bottom, relative to the origin — the terrain probe point
    /// (§3.3's `local_low_point`).
    pub fn low_point(&self) -> Vec3 {
        match self.spheres.first() {
            Some(s) => s.center - Vec3::new(0.0, 0.0, s.radius),
            None => Vec3::ZERO,
        }
    }

    /// **The standing offset**: how far the origin sits above the plane the body
    /// stands on. `+0.005` for the player — the whole content of the standing law
    /// (§3.5), and setup-dependent rather than a constant (§4).
    pub fn standing_offset(&self) -> f32 {
        -self.low_point().z
    }

    /// The body's spheres translated to an origin (no rotation: the collision spheres
    /// of an upright body are on its z axis).
    pub fn spheres_at(&self, origin: Vec3) -> impl Iterator<Item = Sphere> + '_ {
        self.spheres.iter().map(move |s| Sphere {
            center: s.center + origin,
            radius: s.radius,
        })
    }
}

impl Default for Body {
    fn default() -> Body {
        Body::player()
    }
}

/// A landscape with nothing in it: every cell unloaded. The motion-only simulation
/// `phys-track` drives runs over this, and so does any test that wants no ground.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmptyLandscape;

/// **Item CO5 — the object list as it stands NOW.** Retail's object walk reads
/// each cell's live objects, so a creature stepped later in the same
/// `UseTime` sees the ones stepped earlier at their NEW positions — and two
/// creatures blipped in one tick cannot both take the same free spot. This
/// client's surface is a per-tick snapshot (`Shadows::dyn_object` at every
/// body's start-of-tick pose), so `Motions::step` wraps the snapshot for each
/// creature with the moves already made this tick: a moved object's shapes
/// are translated by its move in its start cell, and listed in its new cell
/// too when the move crossed one. Everything else delegates. [DERIVED —
/// `collision.md` §3.15.9(c) 3 / §3.15.6: retail reads the live list; this
/// overlay corrects the snapshot for the creatures' walks, and the local
/// player's own step still sees every creature at its start-of-tick pose.]
pub struct MovedOverlay {
    inner: std::sync::Arc<dyn Landscape + Send + Sync>,
    cells: std::collections::HashMap<u32, Vec<DynObject>>,
}

/// **Item SW2** — an object re-posed earlier in the sweep without moving its origin (a door's
/// leaves at its slot, `quantum.md` §3.0): its entry leaves `old_cell`'s list and `new` (its
/// cell and posed shapes) takes its place.
#[derive(Debug, Clone)]
pub struct ReplacedDyn {
    pub id: u32,
    pub old_cell: Option<u32>,
    pub new: Option<(u32, DynObject)>,
}

impl MovedOverlay {
    /// [`MovedOverlay::new`] with the objects re-posed earlier in the sweep (Item SW2).
    pub fn with_replaced(
        inner: std::sync::Arc<dyn Landscape + Send + Sync>,
        moves: &[(u32, u32, u32, Vec3)],
        replaced: &[ReplacedDyn],
    ) -> MovedOverlay {
        let mut o = MovedOverlay::new(inner, moves);
        for r in replaced {
            if let Some(old) = r.old_cell {
                let list = o
                    .cells
                    .entry(old)
                    .or_insert_with(|| o.inner.dynamics(old).to_vec());
                list.retain(|d| d.id != r.id);
            }
            if let Some((cell, obj)) = &r.new {
                let list = o
                    .cells
                    .entry(*cell)
                    .or_insert_with(|| o.inner.dynamics(*cell).to_vec());
                list.retain(|d| d.id != r.id);
                list.push(obj.clone());
            }
        }
        o
    }

    /// `moves`: `(object id, start cell, new cell, origin delta)` for every
    /// object that has moved earlier in this tick.
    pub fn new(
        inner: std::sync::Arc<dyn Landscape + Send + Sync>,
        moves: &[(u32, u32, u32, Vec3)],
    ) -> MovedOverlay {
        let mut cells: std::collections::HashMap<u32, Vec<DynObject>> =
            std::collections::HashMap::new();
        for &(id, old_cell, new_cell, delta) in moves {
            let list = cells
                .entry(old_cell)
                .or_insert_with(|| inner.dynamics(old_cell).to_vec());
            let mut moved: Option<DynObject> = None;
            for o in list.iter_mut() {
                if o.id == id {
                    o.translate(delta);
                    moved = Some(o.clone());
                }
            }
            if new_cell != old_cell {
                if let Some(m) = moved {
                    let list = cells
                        .entry(new_cell)
                        .or_insert_with(|| inner.dynamics(new_cell).to_vec());
                    if !list.iter().any(|o| o.id == id) {
                        list.push(m);
                    }
                }
            }
        }
        MovedOverlay { inner, cells }
    }
}

impl Landscape for MovedOverlay {
    fn cell(&self, cell_id: u32) -> Option<&LandCell> {
        self.inner.cell(cell_id)
    }
    fn env_cell(&self, cell_id: u32) -> Option<&EnvCell> {
        self.inner.env_cell(cell_id)
    }
    fn resident_env_cells(&self) -> Vec<u32> {
        self.inner.resident_env_cells()
    }
    fn dynamics(&self, cell_id: u32) -> &[DynObject] {
        match self.cells.get(&cell_id) {
            Some(v) => v.as_slice(),
            None => self.inner.dynamics(cell_id),
        }
    }
    fn house(&self, iid: u32) -> Option<&HouseAccess> {
        self.inner.house(iid)
    }
    fn ground_z(&self, pos: &ac_types::position::Position) -> Option<f32> {
        self.inner.ground_z(pos)
    }
    fn penetration(&self, pos: &ac_types::position::Position, body: &Body) -> f32 {
        self.inner.penetration(pos, body)
    }
}

impl Landscape for EmptyLandscape {
    fn cell(&self, _cell_id: u32) -> Option<&LandCell> {
        None
    }
}

/// [`FlatLandscape::shapes_in`]'s conversion, on its own so a probe can use it:
/// polygons into one single-leaf static (index 0), the rest into one BSP-less
/// static (index 1).
pub fn statics_of(shapes: Vec<Shape>) -> Vec<StaticObj> {
    let mut polys = Vec::new();
    let mut rest = Vec::new();
    for s in shapes {
        match s {
            Shape::Poly(p) => polys.push(bsp::NPoly {
                verts: p.verts.to_vec(),
                plane: p.plane,
            }),
            other => rest.push(other),
        }
    }
    let mut out = Vec::new();
    if !polys.is_empty() {
        out.push(StaticObj::from_polys(0, 0, polys));
    }
    if !rest.is_empty() {
        out.push(StaticObj::from_shapes(0, 1, rest));
    }
    out
}

/// A single flat cell at `z`, for tests: `FlatLandscape::new(cell_id, z)`.
#[derive(Debug, Clone)]
pub struct FlatLandscape {
    cells: std::collections::BTreeMap<u32, LandCell>,
    env: std::collections::BTreeMap<u32, EnvCell>,
    dynamics: std::collections::BTreeMap<u32, Vec<DynObject>>,
}

impl FlatLandscape {
    /// A landscape of one cell whose two triangles are the plane through
    /// `(0,0,z)` with normal `n` — a flat floor when `n` is +Z, a slope otherwise.
    pub fn slope(cell_id: u32, z: f32, normal: Vec3) -> FlatLandscape {
        let mut l = FlatLandscape {
            cells: std::collections::BTreeMap::new(),
            env: std::collections::BTreeMap::new(),
            dynamics: std::collections::BTreeMap::new(),
        };
        l.add_slope(cell_id, z, normal);
        l
    }

    pub fn add_slope(&mut self, cell_id: u32, z: f32, normal: Vec3) {
        let n = normal.normalize();
        let cx = ((cell_id & 0xFFFF) - 1) / 8;
        let cy = ((cell_id & 0xFFFF) - 1) % 8;
        let (x0, y0) = (cx as f32 * 24.0, cy as f32 * 24.0);
        // The plane through the cell's own centre at height z.
        let mid = Vec3::new(x0 + 12.0, y0 + 12.0, z);
        let d = -n.dot(mid);
        let plane = Plane::new(n, d);
        let at = |x: f32, y: f32| Vec3::new(x, y, plane.z_at(x, y).unwrap_or(z));
        let (a, b, c, e) = (
            at(x0, y0),
            at(x0 + 24.0, y0),
            at(x0 + 24.0, y0 + 24.0),
            at(x0, y0 + 24.0),
        );
        self.cells.insert(
            cell_id,
            LandCell {
                id: cell_id,
                polys: [
                    Poly {
                        verts: [a, b, c],
                        plane,
                    },
                    Poly {
                        verts: [a, c, e],
                        plane,
                    },
                ],
                water: Water::NotWater,
                block_water: Water::NotWater,
                corner_water: [false; 4],
                statics: Vec::new(),
                bld_portals: Vec::new(),
                restriction_obj: 0,
            },
        );
    }

    /// Fill a whole block with one plane, so a body can run without leaving the
    /// landscape.
    pub fn block(block: u32, z: f32, normal: Vec3) -> FlatLandscape {
        let mut l = FlatLandscape {
            cells: std::collections::BTreeMap::new(),
            env: std::collections::BTreeMap::new(),
            dynamics: std::collections::BTreeMap::new(),
        };
        for c in 1..=64u32 {
            l.add_slope((block << 16) | c, z, normal);
        }
        l
    }

    /// Put a synthetic static in a cell: the polygons become ONE static of a
    /// single-leaf tree ([`StaticObj::from_polys`]), the spheres and
    /// cylspheres one BSP-less static — so a test's face reaches the body
    /// through the same §3.9 arm a DAT static's does.
    pub fn shapes_in(&mut self, cell_id: u32, shapes: Vec<Shape>) {
        self.statics_in(cell_id, statics_of(shapes));
    }

    pub fn statics_in(&mut self, cell_id: u32, statics: Vec<StaticObj>) {
        if let Some(c) = self.cells.get_mut(&cell_id) {
            c.statics = statics
                .into_iter()
                .map(|s| ShadowObj::own(s, cell_id))
                .collect();
        }
    }

    /// Put a dynamic object (`collision.md` §3.13) in a cell.
    pub fn dynamic_in(&mut self, cell_id: u32, obj: DynObject) {
        self.dynamics.entry(cell_id).or_default().push(obj);
    }

    pub fn cell_mut(&mut self, cell_id: u32) -> Option<&mut LandCell> {
        self.cells.get_mut(&cell_id)
    }

    /// A synthetic interior cell: an axis-aligned room `size` metres square and
    /// `height` tall, with its floor at `floor_z` **in the cell's own frame**,
    /// placed at `frame`, and a physics tree of one leaf holding all six faces.
    ///
    /// The room is deliberately built with the *record's* conventions rather
    /// than convenient ones — floor and walls wound so that `make_plane`'s
    /// normals point INTO the room, one leaf so the walk is exercised through a
    /// real `BSPTREE` entry, and a cell BSP that is a `pos`-only chain of the
    /// six inward half-spaces ending in a terminator whose plane is real data
    /// (`bsp.md` §3.3).
    pub fn add_room(
        &mut self,
        cell_id: u32,
        frame: ac_types::frame::Frame,
        size: f32,
        height: f32,
        floor_z: f32,
    ) {
        let (lo, hi) = (0.0f32, size);
        let (zb, zt) = (floor_z, floor_z + height);
        let q = |a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3], n: Vec3| bsp::NPoly {
            verts: vec![
                Vec3::from_array(a),
                Vec3::from_array(b),
                Vec3::from_array(c),
                Vec3::from_array(d),
            ],
            plane: Plane::new(n, -n.dot(Vec3::from_array(a))),
        };
        let polys = vec![
            // 0: the floor, normal up.
            q(
                [lo, lo, zb],
                [hi, lo, zb],
                [hi, hi, zb],
                [lo, hi, zb],
                Vec3::Z,
            ),
            // 1..4: the four walls, normals pointing inward.
            q(
                [lo, lo, zb],
                [lo, hi, zb],
                [lo, hi, zt],
                [lo, lo, zt],
                Vec3::X,
            ),
            q(
                [hi, lo, zb],
                [hi, lo, zt],
                [hi, hi, zt],
                [hi, hi, zb],
                -Vec3::X,
            ),
            q(
                [lo, lo, zb],
                [lo, lo, zt],
                [hi, lo, zt],
                [hi, lo, zb],
                Vec3::Y,
            ),
            q(
                [lo, hi, zb],
                [hi, hi, zb],
                [hi, hi, zt],
                [lo, hi, zt],
                -Vec3::Y,
            ),
            // 5: the ceiling, normal down.
            q(
                [lo, lo, zt],
                [lo, hi, zt],
                [hi, hi, zt],
                [hi, lo, zt],
                -Vec3::Z,
            ),
        ];
        let centre = Vec3::new(size * 0.5, size * 0.5, (zb + zt) * 0.5);
        let leaf = bsp::Node {
            plane: Plane::new(Vec3::Z, -zb),
            sphere: Some(Sphere {
                center: centre,
                radius: size * 2.0 + height,
            }),
            polys: (0..polys.len() as u16).collect(),
            solid: true,
            leaf: true,
            pos: None,
            neg: None,
        };
        let chain = |planes: &[(Vec3, f32)]| -> bsp::Node {
            let mut node: Option<bsp::Node> = None;
            for (n, d) in planes.iter().rev() {
                node = Some(bsp::Node {
                    plane: Plane::new(*n, *d),
                    sphere: None,
                    polys: Vec::new(),
                    solid: false,
                    leaf: false,
                    pos: node.map(Box::new),
                    neg: None,
                });
            }
            node.expect("a non-empty chain")
        };
        self.env.insert(
            cell_id,
            EnvCell {
                id: cell_id,
                frame,
                polys,
                physics_bsp: leaf,
                has_geometry: true,
                cell_bsp: chain(&[
                    (Vec3::X, -lo),
                    (-Vec3::X, hi),
                    (Vec3::Y, -lo),
                    (-Vec3::Y, hi),
                    (Vec3::Z, -zb),
                    (-Vec3::Z, zt),
                ]),
                portals: Vec::new(),
                stab_list: Vec::new(),
                seen_outside: false,
                statics: Vec::new(),
                restriction_obj: 0,
            },
        );
    }

    pub fn env_mut(&mut self, cell_id: u32) -> Option<&mut EnvCell> {
        self.env.get_mut(&cell_id)
    }

    /// Cut a hole in a room: drop one face from the physics tree's leaf, leaving
    /// the polygon in the list so its index still names the same thing.
    ///
    /// This is what a doorway IS in retail cell data — a portal is a *hole*, and
    /// the physics polygons simply do not cover it. A synthetic room with all
    /// six faces solid cannot be walked out of, whatever the portal says, which
    /// is worth knowing before reading a transit test that will not cross.
    /// Face order is floor, −x, +x, −y, +y, ceiling.
    pub fn open_wall(&mut self, cell_id: u32, face: u16) {
        if let Some(c) = self.env.get_mut(&cell_id) {
            c.physics_bsp.polys.retain(|i| *i != face);
        }
    }
}

impl Landscape for FlatLandscape {
    fn cell(&self, cell_id: u32) -> Option<&LandCell> {
        self.cells.get(&cell_id)
    }

    fn env_cell(&self, cell_id: u32) -> Option<&EnvCell> {
        self.env.get(&cell_id)
    }

    /// Every room `add_room` built, so a caller asking "which cell holds this
    /// point" (`acre::worldframe::viewer_cell`) can be tested over rooms
    /// instead of the real cell file.
    fn resident_env_cells(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.env.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn dynamics(&self, cell_id: u32) -> &[DynObject] {
        self.dynamics.get(&cell_id).map_or(&[], Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.8 / §3.8.1(h): a dynamic's outdoor registration is the
    /// 8-neighbourhood its ONE sorting sphere overlaps — the E/W arm when the
    /// square-local `x > 24 − r` or `x < r`, N/S likewise, the diagonal nested
    /// inside both — so it is at most four cells, and one cell in the middle.
    #[test]
    fn a_dynamics_outdoor_registration_is_the_clipped_eight_neighbourhood() {
        // Holtburg 0xA9B4, cell (6, 1) = 0xA9B40032: x 144..168, y 24..48.
        let cell = 0xA9B4_0032;
        let r = 0.9175;
        let at = |x: f32, y: f32| {
            let mut cells = Vec::new();
            outside_cells(
                cell,
                &[Sphere {
                    center: Vec3::new(x, y, 94.9),
                    radius: r,
                }],
                &mut cells,
            );
            cells
        };
        // mid-cell: the cell alone
        assert_eq!(at(156.0, 36.0), vec![0xA9B4_0032]);
        // just north of `24 − r` inside the cell: the cell, then north (7,1)... no:
        // north is +y, one cell = +1 in the id: (6, 2) = 0xA9B40033.
        assert_eq!(at(156.0, 47.5), vec![0xA9B4_0032, 0xA9B4_0033]);
        // The recorded standing sidecar: 0xA9B40031 at y 23.586 > 24 − r from the
        // south line of its cell? (6,0) is y 0..24, so 23.586 > 23.0825: north.
        let mut cells = Vec::new();
        outside_cells(
            0xA9B4_0031,
            &[Sphere {
                center: Vec3::new(154.091_54, 23.586_397, 94.9),
                radius: r,
            }],
            &mut cells,
        );
        assert_eq!(cells, vec![0xA9B4_0031, 0xA9B4_0032]);
        // a corner: east and north and the diagonal — four, never more
        let c = at(167.5, 47.5);
        assert_eq!(c.len(), 4);
        assert_eq!(c[0], 0xA9B4_0032);
        assert!(c.contains(&0xA9B4_003A) && c.contains(&0xA9B4_0033) && c.contains(&0xA9B4_003B));
        // two spheres at one place add each cell once (`add_cell`'s early return)
        let mut cells = Vec::new();
        let s = Sphere {
            center: Vec3::new(167.5, 47.5, 94.9),
            radius: r,
        };
        outside_cells(cell, &[s, s], &mut cells);
        assert_eq!(cells.len(), 4);
    }

    #[test]
    fn floor_z_is_the_shipped_radians_bug() {
        // Not cos(60°) = 0.5. The seed is 60·(180/π) and the value that ships is what
        // x87 `fcos` returns for it (§3.6/§4).
        let recomputed = (3437.746770784939f64).cos() as f32;
        assert!((consts::FLOOR_Z - recomputed).abs() < 1e-7);
        assert!((consts::FLOOR_Z - 0.5).abs() > 0.1);
        assert!((consts::FLOOR_Z.acos().to_degrees() - 48.38).abs() < 0.01);
    }

    #[test]
    fn the_player_body_puts_its_bottom_five_millimetres_below_the_origin() {
        let b = Body::player();
        // 0.475 − 0.48 at f32: the law is the subtraction, not a literal.
        assert!(
            (b.low_point().z + 0.005).abs() < 1e-7,
            "{}",
            b.low_point().z
        );
        assert!((b.standing_offset() - 0.005).abs() < 1e-7);
        assert_eq!(b.spheres.len(), 2);
    }

    #[test]
    fn a_plane_reports_its_own_height_and_walkability() {
        let flat = Plane::new(Vec3::Z, -10.0);
        assert_eq!(flat.z_at(3.0, 4.0), Some(10.0));
        assert!(flat.is_walkable());
        // 60° from horizontal: steeper than the 48.4° gate.
        let steep = Plane::new(Vec3::new(0.866, 0.0, 0.5).normalize(), 0.0);
        assert!(!steep.is_walkable());
        // 45°: inside it, because the shipped gate is 48.4° and not 60°.
        let mid = Plane::new(Vec3::new(1.0, 0.0, 1.0).normalize(), 0.0);
        assert!(mid.is_walkable());
        // A vertical plane has no z.
        assert_eq!(Plane::new(Vec3::X, 0.0).z_at(0.0, 0.0), None);
    }

    #[test]
    fn water_depth_is_quantized_by_the_nearest_corner() {
        let plane = Plane::new(Vec3::Z, 0.0);
        let poly = Poly {
            verts: [
                Vec3::ZERO,
                Vec3::new(24.0, 0.0, 0.0),
                Vec3::new(24.0, 24.0, 0.0),
            ],
            plane,
        };
        let mut cell = LandCell {
            id: 0x0102_0001, // cell (0,0)
            polys: [poly, poly],
            water: Water::Partially,
            block_water: Water::Partially,
            corner_water: [true, false, false, false],
            statics: Vec::new(),
            bld_portals: Vec::new(),
            restriction_obj: 0,
        };
        // The south-west quadrant's corner is water, the south-east one is not.
        assert_eq!(cell.water_depth(Vec3::new(2.0, 2.0, 0.0)), 0.45);
        assert_eq!(cell.water_depth(Vec3::new(20.0, 2.0, 0.0)), 0.1);
        // A point exactly on the cell centre is a tie, and it resolves to the low
        // corner — which is what the captured water stands say (see `water_depth`).
        assert_eq!(cell.water_depth(Vec3::new(12.0, 12.0, 0.0)), 0.45);
        cell.water = Water::Entirely;
        assert_eq!(cell.water_depth(Vec3::new(2.0, 2.0, 0.0)), 0.9);
        cell.water = Water::NotWater;
        assert_eq!(cell.water_depth(Vec3::new(2.0, 2.0, 0.0)), 0.0);
    }

    #[test]
    fn a_cell_picks_the_triangle_that_owns_a_point() {
        let land = FlatLandscape::slope(0x0102_0001, 5.0, Vec3::Z);
        let cell = land.cell(0x0102_0001).unwrap();
        // The SW-NE split: (2, 1) is in the lower triangle, (1, 2) in the upper.
        assert!(cell.terrain_poly(Vec3::new(2.0, 1.0, 0.0)).is_some());
        assert!(cell.terrain_poly(Vec3::new(1.0, 2.0, 0.0)).is_some());
        // Outside the cell entirely: no polygon (a neighbour owns it).
        assert!(cell.terrain_poly(Vec3::new(40.0, 40.0, 0.0)).is_none());
    }

    #[test]
    fn penetration_is_zero_for_a_body_standing_on_the_law() {
        use ac_types::frame::{quat_for_heading, Frame};
        use ac_types::position::Position;
        use ac_types::LandcellId;
        let land = FlatLandscape::slope(0x0102_0001, 5.0, Vec3::Z);
        let body = Body::player();
        let stand = |z: f32| {
            Position::new(
                LandcellId(0x0102_0001),
                Frame::new(Vec3::new(6.0, 4.0, z), quat_for_heading(0.0)).unwrap(),
            )
        };
        assert_eq!(land.penetration(&stand(5.005), &body), 0.0);
        assert!(land.penetration(&stand(4.5), &body) > 0.4);
        assert_eq!(land.penetration(&stand(9.0), &body), 0.0);
        assert_eq!(land.ground_z(&stand(5.005)), Some(5.0));
    }
}

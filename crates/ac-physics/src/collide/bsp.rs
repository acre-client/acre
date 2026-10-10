//! The BSP tree walks — `specs/physics/bsp.md`.
//!
//! A BSP tree is a plane-partition of one cell's (or one object's) polygon set,
//! walked by six methods on `BSPNODE` that `BSPLEAF` overrides. This module is
//! those six walks, the three **cell**-tree walks beside them, and the polygon
//! predicates the leaves call. It reads no records and no clock: [`Node`] and
//! [`NPoly`] are handed to it, exactly as [`super::LandCell`] is.
//!
//! # The one shape the whole file is made of
//!
//! Every interior-node walk prunes on the node's bounding sphere, takes the
//! signed distance `d = N·c + plane.d`, and compares it against `r − F_EPSILON`
//! (§1):
//!
//! | `d` | children visited |
//! |---|---|
//! | `d ≥ r − F_EPSILON` | **pos only** |
//! | `d ≤ −(r − F_EPSILON)` | **neg only** |
//! | otherwise | **both, pos first** |
//!
//! The band is `r − F_EPSILON`, not `r`; at exactly that value the pos arm is
//! taken alone (§4). [`side`] is the one place that decision is written and
//! [`tests`] probes both sides of the boundary.
//!
//! # Four things that are easy to get backwards, and are pinned here
//!
//! * **`BSPLEAF::point_intersects_solid` reads `num_polys`, not `solid`** (§3.2).
//!   A point is inside solid iff the leaf the plane descent lands in has
//!   polygons at all.
//! * **`sphere_intersects_solid`'s straddle arm passes the caller's flag down
//!   only on the side the sphere's centre is on**; the other side gets `0`
//!   (§3.2).
//! * **`find_walkable` keeps the last polygon its BUDGET accepts and visits
//!   both children unconditionally**; `hits_walkable` short-circuits on the
//!   first (§4, corrected by A·R107 — "the last that passes" was the old
//!   reading, and on a triangulated flat floor the difference is which
//!   triangle ends up in the walkable slot).
//! * **A CELL node has no sphere**, so the sphere prune must be skipped there —
//!   and its walks use a different slack (`r + 0.01` for spheres, `±F_EPSILON`
//!   for points and boxes), never `r − F_EPSILON` (§3.3/§4).
//!
//! # Where this reads more into the spec than the spec states
//!
//! Three polygon predicates are named but not transcribed in `bsp.md` §5, so
//! this module supplies its own, exactly as `bsp.md` §6 B's own implementation
//! did — which is why its §6 C2 result is stated as a *lower* bound:
//!
//! * `polygon_hits_sphere_slow_but_sure` → [`NPoly::hits_sphere`], the distance
//!   from the sphere centre to the closest point of the convex polygon. **Its
//!   band is `r − F_EPSILON` and that half is CONFIRMED** (§3.7, A·R107, from
//!   the `FSUB [F_EPSILON]`); what stays DERIVED is the closest-point form of
//!   the polygon test around it.
//! * `adjust_sphere_to_plane` → [`NPoly::adjust_sphere_to_plane`]. **No longer
//!   a substitution**: §3.7's row gives the whole body — `du = N·offset`, the
//!   two `t` arms, `wi = (1 − t)·walk_interp`, the `wi < walk_interp` and
//!   `wi ≥ −0.5` (double) acceptance, and the in-place move — and this is that
//!   body (A·R107).
//! * `adjust_to_placement_poly` → [`NPoly::push_off`], the same lift along the
//!   plane normal.
//!
//! `TraceRay` (vslot +0x14) and the drawing-side portal walk are out of scope in
//! the spec and out of scope here (§5).

use glam::Vec3;

use super::{Plane, Sphere, F_EPSILON};

/// `bsp.md` §3.3: the cell walks' slack — a literal `0.01`, **not** `F_EPSILON`.
pub const CELL_SPHERE_SLACK: f32 = 0.01;

/// `polygon_hits_sphere_slow_but_sure`'s band: a separation vector counts as a
/// hit iff its length is `≤ radius − F_EPSILON` (`bsp.md` §3.7, A·R107).
///
/// Free rather than a method because two polygon types answer it — the cell
/// BSP's [`NPoly`] and a static's [`super::Poly`] — and a second transcription
/// of a one-line band is exactly how the two would come to disagree.
pub fn band_hit(separation: Vec3, radius: f32) -> bool {
    let lim = radius - F_EPSILON;
    lim >= 0.0 && separation.length_squared() <= lim * lim
}

/// `CPolygon::check_small_walkable` / `CPolygon::check_walkable` — the footprint
/// test of `bsp.md` §3.7.1, with the in-plane slack `lim2` (already squared) as
/// the caller's.
///
/// The two retail bodies are byte-identical but for one `FMUL` by the `0.25f`
/// literal, so they are one body here with the slack passed in:
/// `check_small_walkable` supplies `(r/2)²` and `check_walkable` supplies `r²`
/// on a sphere `SPHEREPATH::check_walkables` has already halved in place. Both
/// routes therefore apply the same `r/2`, which is what §3.7.1 says.
pub fn footprint_inside(verts: &[Vec3], plane: Plane, s: &Sphere, up: Vec3, lim2: f32) -> bool {
    let n = plane.normal;
    let du = up.dot(n);
    if du.abs() < F_EPSILON {
        // The polygon is edge-on to `up`: there is no footprint.
        return false;
    }
    // Distance from the CENTRE to the plane, measured ALONG `up` — not along
    // `N`, which would confirm everything (§3.7.1's first trap).
    let t = plane.dist(s.center) / du;
    let p = s.center - up * t;

    let count = verts.len();
    let mut inside = true;
    for i in 0..count {
        let a = verts[(i + count - 1) % count];
        let b = verts[i];
        let e = b - a;
        let c = n.cross(e);
        let d = p - a;
        let s_dot = d.dot(c);
        if s_dot < 0.0 {
            // Outside this edge. Further than the slack from the edge LINE is a
            // hard reject; otherwise the foot of the perpendicular has to land
            // on the segment itself.
            if c.length_squared() * lim2 < s_dot * s_dot {
                return false;
            }
            let u = d.dot(e);
            if (0.0..=e.length_squared()).contains(&u) {
                return true;
            }
            inside = false;
        }
        if d.length_squared() <= lim2 {
            // ... or within the slack of vertex `A`.
            return true;
        }
    }
    inside
}

/// A convex collision polygon (unlike [`super::Poly`] the normal is **not** re-oriented
/// upward) and a BSP node — **item ST6:** the GFXOBJ record's own collision face,
/// held by the store in `ac-world` (`ac_world::physgeom`), which this crate reads and
/// never copies. The walk's arithmetic over them is [`NPolyWalk`] and the node prune.
pub use ac_world::physgeom::{NPoly, Node};

/// The walk's polygon tests (`collision.md` §3.6, `bsp.md` §3.1) over the record's
/// polygon ([`NPoly`], item ST6).
pub trait NPolyWalk {
    fn find_crossed_edge(&self, center: Vec3, up: Vec3) -> Option<(usize, Vec3)>;
    fn closest_point(&self, p: Vec3) -> Vec3;
    fn contains_projected(&self, p: Vec3) -> bool;
    fn hits_sphere(&self, s: &Sphere) -> bool;
    fn pos_hits_sphere_slot(&self, s: &Sphere, motion: Vec3) -> (bool, bool);
    fn pos_hits_sphere(&self, s: &Sphere, motion: Vec3) -> bool;
    fn walkable_hits_sphere(&self, s: &Sphere, up: Vec3, allowance: f32) -> bool;
    fn check_small_walkable(&self, s: &Sphere, up: Vec3) -> bool;
    fn check_walkable(&self, s: &Sphere, up: Vec3) -> bool;
    fn adjust_sphere_to_plane(&self, s: &mut Sphere, offset: Vec3, walk_interp: f32)
        -> Option<f32>;
    fn push_off(&self, s: &Sphere) -> Vec3;
    fn touch_time(&self, from: Vec3, m: Vec3, r: f32) -> f64;
}

impl NPolyWalk for NPoly {
    /// **`CPolygon::find_crossed_edge(sphere, up, out)`** (`collision.md`
    /// §3.6.1, A·R198): the FIRST edge, in vertex order, that the sphere's
    /// centre — dropped along `up` onto the polygon's plane — lies outside of,
    /// as that edge's unit in-plane normal **pointing INTO the polygon**. Not
    /// the edge's direction; the radius is never read; the projection is along
    /// `up`, not along `N`; `|N·up| < F_EPSILON` is the only early-out; and the
    /// loop starts at `V[n−1] → V[0]`, so a corner takes the earlier edge.
    /// `None` when the centre is inside every edge (or the early-out fires).
    fn find_crossed_edge(&self, center: Vec3, up: Vec3) -> Option<(usize, Vec3)> {
        let n = self.plane.normal;
        let au = n.dot(up);
        if au.abs() < F_EPSILON {
            return None;
        }
        let t = (n.dot(center) + self.plane.d) / au;
        let q = center - up * t;
        let count = self.verts.len();
        let mut prev = count.checked_sub(1)?;
        for i in 0..count {
            let a = self.verts[prev];
            let b = self.verts[i];
            prev = i;
            let e = b - a;
            let c = n.cross(e);
            if (q - a).dot(c) < 0.0 {
                // No guard on |C| in retail either: no shipped polygon has a
                // zero-length edge (§3.6.1).
                return Some((i, c / c.length()));
            }
        }
        None
    }

    /// The closest point of the convex polygon to `p`: the projection when it
    /// falls inside, otherwise the closest point of the closest edge.
    fn closest_point(&self, p: Vec3) -> Vec3 {
        let n = self.plane.normal;
        let proj = p - n * self.plane.dist(p);
        if self.contains_projected(proj) {
            return proj;
        }
        let mut best = self.verts[0];
        let mut best_d = f32::INFINITY;
        for i in 0..self.verts.len() {
            let a = self.verts[i];
            let b = self.verts[(i + 1) % self.verts.len()];
            let ab = b - a;
            let len_sq = ab.length_squared();
            let t = if len_sq <= 0.0 {
                0.0
            } else {
                (ab.dot(p - a) / len_sq).clamp(0.0, 1.0)
            };
            let q = a + ab * t;
            let d = (q - p).length_squared();
            if d < best_d {
                best_d = d;
                best = q;
            }
        }
        best
    }

    /// Is a point *already on the plane* inside the convex outline? One sign
    /// test per edge against the polygon's own normal — the 3-D form of
    /// `point_in_poly2D`, with no axis dropped (`pipeline.md` §3.9's rule).
    fn contains_projected(&self, p: Vec3) -> bool {
        let n = self.plane.normal;
        for i in 0..self.verts.len() {
            let a = self.verts[i];
            let b = self.verts[(i + 1) % self.verts.len()];
            if (b - a).cross(p - a).dot(n) < -F_EPSILON {
                return false;
            }
        }
        true
    }

    /// `CPolygon::polygon_hits_sphere_slow_but_sure` — sphere against the convex
    /// polygon, **both faces** (DERIVED, see the module docs).
    ///
    /// **The band is `r − F_EPSILON`, not `r`** (`bsp.md` §3.7 / `collision.md`
    /// §3.6, A·R107 from the bytes: `FLD r; FSUB [F_EPSILON]`, `FCOMPP` against
    /// `|c·N + d|`). A sphere resting exactly `r` from its floor MISSES it by
    /// 0.2 mm, **by design** — every walkable walk in retail is fed a sphere the
    /// step has already MOVED (`step_down` lowers by its height, the
    /// confirmation probe by the clamped depth, the step-up sweep tests the
    /// un-lowered sphere precisely so the floor under it is not re-found).
    ///
    /// The stairs landing (`1190742`) measured the settled body missing its own
    /// floor by 5 µm and read that as a `<=` that wanted loosening; it is the
    /// opposite. **Move the sphere, never the operator.**
    fn hits_sphere(&self, s: &Sphere) -> bool {
        if self.verts.len() < 3 {
            return false;
        }
        band_hit(self.closest_point(s.center) - s.center, s.radius)
    }

    /// `CPolygon::pos_hits_sphere` as `bsp.md` §3.1.2 states it: the band test
    /// FIRST ([`Self::hits_sphere`]), which writes the caller's polygon slot on
    /// ANY hit, then the motion test — the return is the hit only when
    /// `motion·N < 0`, a face the body is moving *into* (§3.7). Returns
    /// `(band, front)`; `front` implies `band`.
    fn pos_hits_sphere_slot(&self, s: &Sphere, motion: Vec3) -> (bool, bool) {
        if !self.hits_sphere(s) {
            return (false, false);
        }
        (true, motion.dot(self.plane.normal) < 0.0)
    }

    /// `pos_hits_sphere`'s RETURN alone — the front-face hit.
    fn pos_hits_sphere(&self, s: &Sphere, motion: Vec3) -> bool {
        self.pos_hits_sphere_slot(s, motion).1
    }

    /// `CPolygon::walkable_hits_sphere` — **`up·N > allowance` first**, then
    /// [`Self::hits_sphere`] (§3.7). The double call to the fast test, whose
    /// answer the retail body discards, is shipped debug residue and is
    /// behaviourally a no-op; it is not reproduced.
    fn walkable_hits_sphere(&self, s: &Sphere, up: Vec3, allowance: f32) -> bool {
        if up.dot(self.plane.normal) <= allowance {
            return false;
        }
        self.hits_sphere(s)
    }

    /// `CPolygon::check_small_walkable` — the **footprint** test of `bsp.md`
    /// §3.7.1.
    ///
    /// Nothing here moves a sphere. The sphere's **centre** is projected along
    /// `up` — not along the polygon's normal — onto the polygon's own plane,
    /// and the question is whether that one footprint point lies inside the
    /// outline with `radius / 2` of **in-plane** slack. The "halving" in the
    /// name is that slack and nothing else; the sphere's distance from the
    /// plane is divided out rather than tested.
    ///
    /// Four things §3.7.1 pins by direction and operand, each reproduced here:
    ///
    /// * the projection is along `up` (`SPHEREPATH::localspace_z`), so on a
    ///   slope a resting body's vertical axis sits `radius · sin θ` from the
    ///   contact point and the predicate stops confirming once that exceeds the
    ///   polygon's own extent plus `r/2`. Projecting along `N` instead confirms
    ///   *everything* — 5,033 of 5,033 rather than 4,423 — which is why the
    ///   count alone cannot settle the anchor and the instructions must.
    /// * `s < 0` is the **outside** arm, and `C = N × E` points **into** the
    ///   polygon under the winding `make_plane` takes its normal from.
    /// * both accept comparisons are `≤`, not `<`.
    /// * the loop exit returns the INSIDE flag, seeded `true` and cleared only
    ///   by an outside-but-near edge — so a polygon with no points returns
    ///   `true`.
    ///
    /// The edge walk takes `A` from the **previous** vertex (`i + n − 1`) and
    /// `B` from `i`, so `i = 0` wraps to the last vertex.
    ///
    /// `CPolygon::check_walkable` is this body with the `× 0.25` removed — its
    /// slack is the full radius of whatever sphere it is handed, and
    /// `SPHEREPATH::check_walkables` hands it one it has just halved in place,
    /// so the two paths apply the same `r/2` by two routes. Only this one is
    /// reachable from the client's walks (`hits_walkable`'s leaf loop is
    /// §3.7.1's single caller), so the sibling is not transcribed.
    fn check_small_walkable(&self, s: &Sphere, up: Vec3) -> bool {
        footprint_inside(&self.verts, self.plane, s, up, s.radius * s.radius * 0.25)
    }

    /// `CPolygon::check_walkable` (0x138e60) — [`Self::check_small_walkable`]'s
    /// sibling with the `× 0.25` removed, so its in-plane slack is the **full**
    /// radius of whatever sphere it is handed.
    ///
    /// Its one caller is `SPHEREPATH::check_walkables`, which hands it a sphere
    /// whose radius it has just **halved in place** — so the two paths apply the
    /// same `r/2` by two routes (`bsp.md` §3.7.1). It is transcribed now
    /// because A·R107 made that path reachable: `check_walkable`'s arm 2 is the
    /// recorded polygon's footprint, and the halving is in the SLOT, which is
    /// why it cannot be folded into the caller as "pass r/2".
    fn check_walkable(&self, s: &Sphere, up: Vec3) -> bool {
        footprint_inside(&self.verts, self.plane, s, up, s.radius * s.radius)
    }

    /// `CPolygon::adjust_sphere_to_plane` (0x138210) — **the sweep's lift AND
    /// the walk's budget**, in the exact arithmetic `bsp.md` §3.7 pins
    /// (A·R107).
    ///
    /// `offset` is the sweep `BSPTREE::step_sphere_down` builds beside the
    /// sphere — `−step_down_amt · walk_interp` along the path's up axis
    /// (§3.4) — and the whole of the acceptance is here, not in the caller:
    ///
    /// ```text
    /// du = N·offset
    /// |du| <= F_EPSILON              -> reject (edge-on to the sweep)
    /// t   = (dist - r)/du    for du < -F_EPSILON     <- the arm every walkable takes
    ///     = (-r - dist)/du   for du >  F_EPSILON
    /// wi  = (1 - t) * walk_interp
    /// accept iff wi < walk_interp AND wi >= -0.5     <- a DOUBLE, not terrain's float -0.1
    /// then centre -= t*offset, IN PLACE, and walk_interp := wi
    /// ```
    ///
    /// Two constants, two paths: the terrain budget in
    /// [`super::Transition::validate_walkable`] is a float `-0.1` and this one
    /// is a double `-0.5` (`collision.md` §3.6). Written as an `f64` compare so
    /// the difference is visible rather than a typo waiting to be "tidied".
    ///
    /// With the body's start bottom at 0, a sweep of `amt` and a floor at
    /// height `f`, the two windows this produces are `§3.6`'s own: the **band**
    /// (from [`Self::hits_sphere`]) `-amt + ε <= f <= 2r - amt - ε`, and the
    /// **budget** (here) `-amt < f <= 0.5·amt`.
    ///
    /// Returns the new `walk_interp` on acceptance, having moved `s`.
    fn adjust_sphere_to_plane(
        &self,
        s: &mut Sphere,
        offset: Vec3,
        walk_interp: f32,
    ) -> Option<f32> {
        let n = self.plane.normal;
        let du = n.dot(offset);
        if du.abs() <= F_EPSILON {
            return None;
        }
        let dist = self.plane.dist(s.center);
        let t = if du < 0.0 {
            (dist - s.radius) / du
        } else {
            (-s.radius - dist) / du
        };
        let wi = (1.0 - t) * walk_interp;
        if wi >= walk_interp || (wi as f64) < -0.5 {
            return None;
        }
        s.center -= offset * t;
        Some(wi)
    }

    /// `CPolygon::adjust_to_placement_poly` — push the sphere off the polygon
    /// along the plane normal until it clears (§3.5's push-out).
    fn push_off(&self, s: &Sphere) -> Vec3 {
        let d = self.plane.dist(s.center);
        let want = if d >= 0.0 { s.radius } else { -s.radius };
        self.plane.normal * (want - d)
    }

    /// **`CPolygon::adjust_sphere_to_poly`'s touch time** (`collision.md` §3.3.2,
    /// A·R378): `dist = N·from + d`; `|dist| < r` ⇒ 1.0 (already within `r` of the plane);
    /// `|N·m| < F_EPSILON` ⇒ 0.0 (parallel motion); else `((dist > 0 ? r : −r) − dist) /
    /// (N·m)` — the analytic touch along `from → from + m`.
    fn touch_time(&self, from: Vec3, m: Vec3, r: f32) -> f64 {
        let dist = f64::from(self.plane.dist(from));
        let r = f64::from(r);
        if dist.abs() < r {
            return 1.0;
        }
        let nm = f64::from(self.plane.normal.dot(m));
        if nm.abs() < f64::from(F_EPSILON) {
            return 0.0;
        }
        ((if dist > 0.0 { r } else { -r }) - dist) / nm
    }
}

/// **`BSPTREE::adjust_to_plane(sphere, from, poly, out_pt)`** — `collision.md` §3.3.2
/// (A·R378), item CV1 (it was `bsp.md` §3.6's bisection-only reading, seeded `hi = 1`).
/// `m = sphere.center − from`; the result is a centre on `from → from + m`. The SEED loop
/// takes the analytic touch time against `poly` (1.0 ends it), places the sphere there and
/// asks `root.sphere_intersects_poly(sphere, m)`: clear ⇒ `lo = t`; a hit ⇒ `hi = t` and
/// `poly` becomes the polygon just hit (the re-seed), the one counter `k` += 1, and 15
/// consecutive hit seeds ⇒ `None` (the only failure). Then the BISECTION (doubles): `mid`,
/// a hit ⇒ `hi`, else `lo`; stop when `hi − lo < 0.02` or the shared counter reaches 15.
/// The answer is the sphere at `lo`, the last CLEAR placement.
pub fn adjust_to_plane(
    root: &Node,
    polys: &[NPoly],
    s: &Sphere,
    from: Vec3,
    mut poly: u16,
) -> Option<Vec3> {
    let m = s.center - from;
    let at = |t: f64| Sphere {
        center: from + m * t as f32,
        radius: s.radius,
    };
    let hits =
        |t: f64, slot: &mut Option<u16>| sphere_intersects_poly(root, polys, &at(t), m, slot);
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    let mut k = 0u32;
    while let Some(p) = polys.get(poly as usize) {
        let t = p.touch_time(from, m, s.radius);
        if t == 1.0 {
            break;
        }
        let mut slot = None;
        if !hits(t, &mut slot) {
            lo = t;
            break;
        }
        hi = t;
        k += 1;
        if let Some(next) = slot {
            poly = next;
        }
        if k >= 15 {
            return None;
        }
    }
    loop {
        let mid = (lo + hi) * 0.5;
        if hits(mid, &mut None) {
            hi = mid;
        } else {
            lo = mid;
        }
        if hi - lo < 0.02 {
            break;
        }
        k += 1;
        if k >= 15 {
            break;
        }
    }
    Some(at(lo).center)
}

/// `CSphere::find_time_of_collision` (`collision.md` §3.3.1) — "the quadratic for
/// the fraction of the step at which the sphere first touches": the smallest
/// `u ∈ [0, 1]` with `|from + u·(to − from) − centre| = reach`, where `reach` is
/// the two radii summed. `None` when there is no real root in the step, or the
/// sphere already overlaps at `from` (the root is behind it).
pub fn time_of_collision(from: Vec3, to: Vec3, centre: Vec3, reach: f32) -> Option<f32> {
    let d = to - from;
    let m = from - centre;
    let a = d.dot(d);
    if a <= F_EPSILON * F_EPSILON {
        return None;
    }
    let b = 2.0 * m.dot(d);
    let c = m.dot(m) - reach * reach;
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return None;
    }
    let u = (-b - disc.sqrt()) / (2.0 * a);
    (0.0..=1.0).contains(&u).then_some(u)
}

/// The node prune over the record's node ([`Node`], item ST6).
trait NodeWalk {
    fn sphere_hit(&self, s: &Sphere) -> bool;
}

impl NodeWalk for Node {
    /// The node's own bounding-sphere prune. A node with no sphere (a CELL
    /// node) prunes nothing — the alternative, reading a sphere field that the
    /// constructor never wrote, is §4's named trap.
    fn sphere_hit(&self, s: &Sphere) -> bool {
        match &self.sphere {
            None => true,
            Some(n) => {
                let d = n.radius + s.radius;
                (n.center - s.center).length_squared() <= d * d
            }
        }
    }
}

/// Which children §1's three-way rule selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Pos,
    Neg,
    Both,
}

/// §1's three-way rule, in the one place it is written.
///
/// The band is `r − F_EPSILON`: at exactly `d = r − F_EPSILON` the **pos** arm
/// is taken alone, and a hair under it both are.
pub fn side(d: f32, r: f32) -> Side {
    let band = r - F_EPSILON;
    if d >= band {
        Side::Pos
    } else if d <= -band {
        Side::Neg
    } else {
        Side::Both
    }
}

fn child(n: &Node, s: Side) -> (Option<&Node>, Option<&Node>) {
    match s {
        Side::Pos => (n.pos.as_deref(), None),
        Side::Neg => (n.neg.as_deref(), None),
        Side::Both => (n.pos.as_deref(), n.neg.as_deref()),
    }
}

// ---- the six virtual walks (§3.2) ---------------------------------------------------

/// vslot +0x04 — "does this sphere touch a face I am moving into?" Children pos
/// then neg, short-circuiting on the first FRONT-face hit. `slot` is
/// `pos_hits_sphere`'s polygon out-slot (`bsp.md` §3.1.2): written on ANY band
/// hit, BEFORE the motion test, so when this returns `false` with `slot` set the
/// sphere overlaps a polygon it is moving away from or along — the "neg poly"
/// `find_collisions` reads in both of its `collide == 0` branches (item PB2).
/// On a `true` the slot is the front-face polygon (written just before the
/// return), which is where §3.1's `set_collide(global N)` takes its normal.
pub fn sphere_intersects_poly(
    n: &Node,
    polys: &[NPoly],
    s: &Sphere,
    motion: Vec3,
    slot: &mut Option<u16>,
) -> bool {
    if !n.sphere_hit(s) {
        return false;
    }
    if n.leaf {
        // §3.2's leaf test: polygons first, then the (already taken) sphere
        // hit, then the polygons in order — the loop runs on past a slot-only
        // hit and returns on the first front-face one (`sip.loop`).
        for i in &n.polys {
            let Some(p) = polys.get(*i as usize) else {
                continue;
            };
            let (band, front) = p.pos_hits_sphere_slot(s, motion);
            if band {
                *slot = Some(*i);
            }
            if front {
                return true;
            }
        }
        return false;
    }
    let (a, b) = child(n, side(n.plane.dist(s.center), s.radius));
    if let Some(c) = a {
        if sphere_intersects_poly(c, polys, s, motion, slot) {
            return true;
        }
    }
    if let Some(c) = b {
        if sphere_intersects_poly(c, polys, s, motion, slot) {
            return true;
        }
    }
    false
}

/// vslot +0x08 — "is this sphere inside solid?" The `flag` is §3.1's
/// `solid_check`, and the straddle arm passes it down **only on the side the
/// centre is on**.
pub fn sphere_intersects_solid(n: &Node, polys: &[NPoly], s: &Sphere, flag: bool) -> bool {
    if !n.sphere_hit(s) {
        return false;
    }
    if n.leaf {
        // Guard order is load-bearing (§3.2): an empty leaf is never solid,
        // whatever the flag says.
        if n.polys.is_empty() {
            return false;
        }
        if flag && n.solid {
            return true;
        }
        return n
            .polys
            .iter()
            .filter_map(|i| polys.get(*i as usize))
            .any(|p| p.hits_sphere(s));
    }
    let d = n.plane.dist(s.center);
    match side(d, s.radius) {
        Side::Pos => n
            .pos
            .as_deref()
            .is_some_and(|c| sphere_intersects_solid(c, polys, s, flag)),
        Side::Neg => n
            .neg
            .as_deref()
            .is_some_and(|c| sphere_intersects_solid(c, polys, s, flag)),
        Side::Both => {
            // §3.2: `d < 0` ⇒ pos gets 0 and neg gets `flag`; otherwise pos gets
            // `flag` and neg gets 0. Pos is visited first either way.
            let (pf, nf) = if d < 0.0 {
                (false, flag)
            } else {
                (flag, false)
            };
            if let Some(c) = n.pos.as_deref() {
                if sphere_intersects_solid(c, polys, s, pf) {
                    return true;
                }
            }
            if let Some(c) = n.neg.as_deref() {
                if sphere_intersects_solid(c, polys, s, nf) {
                    return true;
                }
            }
            false
        }
    }
}

/// vslot +0x0C — a pure plane descent with no sphere and no radius: one child
/// per node, and the leaf answers **`num_polys != 0`**, never `solid` (§3.2).
pub fn point_intersects_solid(n: &Node, p: Vec3) -> bool {
    if n.leaf {
        return !n.polys.is_empty();
    }
    let next = if n.plane.dist(p) >= 0.0 {
        n.pos.as_deref()
    } else {
        n.neg.as_deref()
    };
    match next {
        Some(c) => point_intersects_solid(c, p),
        None => false,
    }
}

/// vslot +0x10 — `BSPNODE::sphere_intersects_solid_poly(sphere, radius, &solid, &poly, flag)`
/// (`bsp.md` §3.2, the A·R416 note; item TP6). §1's three-way rule against `radius` — the
/// caller's (§3.5's doubled one) only widens the straddle; the node sphere and the leaf's
/// polygon test use `s`, the `CSphere` itself. A straddle walks the centre's side first with
/// `flag`: a polygon recorded → the node returns `*solid`; else it walks the other side with
/// `flag = 0` and returns THAT child's answer — a solid flag met on the centre's side is then
/// discarded. A leaf sets `*solid` when `flag ∧ solid` before its polygon test, records the
/// first `hits_sphere` polygon, and answers `*solid` (an empty leaf answers 0).
///
/// Returns `(the walk's answer, the first polygon index)`.
pub fn sphere_intersects_solid_poly(
    n: &Node,
    polys: &[NPoly],
    s: &Sphere,
    radius: f32,
    flag: bool,
) -> (bool, Option<u16>) {
    let mut solid = false;
    let mut hit = None;
    let answer = walk_solid_poly(n, polys, s, radius, flag, &mut solid, &mut hit);
    (answer, hit)
}

fn walk_solid_poly(
    n: &Node,
    polys: &[NPoly],
    s: &Sphere,
    radius: f32,
    flag: bool,
    solid: &mut bool,
    hit: &mut Option<u16>,
) -> bool {
    if hit.is_some() {
        return *solid;
    }
    if !n.sphere_hit(s) {
        return false;
    }
    if n.leaf {
        if flag && n.solid {
            *solid = true;
        }
        if n.polys.is_empty() {
            return false;
        }
        for i in &n.polys {
            if polys.get(*i as usize).is_some_and(|p| p.hits_sphere(s)) {
                *hit = Some(*i);
                break;
            }
        }
        return *solid;
    }
    let d = n.plane.dist(s.center);
    match side(d, radius) {
        Side::Pos => n
            .pos
            .as_deref()
            .is_some_and(|c| walk_solid_poly(c, polys, s, radius, flag, solid, hit)),
        Side::Neg => n
            .neg
            .as_deref()
            .is_some_and(|c| walk_solid_poly(c, polys, s, radius, flag, solid, hit)),
        Side::Both => {
            // The centre's own side first, with the flag; the other side with `flag = 0`.
            let (first, second) = if d >= 0.0 {
                (n.pos.as_deref(), n.neg.as_deref())
            } else {
                (n.neg.as_deref(), n.pos.as_deref())
            };
            if let Some(c) = first {
                walk_solid_poly(c, polys, s, radius, flag, solid, hit);
            }
            if hit.is_some() {
                return *solid;
            }
            second.is_some_and(|c| walk_solid_poly(c, polys, s, radius, false, solid, hit))
        }
    }
}

/// The accepted result of [`find_walkable`]: which polygon, where the shared
/// sphere's centre ended up, and what the walk left of the budget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Walkable {
    pub poly: u16,
    /// The LIFTED centre — `SPHEREPATH::set_walkable` is handed this sphere, so
    /// it is also what `check_walkables` later footprints (`bsp.md` §3.4).
    pub center: Vec3,
    /// `path->walk_interp` as the walk left it.
    pub walk_interp: f32,
}

/// vslot +0x18 — the floor finder, and the BSP half of `bsp.md` §3.4's
/// `step_sphere_down`.
///
/// **Both children are always visited, pos first, with no short-circuit**, and
/// the walk keeps the last polygon [`NPoly::adjust_sphere_to_plane`] ACCEPTS
/// — which is not the same as "the last that passes" and not "the highest"
/// (§4, corrected by A·R107). The leaf hands **one shared sphere** to both
/// calls; each acceptance lifts that sphere in place and shrinks
/// `walk_interp` by `(1 − t)`, so a later polygon must be above the current
/// rest (a coplanar or lower one now misses [`NPoly::hits_sphere`]'s band at
/// `dist = r`) and must still leave `wi < walk_interp`.
///
/// Four consequences §4 names, all of them arithmetic rather than prose — which
/// is why this implements the arithmetic and asserts nothing about "highest":
///
/// * a lift that consumes the whole sweep (`t = 1`, `wi = 0`) FREEZES the
///   choice: a higher polygon later in the walk fails `0 < 0`;
/// * while the budget stays positive the higher polygon wins in either order;
/// * a polygon above the start makes `wi` negative and nothing else is taken;
/// * **on a triangulated flat floor the recorded triangle is the FIRST the
///   lowered sphere overlaps in walk order** — not necessarily the one under
///   the body. That is the sliver neighbour, and it is exactly why
///   `collision.md` §3.6's footprint confirmation must fall through to the
///   probe instead of refusing.
///
/// `offset` is the sweep (`−step_down_amt · walk_interp` along `up`); `s` is
/// the sphere the *step* has already moved — lowered by `step_down`, or NOT
/// lowered at all for a step-up.
pub fn find_walkable(
    n: &Node,
    polys: &[NPoly],
    s: &Sphere,
    offset: Vec3,
    up: Vec3,
    allowance: f32,
    walk_interp: f32,
) -> Option<Walkable> {
    let mut shared = *s;
    let mut wi = walk_interp;
    let mut out = None;
    walk_walkable(
        n,
        polys,
        &mut shared,
        offset,
        up,
        allowance,
        &mut wi,
        &mut out,
    );
    out.map(|poly| Walkable {
        poly,
        center: shared.center,
        walk_interp: wi,
    })
}

#[allow(clippy::too_many_arguments)]
fn walk_walkable(
    n: &Node,
    polys: &[NPoly],
    s: &mut Sphere,
    offset: Vec3,
    up: Vec3,
    allowance: f32,
    walk_interp: &mut f32,
    out: &mut Option<u16>,
) {
    // The prune reads the sphere as the walk has lifted it so far: one sphere,
    // one position, exactly as the retail leaf passes the same `CSphere*` to
    // both of its calls.
    if !n.sphere_hit(s) {
        return;
    }
    if n.leaf {
        for i in &n.polys {
            let Some(p) = polys.get(*i as usize) else {
                continue;
            };
            if !p.walkable_hits_sphere(s, up, allowance) {
                continue;
            }
            if let Some(wi) = p.adjust_sphere_to_plane(s, offset, *walk_interp) {
                *walk_interp = wi;
                *out = Some(*i);
            }
        }
        return;
    }
    let (a, b) = child(n, side(n.plane.dist(s.center), s.radius));
    if let Some(c) = a {
        walk_walkable(c, polys, s, offset, up, allowance, walk_interp, out);
    }
    if let Some(c) = b {
        walk_walkable(c, polys, s, offset, up, allowance, walk_interp, out);
    }
}

/// vslot +0x1C — "is there walkable ground here?" Pos then neg, short-circuiting
/// on the **first** polygon that passes both the slope gate and the half-radius
/// confirmation.
pub fn hits_walkable(n: &Node, polys: &[NPoly], s: &Sphere, up: Vec3, allowance: f32) -> bool {
    if !n.sphere_hit(s) {
        return false;
    }
    if n.leaf {
        return n
            .polys
            .iter()
            .filter_map(|i| polys.get(*i as usize))
            .any(|p| p.walkable_hits_sphere(s, up, allowance) && p.check_small_walkable(s, up));
    }
    let (a, b) = child(n, side(n.plane.dist(s.center), s.radius));
    if let Some(c) = a {
        if hits_walkable(c, polys, s, up, allowance) {
            return true;
        }
    }
    if let Some(c) = b {
        if hits_walkable(c, polys, s, up, allowance) {
            return true;
        }
    }
    false
}

// ---- the cell tree: a chain of half-spaces (§3.3) ------------------------------------

/// `CCellStruct::sphere_intersects_cell`'s three answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellHit {
    Outside,
    Partially,
    Entirely,
}

/// `BSPNODE::point_inside_cell_bsp` — inside is the non-negative side of every
/// plane in the chain, with an `F_EPSILON` skin. **The terminator's plane is
/// evaluated**: the loop tests the current node before stepping to `pos_node`
/// (§3.3).
pub fn point_inside_cell(root: &Node, p: Vec3) -> bool {
    let mut cur = Some(root);
    while let Some(n) = cur {
        if n.plane.dist(p) < -F_EPSILON {
            return false;
        }
        cur = n.pos.as_deref();
    }
    true
}

/// `BSPNODE::sphere_intersects_cell_bsp` — tolerance `radius + 0.01`, a literal
/// and not `F_EPSILON` (§3.3).
pub fn sphere_intersects_cell(root: &Node, s: &Sphere) -> CellHit {
    let tol = s.radius + CELL_SPHERE_SLACK;
    let mut cur = Some(root);
    while let Some(n) = cur {
        let d = n.plane.dist(s.center);
        if d <= -tol {
            return CellHit::Outside;
        }
        if d < tol {
            // Straddling: the rest of the chain decides, and anything but
            // OUTSIDE downgrades the whole answer to PARTIALLY.
            return match n.pos.as_deref() {
                None => CellHit::Partially,
                Some(c) => match sphere_intersects_cell(c, s) {
                    CellHit::Outside => CellHit::Outside,
                    _ => CellHit::Partially,
                },
            };
        }
        cur = n.pos.as_deref();
    }
    CellHit::Entirely
}

/// `BSPNODE::box_intersects_cell_bsp` — `m_vMin` first, and only if that corner
/// is NEGATIVE the remaining **seven**. All eight negative ⇒ outside (§3.3).
pub fn box_intersects_cell(root: &Node, min: Vec3, max: Vec3) -> bool {
    let mut cur = Some(root);
    while let Some(n) = cur {
        if n.plane.dist(min) < -F_EPSILON {
            let mut all_out = true;
            for i in 1..8 {
                let c = Vec3::new(
                    if i & 1 != 0 { max.x } else { min.x },
                    if i & 2 != 0 { max.y } else { min.y },
                    if i & 4 != 0 { max.z } else { min.z },
                );
                if n.plane.dist(c) >= -F_EPSILON {
                    all_out = false;
                    break;
                }
            }
            if all_out {
                return false;
            }
        }
        cur = n.pos.as_deref();
    }
    true
}

/// How many planes the chain holds — the census `bsp.md` §6 B2 counts.
pub fn chain_len(root: &Node) -> usize {
    let mut n = 0;
    let mut cur = Some(root);
    while let Some(c) = cur {
        n += 1;
        cur = c.pos.as_deref();
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(polys: Vec<u16>, solid: bool) -> Node {
        Node {
            plane: Plane::new(Vec3::Z, 0.0),
            sphere: Some(Sphere {
                center: Vec3::ZERO,
                radius: 1000.0,
            }),
            polys,
            solid,
            leaf: true,
            pos: None,
            neg: None,
        }
    }

    fn interior(pos: Node, neg: Node) -> Node {
        Node {
            // x = 0, positive side is +x.
            plane: Plane::new(Vec3::X, 0.0),
            sphere: Some(Sphere {
                center: Vec3::ZERO,
                radius: 1000.0,
            }),
            polys: Vec::new(),
            solid: false,
            leaf: false,
            pos: Some(Box::new(pos)),
            neg: Some(Box::new(neg)),
        }
    }

    fn floor(z: f32) -> NPoly {
        NPoly {
            verts: vec![
                Vec3::new(-5.0, -5.0, z),
                Vec3::new(5.0, -5.0, z),
                Vec3::new(5.0, 5.0, z),
                Vec3::new(-5.0, 5.0, z),
            ],
            plane: Plane::new(Vec3::Z, -z),
        }
    }

    #[test]
    fn the_straddle_band_is_r_minus_f_epsilon_on_both_sides() {
        let r = 0.5;
        // Exactly at the band: pos alone.
        assert_eq!(side(r - F_EPSILON, r), Side::Pos);
        // A hair under it: both.
        assert_eq!(side(r - F_EPSILON - 1e-6, r), Side::Both);
        assert_eq!(side(-(r - F_EPSILON), r), Side::Neg);
        assert_eq!(side(-(r - F_EPSILON) + 1e-6, r), Side::Both);
    }

    #[test]
    fn a_leaf_point_test_reads_num_polys_and_not_solid() {
        // The single easiest thing in the file to get backwards (§3.2).
        let empty_but_solid = leaf(Vec::new(), true);
        assert!(!point_intersects_solid(&empty_but_solid, Vec3::ZERO));
        let polys_but_not_solid = leaf(vec![0], false);
        assert!(point_intersects_solid(&polys_but_not_solid, Vec3::ZERO));
    }

    #[test]
    fn an_empty_leaf_is_never_solid_however_the_flag_is_set() {
        let n = leaf(Vec::new(), true);
        let s = Sphere {
            center: Vec3::ZERO,
            radius: 0.5,
        };
        assert!(!sphere_intersects_solid(&n, &[], &s, true));
    }

    #[test]
    fn the_straddle_arm_passes_the_flag_only_on_the_centres_own_side() {
        // pos child: solid, no polygons of its own beyond one that misses.
        // neg child: solid.
        let far = vec![NPoly {
            verts: vec![
                Vec3::new(100.0, 100.0, 0.0),
                Vec3::new(101.0, 100.0, 0.0),
                Vec3::new(101.0, 101.0, 0.0),
            ],
            plane: Plane::new(Vec3::Z, 0.0),
        }];
        let n = interior(leaf(vec![0], true), leaf(vec![0], true));
        // Centre a hair on the NEGATIVE side, straddling: only the neg child
        // sees the flag, so the pos child's `solid` must not answer.
        let s = Sphere {
            center: Vec3::new(-0.0001, 0.0, 0.0),
            radius: 0.5,
        };
        assert!(sphere_intersects_solid(&n, &far, &s, true));
        // With the flag off, neither side's `solid` counts and the polygon
        // misses, so the whole walk is clean.
        assert!(!sphere_intersects_solid(&n, &far, &s, false));
    }

    /// `bsp.md` §3.4's sweep for a probe of `amt` at full budget.
    fn sweep(amt: f32) -> Vec3 {
        Vec3::Z * -amt
    }

    #[test]
    fn find_walkable_keeps_the_last_the_budget_accepts_and_hits_walkable_the_first() {
        // Two floors in one leaf; the walk visits them in list order and the
        // SAME sphere is handed to both, lifted in place each time.
        let polys = vec![floor(0.0), floor(0.5)];
        let n = leaf(vec![0, 1], false);
        let s = Sphere {
            center: Vec3::new(0.0, 0.0, 0.4),
            radius: 0.48,
        };
        let w = find_walkable(
            &n,
            &polys,
            &s,
            sweep(0.75),
            Vec3::Z,
            super::super::consts::Z_FOR_LANDING,
            1.0,
        )
        .expect("a floor under the sphere");
        assert_eq!(w.poly, 1, "the last polygon the BUDGET accepts wins");
        // The lifted centre rests the sphere TANGENT to that plane.
        assert!((w.center.z - (0.5 + 0.48)).abs() < 1e-5, "{:?}", w.center);
        // Each acceptance multiplied the budget by (1 - t).
        assert!(
            w.walk_interp < 1.0 && w.walk_interp > 0.0,
            "{}",
            w.walk_interp
        );
        assert!(hits_walkable(
            &n,
            &polys,
            &s,
            Vec3::Z,
            super::super::consts::Z_FOR_LANDING
        ));
    }

    /// §3.7's band, from the bytes: `|dist| <= r - F_EPSILON`. A sphere resting
    /// exactly `r` from its floor MISSES it, and 10 um inside the boundary is
    /// still a miss — the operator is `<=` on `r - eps`, not on `r`.
    #[test]
    fn hits_sphere_band_is_r_minus_f_epsilon() {
        let f = floor(0.0);
        let at = |d: f32| Sphere {
            center: Vec3::new(0.0, 0.0, d),
            radius: 0.48,
        };
        assert!(
            !f.hits_sphere(&at(0.48)),
            "a resting sphere misses by 0.2 mm"
        );
        assert!(f.hits_sphere(&at(0.48 - F_EPSILON)), "exactly r - eps hits");
        assert!(
            !f.hits_sphere(&at(0.48 - F_EPSILON + 1e-5)),
            "10 um outside the band misses"
        );
    }

    /// §3.6's two windows for the player's indoor ground-follow (`amt` 0.75
    /// after §3.4's halving, `r` 0.48), with the body's start bottom at 0: a
    /// floor from 0.75 m below to 0.21 m above is landed on, and **the band
    /// binds above** (the budget would allow 0.375).
    #[test]
    fn the_player_ground_follow_sweep_windows() {
        let r = 0.48f32;
        let amt = 0.75f32;
        // The step has already LOWERED the sphere by `amt`: bottom 0 - amt.
        let lowered = |f: f32| {
            let polys = vec![floor(f)];
            let n = leaf(vec![0], false);
            let s = Sphere {
                center: Vec3::new(0.0, 0.0, r - amt),
                radius: r,
            };
            find_walkable(
                &n,
                &polys,
                &s,
                sweep(amt),
                Vec3::Z,
                super::super::consts::Z_FOR_LANDING,
                1.0,
            )
            .is_some()
        };
        // Inside both windows.
        assert!(lowered(-0.70), "0.70 m below the start is landed on");
        assert!(lowered(0.0), "the start height is landed on");
        assert!(lowered(0.20), "0.20 m above the start is landed on");
        // The band's upper edge is 2r - amt = 0.21; the budget's is 0.375, so
        // the band is what refuses here. Both are checked from the OUTSIDE.
        assert!(!lowered(0.25), "0.25 m above the start is out of the band");
        assert!(!lowered(-0.80), "0.80 m below the start is past the sweep");
    }

    /// §3.6's step-up windows on the UN-lowered sphere: the band `eps < h <
    /// 2r - eps` (0.96 m for a player) and the budget `h <= 1.5*su` (0.9 m),
    /// and the budget is the one that binds.
    #[test]
    fn the_step_up_climb_windows() {
        let r = 0.48f32;
        let su = 0.6f32;
        let tread = |h: f32| {
            let polys = vec![floor(h)];
            let n = leaf(vec![0], false);
            // NOT lowered: the body's bottom is at 0, its centre at r.
            let s = Sphere {
                center: Vec3::new(0.0, 0.0, r),
                radius: r,
            };
            find_walkable(
                &n,
                &polys,
                &s,
                sweep(su),
                Vec3::Z,
                super::super::consts::FLOOR_Z,
                1.0,
            )
            .is_some()
        };
        assert!(tread(0.25), "a 0.25 m riser is climbed");
        assert!(tread(0.60), "a riser at step_up_height is climbed");
        assert!(tread(0.89), "0.89 m is inside the 1.5*su budget");
        assert!(
            !tread(0.91),
            "0.91 m is past the budget (0.9) though inside the band"
        );
        assert!(
            !tread(0.97),
            "0.97 m is past both the budget and the band (0.96)"
        );
        // And the floor the body is RESTING on is never re-found: it sits
        // exactly r from the centre, which is outside the band by design.
        assert!(!tread(0.0), "the tread underfoot misses its own sphere");
    }

    #[test]
    fn a_ceiling_is_not_walkable_because_its_normal_faces_down() {
        let ceiling = NPoly {
            verts: vec![
                Vec3::new(-5.0, -5.0, 0.0),
                Vec3::new(-5.0, 5.0, 0.0),
                Vec3::new(5.0, 5.0, 0.0),
                Vec3::new(5.0, -5.0, 0.0),
            ],
            plane: Plane::new(-Vec3::Z, 0.0),
        };
        let n = leaf(vec![0], false);
        let s = Sphere {
            center: Vec3::new(0.0, 0.0, 0.2),
            radius: 0.48,
        };
        assert!(!hits_walkable(
            &n,
            &[ceiling],
            &s,
            Vec3::Z,
            super::super::consts::Z_FOR_LANDING
        ));
    }

    #[test]
    fn pos_hits_sphere_only_counts_faces_you_move_into() {
        let f = floor(0.0);
        let s = Sphere {
            center: Vec3::new(0.0, 0.0, 0.2),
            radius: 0.48,
        };
        // Moving down onto the up-facing floor: a hit.
        assert!(f.pos_hits_sphere(&s, Vec3::new(0.0, 0.0, -1.0)));
        // Moving up away from it: rejected before the geometry is looked at.
        assert!(!f.pos_hits_sphere(&s, Vec3::new(0.0, 0.0, 1.0)));
    }

    fn chain(planes: &[(Vec3, f32)]) -> Node {
        let mut node: Option<Node> = None;
        for (n, d) in planes.iter().rev() {
            node = Some(Node {
                plane: Plane::new(*n, *d),
                sphere: None,
                polys: Vec::new(),
                solid: false,
                leaf: false,
                pos: node.map(Box::new),
                neg: None,
            });
        }
        node.unwrap()
    }

    #[test]
    fn the_cell_chain_is_a_convex_intersection_and_its_terminator_counts() {
        // A unit box: six half-spaces, the last of which is the BPFL node.
        let c = chain(&[
            (Vec3::X, 0.0),
            (-Vec3::X, 1.0),
            (Vec3::Y, 0.0),
            (-Vec3::Y, 1.0),
            (Vec3::Z, 0.0),
            (-Vec3::Z, 1.0),
        ]);
        assert_eq!(chain_len(&c), 6);
        assert!(point_inside_cell(&c, Vec3::new(0.5, 0.5, 0.5)));
        assert!(!point_inside_cell(&c, Vec3::new(-0.5, 0.5, 0.5)));
        // The terminator's own plane must reject: z > 1 is outside only if the
        // last node in the chain is evaluated.
        assert!(!point_inside_cell(&c, Vec3::new(0.5, 0.5, 1.5)));

        let inside = Sphere {
            center: Vec3::new(0.5, 0.5, 0.5),
            radius: 0.1,
        };
        assert_eq!(sphere_intersects_cell(&c, &inside), CellHit::Entirely);
        let straddling = Sphere {
            center: Vec3::new(0.02, 0.5, 0.5),
            radius: 0.1,
        };
        assert_eq!(sphere_intersects_cell(&c, &straddling), CellHit::Partially);
        let outside = Sphere {
            center: Vec3::new(-1.0, 0.5, 0.5),
            radius: 0.1,
        };
        assert_eq!(sphere_intersects_cell(&c, &outside), CellHit::Outside);

        assert!(box_intersects_cell(
            &c,
            Vec3::new(0.2, 0.2, 0.2),
            Vec3::new(0.8, 0.8, 0.8)
        ));
        assert!(!box_intersects_cell(
            &c,
            Vec3::new(-3.0, 0.2, 0.2),
            Vec3::new(-2.0, 0.8, 0.8)
        ));
        // A box straddling the first plane keeps its m_vMin outside but seven
        // other corners in — it must NOT be rejected.
        assert!(box_intersects_cell(
            &c,
            Vec3::new(-0.2, 0.2, 0.2),
            Vec3::new(0.8, 0.8, 0.8)
        ));
    }

    #[test]
    fn a_cell_node_has_no_sphere_and_prunes_nothing() {
        let n = Node {
            plane: Plane::new(Vec3::Z, 0.0),
            sphere: None,
            polys: Vec::new(),
            solid: false,
            leaf: false,
            pos: None,
            neg: None,
        };
        assert!(n.sphere_hit(&Sphere {
            center: Vec3::new(1e9, 1e9, 1e9),
            radius: 0.1,
        }));
    }
}

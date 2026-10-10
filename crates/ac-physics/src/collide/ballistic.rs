//! Gravity: acceleration, the ballistic step, friction and rest
//! (`specs/physics/collision.md` §3.2).
//!
//! One step of `CPhysicsObj::UpdatePhysicsInternal(dt)`, all float32, in the spec's
//! own order:
//!
//! ```text
//! s2 = |v|²
//! if s2 <= 0:                              # at rest: no position term at all
//!     ...
//! else:
//!     if s2 > 50²: v = 50·v̂                # the hard cap
//!     calc_friction(dt, s2)                # only ON_WALKABLE
//!     if s2 − 0.25² < F_EPSILON: v = 0     # the rest cut, on the PRE-friction s2
//!     origin += v·dt + a·dt²/2
//! v += a·dt                                # always, even at rest
//! ```
//!
//! Two consequences §4 calls out and this module reproduces rather than "fixes":
//!
//! * **Gravity accrues one step before motion.** At rest the position term is skipped
//!   but `v += a·dt` still runs, so the *first* falling step moves nothing and the
//!   second moves `1.5·g·dt²`.
//! * **From then on the discrete sum telescopes to the exact parabola for any
//!   chunking**: `Σ (v_k·dt + a·dt²/2) = v₀·T + a·T²/2` exactly. A client that
//!   re-orders the two lines gets a different fall.

use glam::Vec3;

use super::consts;
use super::F_EPSILON;

/// `calc_acceleration` (§3.2): gravity acts exactly when the object is gravity-bound
/// and **not** standing — jumping or walking off an edge turns it on immediately.
pub fn acceleration(gravity_bound: bool, contact: bool, on_walkable: bool, sledding: bool) -> Vec3 {
    if contact && on_walkable && !sledding {
        Vec3::ZERO
    } else if gravity_bound {
        Vec3::new(0.0, 0.0, consts::GRAVITY)
    } else {
        Vec3::ZERO
    }
}

/// The 50 m/s cap `set_velocity` and the integrator both apply (§3.2).
pub fn cap_velocity(v: Vec3) -> Vec3 {
    let s2 = v.length_squared();
    if s2 > consts::MAX_VELOCITY * consts::MAX_VELOCITY {
        v.normalize() * consts::MAX_VELOCITY
    } else {
        v
    }
}

/// The rest cut: `s2 − small_velocity² < F_EPSILON` (§3.2). Compared on the
/// **pre-friction** magnitude, which is why it takes `s2` rather than the decayed one.
pub fn is_at_rest(v: Vec3) -> bool {
    v.length_squared() - consts::SMALL_VELOCITY * consts::SMALL_VELOCITY < F_EPSILON
}

/// `calc_friction(dt, s2)` (§3.2) — hand-verified from the x87 disassembly in the
/// spec, reproduced here including its ACE-deviating sledding gate (`cos 10°`, not
/// ACE's double-converted 0.99999536).
///
/// `n` is the contact plane's normal; `s2` the pre-friction squared speed. A velocity
/// **leaving** the plane at `small_velocity` or more is not braked at all — a jump
/// takeoff is not slowed by the ground it leaves (§4).
pub fn friction(v: Vec3, n: Vec3, friction: f32, dt: f32, sledding: bool, s2: f32) -> Vec3 {
    let d = v.dot(n);
    if d >= consts::SMALL_VELOCITY {
        return v;
    }
    let mut v = v - n * d;
    let mut f = friction;
    if sledding {
        if s2 < consts::SLED_STOP_SPEED_SQ {
            f = 1.0;
        } else if s2 >= consts::SLED_FAST_SPEED_SQ && n.z >= consts::SLED_SLOPE_GATE {
            f = consts::SLED_FAST_FRICTION;
        }
    }
    v *= (1.0 - f).powf(dt);
    v
}

/// The state one ballistic step needs and produces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ballistic {
    /// The offset this step adds to the frame's origin (global axes).
    pub offset: Vec3,
    pub velocity: Vec3,
}

/// One `UpdatePhysicsInternal` step. `plane` is the contact plane's normal while the
/// object is `on_walkable` (friction acts on the plane), `None` in the air.
pub fn step(
    v: Vec3,
    a: Vec3,
    dt: f32,
    plane: Option<Vec3>,
    friction_coeff: f32,
    sledding: bool,
) -> Ballistic {
    let s2 = v.length_squared();
    let mut v = v;
    let mut offset = Vec3::ZERO;
    if s2 > 0.0 {
        v = cap_velocity(v);
        let s2 = v.length_squared();
        if let Some(n) = plane {
            v = friction(v, n, friction_coeff, dt, sledding, s2);
        }
        if s2 - consts::SMALL_VELOCITY * consts::SMALL_VELOCITY < F_EPSILON {
            v = Vec3::ZERO;
        }
        offset = v * dt + a * (dt * dt / 2.0);
    }
    // `v += a·dt` runs unconditionally — this is the "gravity accrues one step early"
    // law, and the reason a fall's first step moves nothing.
    v += a * dt;
    Ballistic {
        offset,
        velocity: v,
    }
}

/// The z-only form of [`step`], for the identity checks: returns `(dz, v')`.
pub fn step_z(v: f32, a: f32, dt: f32) -> (f32, f32) {
    let b = step(
        Vec3::new(0.0, 0.0, v),
        Vec3::new(0.0, 0.0, a),
        dt,
        None,
        consts::DEFAULT_FRICTION,
        false,
    );
    (b.offset.z, b.velocity.z)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flight_telescopes_to_the_exact_parabola_for_any_chunking() {
        // From the takeoff step onward (§4): with v₀ the velocity at the start of the
        // window, `z(T) = v₀·T + g·T²/2` **exactly**, whatever the chunk size. The
        // velocity carries a horizontal component because a real takeoff does — and
        // because `s2` in §3.2's rest cut is the *whole* speed (see the test below).
        for chunk in [0.2f32, 0.05, 1.0 / 30.0, 0.137] {
            for v0 in [2.6192f32, -3.0] {
                let (mut z, mut t) = (0.0f32, 0.0f32);
                let mut v = Vec3::new(4.0, 0.0, v0);
                // Stop before the 50 m/s cap bends the parabola: the cap is real
                // physics here (§3.2), not slack.
                while t < 3.0 {
                    let b = step(
                        v,
                        Vec3::new(0.0, 0.0, consts::GRAVITY),
                        chunk,
                        None,
                        consts::DEFAULT_FRICTION,
                        false,
                    );
                    z += b.offset.z;
                    v = b.velocity;
                    t += chunk;
                    let want = v0 * t + consts::GRAVITY * t * t / 2.0;
                    assert!(
                        (z - want).abs() < 1e-3,
                        "chunk {chunk} v0 {v0}: {z} vs {want}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_rest_cut_reads_the_whole_speed_not_the_vertical_one() {
        // §3.2's cut is on `|v|²`, so a body drifting straight up through the apex of a
        // *vertical* hop really is stopped dead for one step, while the same hop with
        // any horizontal speed is not. Reproduced rather than smoothed: it is the
        // integrator's own behaviour, and it is why the identity above is stated with
        // a horizontal component.
        assert!(is_at_rest(Vec3::new(0.0, 0.0, 0.2)));
        assert!(!is_at_rest(Vec3::new(4.0, 0.0, 0.2)));
    }

    #[test]
    fn gravity_accrues_one_step_before_motion() {
        let dt = 0.2f32;
        let (dz1, v1) = step_z(0.0, consts::GRAVITY, dt);
        assert_eq!(
            dz1, 0.0,
            "a body at rest does not move on the step gravity is applied"
        );
        assert!((v1 - consts::GRAVITY * dt).abs() < 1e-6);
        let (dz2, _) = step_z(v1, consts::GRAVITY, dt);
        let want = 1.5 * consts::GRAVITY * dt * dt;
        assert!((dz2 - want).abs() < 1e-6, "{dz2} vs {want}");
    }

    #[test]
    fn the_velocity_cap_is_fifty_metres_per_second() {
        assert!((cap_velocity(Vec3::new(0.0, 0.0, -400.0)).length() - 50.0).abs() < 1e-4);
        assert_eq!(cap_velocity(Vec3::new(1.0, 0.0, 0.0)), Vec3::X);
    }

    #[test]
    fn friction_decays_the_tangential_velocity_but_not_an_escape() {
        let v = Vec3::new(2.0, 0.0, 0.0);
        let out = friction(v, Vec3::Z, consts::DEFAULT_FRICTION, 0.2, false, 4.0);
        assert!((out.x - 2.0 * 0.05f32.powf(0.2)).abs() < 1e-6);
        // Leaving the plane at ≥ 0.25 m/s: untouched.
        let esc = Vec3::new(2.0, 0.0, 1.0);
        assert_eq!(
            friction(esc, Vec3::Z, consts::DEFAULT_FRICTION, 0.2, false, 5.0),
            esc
        );
    }

    #[test]
    fn sledding_uses_cos_ten_degrees_not_aces_double_conversion() {
        // A slope at 5° (n.z = 0.9962) is inside retail's gate and outside ACE's.
        let n = Vec3::new(0.0, 0.0871557, 0.9961947).normalize();
        let v = Vec3::new(0.0, -3.0, 0.0);
        let icy = friction(v, n, consts::DEFAULT_FRICTION, 0.2, true, 9.0);
        let sticky = friction(v, n, consts::DEFAULT_FRICTION, 0.2, false, 9.0);
        assert!(icy.length() > sticky.length(), "the icy gate did not fire");
        // Below 1.25 m/s a sledder stops dead.
        let slow = friction(
            Vec3::new(0.0, -1.0, 0.0),
            n,
            consts::DEFAULT_FRICTION,
            0.2,
            true,
            1.0,
        );
        assert!(slow.length() < 1e-6);
    }

    #[test]
    fn gravity_is_on_exactly_when_the_body_is_not_standing() {
        assert_eq!(acceleration(true, true, true, false), Vec3::ZERO);
        assert_eq!(acceleration(true, false, false, false).z, consts::GRAVITY);
        assert_eq!(acceleration(true, true, false, false).z, consts::GRAVITY);
        // Sledding keeps gravity on even in contact.
        assert_eq!(acceleration(true, true, true, true).z, consts::GRAVITY);
        // Not gravity-bound: never.
        assert_eq!(acceleration(false, false, false, false), Vec3::ZERO);
    }
}

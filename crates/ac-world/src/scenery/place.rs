//! Where a scene object lands, which way it faces and how big it is —
//! `specs/world/scenery.md` §3.5 and §3.6.
//!
//! All pure arithmetic over an [`ObjectDesc`] and a vertex's global
//! coordinates. Nothing here reads terrain, rejects anything, or builds a
//! `Position`; §3.4's rejections and §3.7's instantiation are the caller's.

use super::hash::{obj_prng, quad_prng, salt, u32_to_unit};
use ac_dat::scene::ObjectDesc;

/// §3.5's three quadrant bounds, read from `.rdata` in both images.
const QUAD_Q1: f32 = 0.25;
const QUAD_Q2: f32 = 0.50;
const QUAD_Q3: f32 = 0.75;

/// §3.5: the jittered, quadrant-rotated offset from the vertex.
///
/// Two traps, both pinned by tests:
///
/// - **the displacement gate is `> 0.0`**, so a *negative* `displace_x` — of
///   which retail has plenty — means **no jitter on that axis**, not jitter in
///   the other direction;
/// - **the quadrant roll takes no object index** (§4), so every object at one
///   vertex is rotated into the same quadrant. Passing `j` here scatters a
///   copse retail keeps together.
///
/// `off.z` is `base_loc.origin.z` copied through untouched — §3.4 step 9
/// overwrites it from the terrain plane anyway.
pub fn place(desc: &ObjectDesc, gx: u32, gy: u32, j: u32) -> [f32; 3] {
    let mut a = desc.base_loc.origin[0];
    if desc.displace_x > 0.0 {
        a += u32_to_unit(obj_prng(gx, gy, j, salt::JITTER_X)) * desc.displace_x;
    }
    let mut b = desc.base_loc.origin[1];
    if desc.displace_y > 0.0 {
        b += u32_to_unit(obj_prng(gx, gy, j, salt::JITTER_Y)) * desc.displace_y;
    }
    // §3.5: one roll per VERTEX, shared by every object there.
    let q = u32_to_unit(quad_prng(gx, gy));
    let (x, y) = if q < QUAD_Q1 {
        (a, b)
    } else if q < QUAD_Q2 {
        (-b, a)
    } else if q < QUAD_Q3 {
        (-a, -b)
    } else {
        (b, -a)
    };
    [x, y, desc.base_loc.origin[2]]
}

/// §3.6: the heading in **degrees**, or `None` to keep `base_loc`'s authored
/// rotation.
///
/// `max_rot` is degrees, not radians, and the gate is `> 0`: 199 of 1,167
/// retail rows author `max_rot == 0` and mean "do not rotate me".
pub fn heading(desc: &ObjectDesc, gx: u32, gy: u32, j: u32) -> Option<f32> {
    (desc.max_rot > 0.0).then(|| u32_to_unit(obj_prng(gx, gy, j, salt::HEADING)) * desc.max_rot)
}

/// §3.6: the scale — a **log-uniform** interpolation between the two bounds,
/// via `pow`, and NOT a linear lerp.
///
/// Equal bounds return the value with no roll at all (`min_scale == max_scale`
/// is retail's "fixed size"), which also keeps the `pow` away from a zero
/// `min_scale`.
pub fn scale(desc: &ObjectDesc, gx: u32, gy: u32, j: u32) -> f32 {
    if desc.min_scale == desc.max_scale {
        return desc.max_scale;
    }
    let u = u32_to_unit(obj_prng(gx, gy, j, salt::SCALE));
    desc.min_scale * (desc.max_scale / desc.min_scale).powf(u)
}

/// §3.4 step 8: `CheckSlope` — place iff the terrain polygon's plane normal
/// `z` is within `[min_slope, max_slope]`, **both ends inclusive**.
///
/// These are normal-z values, not angles (§4): 1.0 is flat, and the `max_slope
/// == 90.0` of 309 retail rows is an "any upward polygon" sentinel because a
/// unit normal's z never exceeds 1. A reader that converts them to degrees
/// rejects everything.
pub fn check_slope(desc: &ObjectDesc, normal_z: f32) -> bool {
    desc.min_slope <= normal_z && normal_z <= desc.max_slope
}

/// §3.4 step 1: does this entry appear at this vertex? **Strictly** less.
pub fn appears(desc: &ObjectDesc, gx: u32, gy: u32, j: u32) -> bool {
    u32_to_unit(obj_prng(gx, gy, j, salt::APPEAR)) < desc.freq
}

/// Test-only: the scale rule at a chosen `u`, so the log-vs-linear property
/// can be asserted at the midpoint without hunting for a vertex whose roll
/// lands there.
#[cfg(test)]
fn scale_at(desc: &ObjectDesc, u: f32) -> f32 {
    if desc.min_scale == desc.max_scale {
        return desc.max_scale;
    }
    desc.min_scale * (desc.max_scale / desc.min_scale).powf(u)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::setup::Frame;

    fn desc() -> ObjectDesc {
        ObjectDesc {
            obj_id: 0x0200_02D3,
            base_loc: Frame {
                origin: [3.0, 5.0, 1.25],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            freq: 1.0,
            displace_x: 0.0,
            displace_y: 0.0,
            min_scale: 1.0,
            max_scale: 1.0,
            max_rot: 0.0,
            min_slope: 0.0,
            max_slope: 90.0,
            align: 0,
            orient: 0,
            weenie_obj: 0,
        }
    }

    /// §3.5: a negative displacement means NO jitter, not jitter the other
    /// way. Retail has plenty of these, so reading `!= 0` instead of `> 0`
    /// moves a large fraction of the world's scenery.
    #[test]
    fn a_negative_displacement_means_no_jitter() {
        let mut d = desc();
        d.displace_x = -8.0;
        d.displace_y = -2.0;
        // Find a vertex in quadrant 0 so the offset is (a, b) unrotated and
        // the base values are directly readable.
        let (gx, gy) = first_vertex_in_quadrant(0);
        let off = place(&d, gx, gy, 0);
        assert_eq!(off[0], 3.0, "x kept its authored value");
        assert_eq!(off[1], 5.0, "y kept its authored value");
    }

    /// §3.5: z is copied through untouched — §3.4 step 9 replaces it.
    #[test]
    fn z_is_carried_through_untouched() {
        let (gx, gy) = first_vertex_in_quadrant(0);
        assert_eq!(place(&desc(), gx, gy, 0)[2], 1.25);
    }

    /// Find a vertex whose shared quadrant roll lands in the wanted quadrant,
    /// so a test can read the offset without unwinding the rotation.
    fn first_vertex_in_quadrant(want: usize) -> (u32, u32) {
        for gx in 0..64u32 {
            for gy in 0..64u32 {
                let q = u32_to_unit(quad_prng(gx, gy));
                let got = if q < QUAD_Q1 {
                    0
                } else if q < QUAD_Q2 {
                    1
                } else if q < QUAD_Q3 {
                    2
                } else {
                    3
                };
                if got == want {
                    return (gx, gy);
                }
            }
        }
        panic!("no vertex found in quadrant {want}");
    }

    /// §3.5: the four arms are a rotation of the offset about the vertex by
    /// 0°, 90°, 180°, 270° — asserted as the actual rotation rather than as
    /// four remembered sign patterns.
    #[test]
    fn the_four_quadrants_are_rotations_of_one_offset() {
        let d = desc();
        let (a, b) = (d.base_loc.origin[0], d.base_loc.origin[1]);
        let want = [(a, b), (-b, a), (-a, -b), (b, -a)];
        for (k, (wx, wy)) in want.iter().enumerate() {
            let (gx, gy) = first_vertex_in_quadrant(k);
            let off = place(&d, gx, gy, 0);
            assert_eq!((off[0], off[1]), (*wx, *wy), "quadrant {k}");
            // Every arm preserves the distance from the vertex — which is what
            // makes it a rotation and not four different placements.
            let r0 = (a * a + b * b).sqrt();
            let r = (off[0] * off[0] + off[1] * off[1]).sqrt();
            assert!((r - r0).abs() < 1e-5, "quadrant {k} changed the radius");
        }
    }

    /// §4: every object at ONE vertex shares a quadrant. Rolling per object
    /// would scatter them.
    #[test]
    fn all_objects_at_a_vertex_share_a_quadrant() {
        let mut d = desc();
        d.displace_x = 0.0;
        d.displace_y = 0.0;
        let (gx, gy) = (0x634u32, 0x54Cu32);
        let first = place(&d, gx, gy, 0);
        for j in 1..8u32 {
            assert_eq!(place(&d, gx, gy, j), first, "object {j} moved quadrant");
        }
    }

    /// §3.6: `max_rot == 0` keeps the authored rotation; a positive one rolls
    /// within `[0, max_rot)` **degrees**.
    #[test]
    fn heading_is_degrees_and_gated_on_max_rot() {
        let mut d = desc();
        assert_eq!(heading(&d, 1, 2, 0), None, "max_rot 0 keeps base_loc");
        d.max_rot = 360.0;
        let h = heading(&d, 1, 2, 0).expect("rolled");
        assert!((0.0..360.0).contains(&h), "{h}");
        // A 180.0 row (39 in retail) must never exceed a half turn — the check
        // that catches a radians/degrees mix-up, which would look plausible.
        d.max_rot = 180.0;
        let h = heading(&d, 1, 2, 0).expect("rolled");
        assert!((0.0..180.0).contains(&h), "{h}");
    }

    /// §3.6: scale is log-uniform, not linear. The two agree at the ends and
    /// differ in the middle, so the midpoint is where a linear lerp shows up.
    #[test]
    fn scale_is_log_uniform_not_linear() {
        let mut d = desc();
        d.min_scale = 0.25;
        d.max_scale = 4.0;
        // u = 0 and u = 1 give the ends under either rule.
        assert!((super::scale_at(&d, 0.0) - 0.25).abs() < 1e-6);
        assert!((super::scale_at(&d, 1.0) - 4.0).abs() < 1e-5);
        // At the midpoint the log rule gives the geometric mean (1.0); a
        // linear lerp would give 2.125.
        let mid = super::scale_at(&d, 0.5);
        assert!((mid - 1.0).abs() < 1e-5, "geometric mean, got {mid}");
        assert!((mid - 2.125).abs() > 1.0, "a linear lerp would land here");
    }

    /// §3.6: equal bounds return the value with no roll — which is also what
    /// keeps `pow` away from a zero `min_scale`.
    #[test]
    fn equal_scale_bounds_skip_the_roll() {
        let mut d = desc();
        d.min_scale = 0.0;
        d.max_scale = 0.0;
        assert_eq!(scale(&d, 1, 2, 0), 0.0);
        d.min_scale = 2.5;
        d.max_scale = 2.5;
        assert_eq!(scale(&d, 99, 98, 7), 2.5);
    }

    /// §3.4 step 8 / §4: both ends INCLUSIVE, and the bounds are normal-z and
    /// not angles.
    #[test]
    fn check_slope_is_inclusive_at_both_ends() {
        let mut d = desc();
        d.min_slope = 0.7815;
        d.max_slope = 1.0;
        assert!(check_slope(&d, 0.7815), "lower bound is inclusive");
        assert!(check_slope(&d, 1.0), "upper bound is inclusive");
        assert!(check_slope(&d, 0.9));
        assert!(!check_slope(&d, 0.78));
        assert!(!check_slope(&d, 1.01));
        // The 90.0 sentinel accepts every physically possible normal-z.
        d.min_slope = 0.0;
        d.max_slope = 90.0;
        for z in [0.0f32, 0.5, 1.0] {
            assert!(check_slope(&d, z), "the 90.0 sentinel rejected {z}");
        }
    }

    /// §3.4 step 1: strictly less. `freq == 1.0` therefore always places
    /// (every word scales to at most 1.0, and 1.0 < 1.0 is false only at the
    /// single top word).
    #[test]
    fn appears_is_strictly_less_than_freq() {
        let mut d = desc();
        d.freq = 0.0;
        assert!(!appears(&d, 5, 6, 0), "freq 0 never places");
        d.freq = 1.0;
        let mut placed = 0;
        for gx in 0..32u32 {
            for gy in 0..32u32 {
                placed += usize::from(appears(&d, gx, gy, 0));
            }
        }
        assert!(placed > 1000, "freq 1.0 places essentially everywhere");
    }
}

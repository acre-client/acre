//! The drawn pose — `physics/animation.md` §3.10.
//!
//! `assembly` gives a Setup's **resting** pose (placement key 0). This is the
//! moving one: an `ANIM` record's per-frame per-part `AFrame`s, composed with
//! the object's frame by the same `Frame::combine` scale overload the resting
//! pose uses.
//!
//! ```text
//! CPartArray::UpdateParts(frame):
//!     f = CSequence::get_curr_animframe()          # part_frame(floor(frame_number))
//!     for i < min(num_parts, f.num_parts):
//!           Frame::combine(part[i].pos.frame, frame, f.frame[i], scale)
//! ```
//!
//! Four laws of §3.10, each of which this module is built to keep:
//!
//! 1. **The pose is a step function of `frame_number`, not an interpolation.**
//!    `floor()` picks one `AnimFrame` and that frame's `AFrame` is used
//!    verbatim. Retail composes `Frame::interpolate_origin` /
//!    `interpolate_rotation` elsewhere — the camera's lerp, the transition sweep
//!    — and calls neither here, so their absence is a decision. **AC does not
//!    blend between animation frames**, and neither does this.
//! 2. **Part frames are ABSOLUTE, not deltas.** Each is composed with the
//!    *object* frame, never with the part's previous frame, so a caller may seek
//!    to any frame with no history. (`pos_frames` are the opposite — deltas,
//!    handled by the sequence clock, not here.)
//! 3. **The loop bound is `min(setup parts, AnimFrame parts)`, and the tail is
//!    not reset.** Parts past the animation's count keep their previous pose.
//!    Live data, not a corner: 106 of 436 motion tables in the 2015 portal
//!    reference animations that disagree on part count.
//! 4. **A frame index outside the record answers `None`, and on a `None`
//!    `UpdateParts` returns immediately** — *every* part keeps whatever pose it
//!    last had, including the ones the animation does cover.
//!
//! Rate is not this module's business: `animation.md` §3.11 says the pose is
//! written once per physics step and the renderer interpolates nothing, so the
//! caller supplies `frame_number` from whatever clock it owns.

use ac_dat::animation::Animation;
use ac_dat::setup::Frame;

use crate::assembly::combine;

/// What one call to [`pose`] did, so a caller can tell §3.10's two distinct
/// "nothing changed" cases apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Posed {
    /// The frame existed; `out[..n]` was rewritten and `out[n..]` left alone,
    /// where `n` is law 3's `min`.
    Wrote(usize),
    /// §3.10: `get_part_frame` answered NULL, so `UpdateParts` returned
    /// immediately and **nothing** was written. The caller must keep drawing the
    /// pose it already has — not fall back to the resting one.
    Kept,
}

/// §3.10's pose write, for one object.
///
/// `object` is the object's own world frame and `scale` its object scale — the
/// two `Frame::combine` arguments, exactly as the resting path passes them
/// (`world/objects.md` §3.6). `out` is the per-part world frames, indexed by
/// Setup part; it is **read as well as written**, because laws 3 and 4 both
/// preserve what is already there.
pub fn pose(
    object: &Frame,
    anim: &Animation,
    frame_number: f32,
    scale: [f32; 3],
    out: &mut [Frame],
) -> Posed {
    // `(int)floor(frame_number)` — the frame we are standing on.
    let i = frame_number.floor() as i64;
    let Some(f) = anim.part_frame(i) else {
        return Posed::Kept;
    };
    let n = out.len().min(f.frames.len());
    for (dst, part) in out.iter_mut().zip(&f.frames).take(n) {
        *dst = combine(object, part, scale);
    }
    Posed::Wrote(n)
}

/// The angle, in degrees, between the poses this animation gives one part at
/// two frame indices — the geometry's own rotation over that interval.
///
/// This is a *measurement* over the record, not part of the draw: it exists so
/// a gate can state the tunnel's turn rate in the units a viewer's eye works in
/// (degrees per second) without re-deriving quaternion algebra at the call
/// site. `None` if either index is outside the record or the part is outside
/// the frame.
pub fn part_turn_degrees(anim: &Animation, part: usize, from: i64, to: i64) -> Option<f64> {
    let a = anim.part_frame(from)?.frames.get(part)?.quat.map(f64::from);
    let b = anim.part_frame(to)?.frames.get(part)?.quat.map(f64::from);
    // The relative rotation `conj(a) * b`, in f64 throughout.
    //
    // **Not `2·acos(|a·b|)`.** That is the textbook line and it is the wrong
    // one here: for a small turn the dot product sits within 1e-4 of 1, where
    // `acos` has an unbounded derivative, and in f32 it spread this record's
    // uniform 1.4994 deg per frame over 1.488..1.510 — a 1.5 % wobble that is
    // entirely the measurement's. `atan2(|vec|, |w|)` is conditioned on the
    // SMALL quantity instead and returns the same 1.4994 to four figures at
    // every frame.
    let (aw, ax, ay, az) = (a[0], a[1], a[2], a[3]);
    let (bw, bx, by, bz) = (b[0], b[1], b[2], b[3]);
    let w = aw * bw + ax * bx + ay * by + az * bz;
    let x = aw * bx - ax * bw - ay * bz + az * by;
    let y = aw * by + ax * bz - ay * bw - az * bx;
    let z = aw * bz - ax * by + ay * bx - az * bw;
    // `abs` on w because q and -q are the same rotation, which folds the answer
    // into [0, 180] instead of letting a sign flip read as a 358 deg turn.
    Some(2.0 * (x * x + y * y + z * z).sqrt().atan2(w.abs()).to_degrees())
}

#[cfg(test)]
mod tests;

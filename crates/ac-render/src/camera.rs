//! The viewer as a `Position` — `Render::viewer_pos` — producing an AC-native
//! viewer `Frame` in its own landblock's space.
//!
//! pipeline.md §3.5: retail's camera output "is just a Frame (origin + unit
//! quaternion) fed to `update_viewpoint`; a client may substitute any camera
//! controller and still be frame-correct." [`FlyCamera`] is that Frame, held
//! with the cell it is measured in (`render/camera.md` §3.13.1 item 12): the
//! view matrix is built from the BLOCK-LOCAL origin and nothing else
//! (`update_viewpoint(Position&)` calls no conversion at all, §3.13.2), and
//! every drawn object is related to it by `get_block_offset`. There is no
//! absolute coordinate in this module, and `objcell_id = 0` — the `Frame&`
//! overload's private cell — is for the creature preview and the tunnel only
//! (§3.13.7 point 5).
//!
//! Conventions (§3.1): AC world is X-east/Y-north/Z-up; a camera Frame's
//! local axes are +X right, +Y forward (look direction), +Z up. Yaw 0 faces
//! north (+Y) and increases turning left (counter-clockwise about +Z, the
//! right-handed positive direction); pitch is positive looking up.

use ac_dat::setup::Frame;
use ac_types::frame::{Frame as AcFrame, Quat as AcQuat, F_EPSILON};
use ac_types::position::Position;
use ac_types::LandcellId;
use glam::{Quat, Vec3};

/// Movement input for one tick, already resolved from whatever input layer
/// the caller uses.
#[derive(Debug, Clone, Copy, Default)]
pub struct FlyInput {
    /// −1..1 along camera-local right / forward / world-up.
    pub right: f32,
    pub forward: f32,
    pub up: f32,
    /// Speed multiplier held (e.g. shift).
    pub fast: bool,
}

/// The viewer — `Render::viewer_pos` — as a `Position`: the cell whose
/// landblock [`Self::pos`] is measured from, that block-local origin, and the
/// rotation as yaw/pitch.
#[derive(Debug, Clone, Copy)]
pub struct FlyCamera {
    /// `objcell_id`: the cell the eye stands in. Its landblock is the origin
    /// of [`Self::pos`] and of the whole frame's render space. `0` is the
    /// creature preview's / tunnel's private cell (§3.13.7 point 5), never the
    /// world's.
    pub cell: u32,
    /// The eye's origin, block-local to [`Self::cell`] (metres).
    pub pos: Vec3,
    /// Radians about +Z; 0 = north, positive = counter-clockwise (toward west).
    pub yaw: f32,
    /// Radians about local +X; positive = up. Clamped shy of ±π/2.
    pub pitch: f32,
    /// Metres per second at normal speed.
    pub speed: f32,
}

impl FlyCamera {
    /// A viewer at `pos` in `cell`'s block, level, facing north.
    pub fn new(cell: u32, pos: Vec3) -> Self {
        Self {
            cell,
            pos,
            yaw: 0.0,
            pitch: 0.0,
            speed: 30.0,
        }
    }

    /// The viewer as the `Position` the physics and the sweep speak.
    pub fn position(&self) -> Position {
        let q = self.quat();
        Position::new(
            LandcellId(self.cell),
            AcFrame::new(self.pos, AcQuat::new(q.w, q.x, q.y, q.z))
                .unwrap_or_else(|| AcFrame::from_origin(self.pos)),
        )
    }

    /// The orientation quaternion: yaw about world +Z, then pitch about the
    /// resulting local +X.
    pub fn quat(&self) -> Quat {
        Quat::from_rotation_z(self.yaw) * Quat::from_rotation_x(self.pitch)
    }

    /// The viewer Frame consumed by [`crate::convert::view_from_world`] —
    /// `Render::viewer_pos.frame`, block-local (§3.13.1 item 13: the view
    /// translation is `globaltolocal(viewer_pos.frame, 0) = −G·o` with `o`
    /// THIS origin). Frame stores (w, x, y, z) (setup.md §3.3).
    pub fn frame(&self) -> Frame {
        let q = self.quat();
        Frame {
            origin: self.pos.to_array(),
            quat: [q.w, q.x, q.y, q.z],
        }
    }

    /// Apply a mouse delta in pixels (screen-space: +x right, +y down).
    pub fn look(&mut self, dx: f32, dy: f32) {
        const SENS: f32 = 0.0035;
        self.yaw -= dx * SENS;
        self.pitch = (self.pitch - dy * SENS).clamp(-1.55, 1.55);
    }

    /// Advance one tick. Horizontal movement follows the yaw heading (flight
    /// stays level regardless of pitch); `up` is world +Z.
    pub fn advance(&mut self, input: &FlyInput, dt: f32) {
        let heading = Quat::from_rotation_z(self.yaw);
        let fwd = heading * Vec3::Y;
        let right = heading * Vec3::X;
        let speed = self.speed * if input.fast { 6.0 } else { 1.0 };
        self.pos += (fwd * input.forward + right * input.right + Vec3::Z * input.up)
            .normalize_or_zero()
            * speed
            * dt;
    }
}

/// `render/camera.md` §3.2 — `CameraManager`'s default `t_stiffness` / `r_stiffness`.
pub const CAM_STIFFNESS: f32 = 0.45;
/// `render/camera.md` §3.4 — the rate constant in `alpha = stiffness · dt · 10`. It is
/// the only such operand in the body, in both images.
pub const CAM_STIFFNESS_RATE: f32 = 10.0;
/// `render/camera.md` §3.4.1 — `MIN_QUANTUM = 1 / MAX_FRAMERATE` with
/// `MAX_FRAMERATE = 30`, the gate `CPhysics::UseTime` opens the physics pass on.
pub const CAM_MIN_QUANTUM: f64 = 1.0 / 30.0;

/// A camera pose as a `Position` in the `(cell, origin, yaw, pitch)` form
/// [`FlyCamera`] stores: `pos` is block-local to `cell`'s landblock.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// The `objcell_id` whose landblock [`Self::pos`] is measured from.
    pub cell: u32,
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
}

impl Pose {
    fn frame(&self) -> Option<AcFrame> {
        let q = Quat::from_rotation_z(self.yaw) * Quat::from_rotation_x(self.pitch);
        AcFrame::new(self.pos, AcQuat::new(q.w, q.x, q.y, q.z))
    }

    /// The inverse of [`Pose::frame`]'s rotation. `FlyCamera::quat` is
    /// `Rz(yaw)·Rx(pitch)`, whose forward is `(−sin y·cos p, cos y·cos p, sin p)`.
    /// Re-deriving the pair rather than carrying the quaternion also drops the roll a
    /// slerp between two roll-free poses can pick up, which this camera cannot store.
    fn from_frame(cell: u32, f: &AcFrame) -> Pose {
        let q = f.quat();
        let fwd = Quat::from_xyzw(q.x, q.y, q.z, q.w) * Vec3::Y;
        Pose {
            cell,
            pos: f.origin,
            yaw: (-fwd.x).atan2(fwd.y),
            pitch: fwd.z.clamp(-1.0, 1.0).asin(),
        }
    }

    /// The pose as a `Position`.
    pub fn position(&self) -> Position {
        Position::new(
            LandcellId(self.cell),
            self.frame()
                .unwrap_or_else(|| AcFrame::from_origin(self.pos)),
        )
    }
}

/// `render/camera.md` §3.4's smoothing, on §3.4.1's clock. **Board defect 72** — retail
/// coasts after you let go of the orbit button, and reproducing that annoyance is the
/// point (*"it's a pain to get just the right angle cause of that drift"*).
///
/// Five things §3.4 says to copy exactly, all five here:
///
/// 1. **It is a lerp, not a spring** — no velocity term, no damping. The only state is
///    the last step time.
/// 2. `alpha = clamp(stiffness · dt · 10, ..1)`, at the default stiffness **0.45**: an
///    exponential approach with a time constant of about 0.22 s. *That* is the drift.
/// 3. Translation and rotation take **separate** alphas from separate stiffnesses.
///    They are equal by default, but `CameraSet::SetStiffness` moves only the
///    rotational one in first person, so they are kept apart rather than shared.
/// 4. `stiffness >= 1 − F_EPSILON` takes the rigid arm — `alpha = 1` *and* the deadband
///    off. Several verbs push a stiffness to 1.0 for exactly that reason.
/// 5. The deadband hands back the **previous** pose unchanged, and needs the distance
///    test *and* the rotation test to pass, with both rigid flags clear.
///
/// **The clock is the physics quantum, and getting it wrong is the whole trap.** §3.4.1:
/// `CameraManager::UpdateCamera` has exactly one caller image-wide, off
/// `CPhysics::UseTime`, gated on `MIN_QUANTUM = 1/30`, while the collision resolve runs
/// every frame. So retail accumulates real time and steps the lerp **once per elapsed
/// quantum**, with `dt` = the real time since the previous step. Running it per render
/// frame with `dt` = the frame time makes `alpha = 0.45 · dt · 10` frame-rate-dependent
/// by construction: a 144 Hz client converges ~4.8× faster per second than retail's
/// 30 Hz one and reads as stiff and twitchy. Between quanta the drawn camera does not
/// move at all, which §3.4.1 says in as many words is correct and is not the jitter.
///
/// **The space is the viewer's block, and getting THAT wrong is the other trap.**
/// §3.13.3: the goal inherits `current`'s `objcell_id`, so both operands of the
/// deadband's `Position::distance` carry one id, the block delta is zero, and what is
/// compared is the difference of two BLOCK-LOCAL origins — where `2·F_EPSILON` is ~26
/// representable steps. Evaluated on absolute f32 at Holtburg (ulp 3.9 mm) the same
/// deadband is unreachable and the camera dithers by ±4 mm forever. [`Pose`] therefore
/// carries its cell, and [`ChaseSmoothing::step`] refuses two poses in different cells.
#[derive(Debug, Clone, Copy)]
pub struct ChaseSmoothing {
    /// When the lerp last stepped, on the caller's clock. `None` until the first
    /// [`ChaseSmoothing::step`], which seeds the camera **at** the goal — §3.12: the
    /// `CameraSet` ctor runs `SetDefaultOffsets` at world entry, so a session opens on
    /// the pose rather than drifting into it from wherever the struct was built.
    last: Option<f64>,
    pub t_stiffness: f32,
    pub r_stiffness: f32,
}

impl Default for ChaseSmoothing {
    fn default() -> Self {
        ChaseSmoothing {
            last: None,
            t_stiffness: CAM_STIFFNESS,
            r_stiffness: CAM_STIFFNESS,
        }
    }
}

impl ChaseSmoothing {
    /// One call of the follow. `now` is a monotonic clock in seconds.
    ///
    /// Returns the pose to draw, or `None` when nothing moved — which happens for two
    /// different reasons and both are correct: the quantum has not elapsed (§3.4.1), or
    /// §3.4's deadband held. A caller that treats `None` as "use the goal" has thrown
    /// the whole model away.
    pub fn step(&mut self, now: f64, current: Pose, goal: Pose) -> Option<Pose> {
        let Some(last) = self.last else {
            self.last = Some(now);
            return Some(goal);
        };
        let dt = now - last;
        if dt < 0.0 {
            // `CPhysics::UseTime`'s own first branch: a clock that went backwards
            // re-seeds and runs nothing.
            self.last = Some(now);
            return None;
        }
        if dt < CAM_MIN_QUANTUM {
            return None;
        }
        self.last = Some(now);
        self.lerp(dt, current, goal)
    }

    /// The lerp for a quantum the CALLER's sweep gate already opened — §3.4.1's
    /// one caller: `CPhysics::UseTime` runs the camera callback inside the physics
    /// sweep it just gated, and `dt` is the sweep's own delta, `Timer::cur_time −
    /// last_update`. One clock, one gate, one `dt` for the physics and the camera
    /// (`physics/frame.md` §3.4). `now` is that latched `cur_time`, recorded as the
    /// step time so [`ChaseSmoothing::last_step`] answers what the sweep's
    /// `last_update` answers.
    pub fn step_with_sweep(
        &mut self,
        now: f64,
        dt: f64,
        current: Pose,
        goal: Pose,
    ) -> Option<Pose> {
        if self.last.is_none() {
            self.last = Some(now);
            return Some(goal);
        }
        self.last = Some(now);
        self.lerp(dt, current, goal)
    }

    /// When the lerp last stepped on its clock — `CameraManager::last_update_time`.
    pub fn last_step(&self) -> Option<f64> {
        self.last
    }

    fn lerp(&self, dt: f64, current: Pose, goal: Pose) -> Option<Pose> {
        // §3.13.3: `goal.objcell_id = current->objcell_id` — the operands share one
        // cell by construction, so the deadband below compares block-local origins.
        debug_assert_eq!(
            current.cell, goal.cell,
            "the goal must be stamped with current's objcell_id (camera.md §3.13.3)"
        );
        let arm = |stiffness: f32| -> (f32, bool) {
            if stiffness <= 1.0 - F_EPSILON {
                (
                    (stiffness * dt as f32 * CAM_STIFFNESS_RATE).clamp(0.0, 1.0),
                    false,
                )
            } else {
                (1.0, true)
            }
        };
        let (a_t, rigid_t) = arm(self.t_stiffness);
        let (a_r, rigid_r) = arm(self.r_stiffness);

        // An unrepresentable pose is not something to lerp toward: take the goal whole
        // rather than leave the camera where it was and say nothing.
        let (Some(cur), Some(want)) = (current.frame(), goal.frame()) else {
            return Some(goal);
        };
        let origin = AcFrame::interpolate_origin(&cur, &want, a_t);
        let quat = AcFrame::interpolate_rotation(&cur, &want, a_r);
        let Some(next) = AcFrame::new(origin, quat) else {
            return Some(goal);
        };
        // §3.4's no-move deadband: both tests, both rigid flags clear, and the
        // *previous* pose handed back untouched rather than a re-lerped one.
        //
        // `Position::distance(next, current)` with both ids equal: the block delta
        // is the zero vector (§3.13.2 point 2), so the distance IS the block-local
        // difference — `2·F_EPSILON` is a real band here and never is on an absolute.
        let next_pos = Position::new(LandcellId(current.cell), next);
        let cur_pos = Position::new(LandcellId(current.cell), cur);
        if !rigid_t
            && !rigid_r
            && next_pos.distance(&cur_pos) < 2.0 * F_EPSILON
            && next.quat().close(cur.quat(), F_EPSILON)
        {
            return None;
        }
        Some(Pose::from_frame(current.cell, &next))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Yaw 0 faces north; the Frame's local +Y is world +Y.
    #[test]
    fn north_at_rest() {
        let c = FlyCamera::new(0, Vec3::ZERO);
        assert_eq!(c.frame().quat, [1.0, 0.0, 0.0, 0.0]);
        assert!((c.quat() * Vec3::Y - Vec3::Y).length() < 1e-6);
    }

    /// Positive pitch tips the look direction toward +Z (up); yaw +π/2 faces
    /// west (counter-clockwise from north in a Z-up right-handed world).
    #[test]
    fn axes_follow_convention() {
        let mut c = FlyCamera::new(0, Vec3::ZERO);
        c.pitch = 0.5;
        assert!((c.quat() * Vec3::Y).z > 0.0);
        c.pitch = 0.0;
        c.yaw = std::f32::consts::FRAC_PI_2;
        let f = c.quat() * Vec3::Y;
        assert!(f.x < -0.99, "yaw +90° faces −X (west), got {f}");
    }

    /// Holtburg's block — the poses are block-local, so the numbers are small
    /// whatever the cell.
    const CELL: u32 = 0xA9B4_0001;

    fn pose(y: f32) -> Pose {
        Pose {
            cell: CELL,
            pos: Vec3::new(0.0, y, 0.0),
            yaw: 0.0,
            pitch: 0.0,
        }
    }

    /// Run `hz` calls a second for `secs`, feeding each result back in, and hand back
    /// the camera's y at every call. This is the shape production runs: `step` is
    /// called every render frame and answers `None` between quanta.
    ///
    /// The frame rate is deliberately never a multiple of the quantum. `CPhysics::UseTime`
    /// compares `>= MIN_QUANTUM` against a real clock, so a client whose calls landed
    /// exactly on the boundary would step on every other one — true of retail too, and
    /// an artefact of the sampling rather than of the model.
    fn trace(hz: f64, secs: f64, start: Pose, goal: Pose) -> Vec<f32> {
        let mut sm = ChaseSmoothing::default();
        let mut cur = start;
        // Seed: the first call always takes the goal whole (§3.12), so start the run
        // one step in with the camera deliberately put back where it began.
        sm.step(0.0, cur, goal);
        cur = start;
        let n = (hz * secs) as u64;
        (1..=n)
            .map(|i| {
                if let Some(p) = sm.step(i as f64 / hz, cur, goal) {
                    cur = p;
                }
                cur.pos.y
            })
            .collect()
    }

    /// §3.4.1's clock. Between quanta the camera does not move AT ALL, and one that
    /// does is the frame-rate-dependent lerp the spec warns about.
    #[test]
    fn nothing_moves_between_physics_quanta() {
        let mut sm = ChaseSmoothing::default();
        let (start, goal) = (pose(0.0), pose(10.0));
        assert_eq!(
            sm.step(0.0, start, goal),
            Some(goal),
            "the first call seeds"
        );
        // 1/60 s: half a quantum. Two of them together cross one.
        assert_eq!(sm.step(1.0 / 60.0, start, goal), None);
        let stepped = sm
            .step(2.0 / 60.0, start, goal)
            .expect("a full quantum steps");
        assert!(stepped.pos.y > 0.0, "the quantum elapsed and nothing moved");
    }

    /// §3.4's arithmetic, quoted: `alpha = clamp(stiffness · dt · 10, ..1)` at the
    /// default stiffness 0.45, so one quantum covers exactly 0.45 · (1/30) · 10 = 0.15
    /// of the remaining distance. A spring, or a different rate constant, lands
    /// somewhere else.
    #[test]
    fn one_quantum_covers_fifteen_percent_of_the_gap() {
        let mut sm = ChaseSmoothing::default();
        let (start, goal) = (pose(0.0), pose(10.0));
        sm.step(0.0, start, goal);
        let p = sm.step(CAM_MIN_QUANTUM, start, goal).expect("one quantum");
        assert!(
            (p.pos.y - 1.5).abs() < 1e-4,
            "covered {} of 10, §3.4 says 1.5",
            p.pos.y
        );
    }

    /// **Board defect 72 itself.** The goal stops moving — the player let go — and the
    /// camera keeps closing on it for the best part of a second. That coast is the
    /// annoyance asked for back (board defect 72), and a rigid chase would have arrived on the first
    /// call and reported the same final position, so the test asserts the WHOLE curve.
    #[test]
    fn the_camera_coasts_after_the_input_stops() {
        // 144 Hz for a second: the goal never moves again after call one, so every
        // metre covered from here is coast.
        let hz = 144.0;
        let ys = trace(hz, 1.0, pose(0.0), pose(10.0));
        let at = |t: f64| ys[(hz * t) as usize - 1];
        // Still visibly short of the goal a third of a second after the input stopped,
        // where a rigid chase was there on call one...
        assert!(
            at(0.33) < 9.0,
            "a third of a second in it is at {}",
            at(0.33)
        );
        // ...still visibly moving there...
        assert!(at(0.40) - at(0.33) > 0.05, "the coast died by 0.33 s");
        // ...monotonically approaching and never overshooting, which is what makes it a
        // lerp rather than the spring §3.4 says it is not...
        for w in ys.windows(2) {
            assert!(w[1] >= w[0] && w[1] <= 10.0, "{ys:?} is not a lerp");
        }
        // ...and arrived, for practical purposes, a second in. The continuous time
        // constant is 1/(0.45·10) = 0.222 s, so a second is ~4.5 of them.
        assert!(at(1.0) > 9.8, "one second in it is only at {}", at(1.0));
    }

    /// §3.4.1's trap, as a regression test — and note what it is NOT testing. Because
    /// `alpha = stiffness · dt · 10` scales *with* `dt`, a per-frame lerp fed the real
    /// frame time is already an Euler integration of the same exponential and converges
    /// at very nearly the same rate; asserting "144 Hz and 31 Hz end up in the same
    /// place" therefore passes over the wrong implementation too, and the first version
    /// of this test did exactly that. Two things do discriminate, and both are here:
    ///
    /// * **The camera moves at most ~30 times a second, whatever the frame rate.** That
    ///   quantisation is the visible signature of §3.4.1's clock — at 1000 Hz a
    ///   per-frame lerp moves a thousand times and this moves thirty.
    /// * **The convergence still matches the analytic curve.** `e^(−4.5·t)` of the gap
    ///   is left after `t` seconds, so ~1.1 % after one. A client that stepped per frame
    ///   with a *fixed* `dt = 1/30` — the other mistake §3.4.1 names — would be at
    ///   `0.85^144`, i.e. arrived 4.8× too fast and reading as stiff and twitchy.
    #[test]
    fn the_camera_steps_on_the_quantum_whatever_the_frame_rate() {
        let (start, goal) = (pose(0.0), pose(10.0));
        for hz in [31.0, 60.0, 144.0, 1000.0] {
            let ys = trace(hz, 1.0, start, goal);
            let moves = ys.windows(2).filter(|w| w[1] != w[0]).count();
            // The ceiling is the discriminator: 30 a second however many frames were
            // drawn. The floor is a real retail property rather than slack — a client
            // running just under 60 fps never crosses a quantum inside one frame, so
            // `CPhysics::UseTime` skips and the pass runs on every OTHER frame. A 31 Hz
            // client therefore steps its camera 15 times a second, not 31.
            assert!(
                (15..=31).contains(&moves),
                "{hz} Hz moved the camera {moves} times in a second; the quantum allows \
                 at most 30, and the every-other-frame floor is 15"
            );
            let remaining = (10.0 - ys[ys.len() - 1]) / 10.0;
            assert!(
                (0.004..=0.03).contains(&remaining),
                "{hz} Hz left {remaining} of the gap after a second; the analytic \
                 e^-4.5 is 0.011"
            );
        }
    }

    /// §3.4's deadband: once there, the call reports "nothing moved" rather than
    /// handing back a re-lerped pose a hair away from the last one.
    #[test]
    fn the_deadband_holds_once_it_arrives() {
        let mut sm = ChaseSmoothing::default();
        let goal = pose(10.0);
        sm.step(0.0, pose(0.0), goal);
        assert_eq!(
            sm.step(CAM_MIN_QUANTUM, goal, goal),
            None,
            "sitting on the goal still moved"
        );
    }

    /// The rotation half is a shortest-arc slerp, so a goal just the other side of the
    /// yaw wrap turns the short way. Lerping the stored angle instead spins the camera
    /// almost all the way round, which no gate on position would ever notice.
    #[test]
    fn a_yaw_across_the_wrap_turns_the_short_way() {
        let mut sm = ChaseSmoothing::default();
        let near_pi = std::f32::consts::PI - 0.1;
        let start = Pose {
            cell: CELL,
            pos: Vec3::ZERO,
            yaw: near_pi,
            pitch: 0.0,
        };
        let goal = Pose {
            yaw: -near_pi,
            ..start
        };
        sm.step(0.0, start, goal);
        let mut cur = start;
        for i in 1..=10 {
            if let Some(p) = sm.step(i as f64 * CAM_MIN_QUANTUM, cur, goal) {
                cur = p;
            }
        }
        // The short way crosses ±π, so |yaw| must have GROWN past the start, not shrunk
        // toward zero on a 0.2-radian trip taken the long way round.
        assert!(
            cur.yaw.abs() >= near_pi - 1e-3,
            "yaw went from {near_pi} to {} — the long way round",
            cur.yaw
        );
    }

    /// Forward movement follows the yaw heading and stays level under pitch.
    #[test]
    fn movement_is_level() {
        let mut c = FlyCamera::new(0, Vec3::ZERO);
        c.pitch = 1.0;
        c.advance(
            &FlyInput {
                forward: 1.0,
                ..Default::default()
            },
            1.0,
        );
        assert!(c.pos.z.abs() < 1e-6);
        assert!((c.pos.y - c.speed).abs() < 1e-4);
    }
}

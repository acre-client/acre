//! The frame loop: commands in, a position+orientation **track** out.
//!
//! This is `frame.md` §3.4's drive chain — `Client::UseTime` → `Timer::update_time`,
//! `SmartBox::UseTime` → `CPhysics::UseTime` (the 30 Hz sweep gate) →
//! `CPhysicsObj::update_object` (the 0.2 s chunking) — with `movement.md` §3.6's
//! integration inside each step and §3.8's MoveTo manager ticking after it.
//!
//! Determinism is a promise this type makes: the same command stream and the same
//! frame times produce a bit-identical track. Nothing here reads a clock, a hash map's
//! iteration order, or an uninitialised float.

use std::sync::Arc;

use ac_types::position::Position;
use glam::Vec3;

use crate::collide::Landscape;
use crate::moveto::{MoveToManager, MovementParameters};
pub use crate::object::Placement;
use crate::object::{PhysicsError, PhysicsObj, StepReport};
use crate::state::{InterpretedMotionState, RawMotionState};
use crate::time::{Sweep, Timer};

/// One thing the client can be told to do (`movement.md` §3.9/§3.10).
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// A raw motion state — the MoveToState `0xF61C` payload, or the local
    /// equivalent of a key press.
    MoveToState(Box<RawMotionState>),
    /// AutonomousPosition `0xF753`: the client's own **position report**. As an input
    /// it is a resync — adopt the position without touching the motion state.
    AutonomousPosition(Position),
    /// The jump key going **down** (`CommenceJump` → `charge_jump`, §3.7). From a
    /// standstill this begins a standing long jump: the power bar fills, locomotion
    /// freezes, and a direction pressed before the release is spent on takeoff. It is
    /// a distinct command because retail's charged jump is a two-phase input and a
    /// client that collapses it into one loses the direction. `load` is the
    /// character's `InqLoad`, the charge gate's 0x49 input (§3.7.1 (5)).
    ChargeJump { load: f32 },
    /// Jump `0xF61B`: charge released. Yields the takeoff velocity and leaves the
    /// ground. With a landscape the arc is flown and landed (`collision.md` §3.11);
    /// without one the track marks the airborne interval unsimulated.
    Jump {
        extent: f32,
        /// `None` = `InqJumpVelocity` failed: `v_z` 0.0 (`movement.md` §3.7.2; item PB3).
        jump_skill: Option<f32>,
        load: f32,
    },
    /// `TurnToHeading` — compass degrees.
    TurnTo {
        heading: f32,
        params: Box<MovementParameters>,
    },
    /// `MoveToPosition`.
    MoveTo {
        target: Position,
        params: Box<MovementParameters>,
    },
    /// A server-sent **interpreted** state — `physics/movement.md` §3.10's type 0,
    /// applied through `move_to_interpreted_state`. Distinct from
    /// [`Command::MoveToState`] because the wire's type 0 carries the state
    /// *after* §3.4's adjust, so re-running the raw→interpreted conversion on it
    /// would apply the run/backwards normalisation twice.
    InterpretedState(Box<InterpretedMotionState>),
    /// A forced position (teleport / force-position): adopt it and reset the object's
    /// clock. The wire cell id is authoritative and is **not** recomputed.
    SetPosition(Position),
    /// `CMotionInterp::DoMotion(command, speed)` — the raw-side entry for a client-
    /// issued ACTION (an emote's motion from `Pose`, `ui/chat.md` §1.10): the command
    /// goes to the motion table and is mirrored into the raw state's action list with
    /// `stamp`, so the next `MoveToState` carries it (`movement.md` §3.4).
    DoMotion {
        command: u32,
        speed: f32,
        stamp: u16,
    },
}

/// One point of a track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackSample {
    /// The clock the sample was taken at (seconds, the `Timer::cur_time` scale).
    pub time: f64,
    pub position: Position,
    /// Compass heading, degrees — carried alongside the quaternion because it is what
    /// a movement comparison actually reads.
    pub heading: f32,
    /// True when the object was off the ground for any part of the interval that
    /// produced this sample. Without a landscape its translation is ballistic and
    /// unsimulated, and a consumer must not treat such an interval as parity data.
    pub airborne: bool,
}

/// The simulation: one object, its clock, its sweep, its MoveTo manager, and — when
/// it has one — the collision surface it runs over.
#[derive(Clone)]
pub struct Sim {
    pub timer: Timer,
    pub sweep: Sweep,
    pub obj: PhysicsObj,
    pub moveto: MoveToManager,
    /// Set when the object leaves the ground, cleared by the landing (`HitGround`,
    /// `collision.md` §3.11). Without a landscape nothing can land, so it stays set —
    /// which is exactly what the motion-only track means by "unsimulated interval".
    pub airborne_since: Option<f64>,
    /// The ground. `None` runs the sim motion-only (`phys-track`'s mode).
    pub land: Option<Arc<dyn Landscape + Send + Sync>>,
    /// The last `set_position_simple` (item CO5), for the gates.
    /// The last blip's placement record (item CO5; also on `obj.last_placement`).
    pub last_placement: Option<Placement>,
    /// **Item CO5d** — `frame.md` §3.4's `MIN_QUANTUM` sweep gate on
    /// `step_object`. `true` for every tracked creature (`Motions::observe`
    /// sets it — the objects `CPhysics::UseTime` steps in play); `false` for a
    /// bare `Sim` a harness drives by `step_object` at its own cadence (the
    /// harness IS the sweep there). `Motions::pre_co5d_frame_stepping` leaves
    /// a creature on `false` — the pre-CO5d stepper, the sabotage.
    pub step_gate: bool,
    /// **Item QM1** — the local player's position as this object's owner
    /// knows it, for `update_object`'s player vector and 96 m gate
    /// (`quantum.md` §3.1 steps 2–3); `None` for a bare harness `Sim`. The
    /// player's own `Sim` ([`Sim::frame`]) is its own player object.
    pub player: Option<Position>,
    quanta: Vec<f64>,
    /// The sweep gate's answer on the LAST [`Sim::frame`]: `Some(delta)` when
    /// the physics pass ran, with `delta = cur_time − last_update` — the one
    /// `dt` the camera callback inside that pass is handed (`render/camera.md`
    /// §3.4.1: `CameraManager::UpdateCamera`'s only caller is the sweep).
    last_sweep: Option<f64>,
}

impl std::fmt::Debug for Sim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sim")
            .field("timer", &self.timer)
            .field("sweep", &self.sweep)
            .field("obj", &self.obj)
            .field("moveto", &self.moveto)
            .field("airborne_since", &self.airborne_since)
            .field("land", &self.land.is_some())
            .finish()
    }
}

impl Sim {
    /// Start a sim with the object standing at `start` at clock time `start_time`, with
    /// no collision surface: motion only.
    pub fn new(start: Position, start_time: f64) -> Sim {
        let mut timer = Timer::new();
        timer.update_time(start_time);
        let mut obj = PhysicsObj::standing(start, start_time);
        // A `Sim` owns a `MoveToManager`: the object has a `MovementManager`.
        obj.movement_manager = true;
        Sim {
            timer,
            sweep: Sweep::new(start_time),
            obj,
            moveto: MoveToManager::new(),
            airborne_since: None,
            land: None,
            last_placement: None,
            step_gate: false,
            player: None,
            quanta: Vec::new(),
            last_sweep: None,
        }
    }

    /// Step 26 (`MovementManager::UseTime` = the MoveTo manager) as the
    /// `after_step` hook, traced only when a node is pending (the `[mvu.gate]`).
    fn moveto_tick(
        moveto: &mut MoveToManager,
        obj: &mut PhysicsObj,
        phys_now: f64,
        quantum: f64,
    ) -> Result<(), PhysicsError> {
        if !moveto.is_idle() {
            obj.tr(26);
        }
        moveto.use_time(obj, phys_now, quantum)
    }

    /// What the sweep gate decided on the last [`Sim::frame`]: the sweep's
    /// `delta` when it ran, `None` when the frame was inside the quantum.
    pub fn sweep_delta(&self) -> Option<f64> {
        self.last_sweep
    }

    /// **Item PH2** — whether this frame's [`Self::frame`] at `cur_time` will
    /// sweep (`Sweep::would_begin`): the ONE `CPhysics::UseTime` gate
    /// (`physics/frame.md` §3.4), which the object table's walk, the doors and
    /// the creatures follow — no second clock of their own.
    pub fn sweep_due(&self, cur_time: f64) -> bool {
        self.sweep.would_begin(cur_time)
    }

    /// The same, over a collision surface: gravity, ground contact and landings are
    /// simulated (`collision.md` §3.2–§3.7).
    pub fn with_landscape(
        start: Position,
        start_time: f64,
        land: Arc<dyn Landscape + Send + Sync>,
    ) -> Sim {
        let mut s = Sim::new(start, start_time);
        s.land = Some(land);
        s
    }

    /// **Item CO5 — `CPhysicsObj::SetPositionSimple(pos, 1)`** (`collision.md`
    /// §3.15.9(c) 5–7): the blip is a PLACEMENT that may slide —
    /// [`PhysicsObj::set_position_simple`] over this sim's landscape. The
    /// record is kept on `self.last_placement`.
    pub fn set_position_simple(&mut self, pos: Position) -> Placement {
        let land = self.land.clone();
        let report = self
            .obj
            .set_position_simple(pos, land.as_deref().map(|l| l as &dyn Landscape));
        self.last_placement = Some(report);
        report
    }

    /// Put the body on the ground under it and evaluate the contact there (§3.10).
    pub fn place_on_ground(&mut self) -> Result<(), PhysicsError> {
        let land = self.land.clone().ok_or(PhysicsError::NoLandscape)?;
        self.obj.place_on_ground(&*land)
    }

    /// The object's current pose as a track sample.
    pub fn sample(&self) -> TrackSample {
        TrackSample {
            time: self.timer.cur_time(),
            position: self.obj.position,
            heading: self.obj.position.frame.heading(),
            airborne: self.airborne_since.is_some(),
        }
    }

    /// Apply a command at the current instant.
    pub fn command(&mut self, cmd: &Command) -> Result<(), PhysicsError> {
        match cmd {
            Command::MoveToState(raw) => {
                // Any movement message cancels a running MoveTo and unsticks (§3.10).
                self.moveto.cancel();
                self.obj.set_raw_state((**raw).clone())?;
            }
            Command::AutonomousPosition(p) | Command::SetPosition(p) => {
                self.obj.position = *p;
            }
            Command::DoMotion {
                command,
                speed,
                stamp,
            } => {
                self.obj.do_motion(*command, *speed, *stamp)?;
            }
            Command::ChargeJump { load } => {
                self.obj
                    .charge_jump(*load)
                    .map_err(PhysicsError::JumpRefused)?;
            }
            Command::Jump {
                extent,
                jump_skill,
                load,
            } => {
                // `CMotionInterp::jump` (§3.7.1): `cancel_moveto()` before the ladder —
                // the MoveTo's turn does not ride the jump (item MJ1).
                self.moveto.cancel_move_to(&mut self.obj)?;
                self.obj
                    .jump(*extent, *jump_skill, *load)
                    .map_err(PhysicsError::JumpRefused)?;
                self.airborne_since = Some(self.timer.cur_time());
            }
            Command::TurnTo { heading, params } => {
                self.moveto.turn_to_heading(&self.obj, *heading, **params);
            }
            Command::MoveTo { target, params } => {
                self.moveto.move_to_position(&self.obj, *target, **params);
            }
            Command::InterpretedState(interp) => {
                // §3.10: any movement message cancels a running MoveTo first.
                self.moveto.cancel();
                self.obj.set_interpreted_state((**interp).clone())?;
            }
        }
        Ok(())
    }

    /// One rendered frame: latch the clock, run the sweep if the 30 Hz gate opens, and
    /// step the object. Returns `None` when this frame ran no physics.
    /// **Item TP7** — the frame of a body with NO cell (`collision.md` §3.10 (3), A·R437:
    /// `SetPositionInternal`'s no-cell arm clears `ACTIVE`): the clock and the process sweep
    /// run (`physics/frame.md` §3.4 — the sweep keeps running with no world), the object is
    /// not updated.
    pub fn frame_inactive(&mut self, raw_seconds: f64) {
        self.timer.update_time(raw_seconds);
        let cur = self.timer.cur_time();
        self.last_sweep = self.sweep.begin(cur);
    }

    pub fn frame(&mut self, raw_seconds: f64) -> Result<Option<StepReport>, PhysicsError> {
        self.timer.update_time(raw_seconds);
        let cur = self.timer.cur_time();
        let Some(delta) = self.sweep.begin(cur) else {
            self.last_sweep = None;
            return Ok(None);
        };
        self.last_sweep = Some(delta);
        // QM1: the player is an ordinary entry — his own player vector is
        // (0,0,0), `set_active(1)` every sweep (`quantum.md` §3.1).
        let me = self.obj.position;
        self.obj.update_object_gates(Some(&me), cur, true);
        let moveto = &mut self.moveto;
        let land = self.land.clone();
        let report = self.obj.update_object_with(
            cur,
            &mut self.quanta,
            land.as_deref().map(|l| l as &dyn Landscape),
            |obj, phys_now, quantum| Sim::moveto_tick(moveto, obj, phys_now, quantum),
        )?;
        if report.airborne {
            self.airborne_since.get_or_insert(cur);
        } else {
            self.airborne_since = None;
        }
        Ok(Some(report))
    }

    /// **Item DG3 — `CPhysics::UseTime` for a NON-player object** (`frame.md`
    /// §3.4, `animation.md` §3.11): the object's OWN per-object clock chunks the
    /// elapsed time, and per step the MoveTo machine (`MovementManager::UseTime`,
    /// §3.8) runs before `CSequence::update` integrates. There is no render
    /// sweep gate — that is the local player's frame (`Sim::frame`); every other
    /// object is walked directly by `CPhysics::UseTime`.
    pub fn step_object(&mut self, now: f64) -> Result<StepReport, PhysicsError> {
        // **Item CO5d** — `frame.md` §3.4: `CPhysics::UseTime` is ONE
        // per-frame sweep, `MIN_QUANTUM`-gated (the sweep runs iff ≥ 1/30 s
        // elapsed), and it steps every object. A tracked creature ran her
        // stepper on every rendered frame — 2.5 ms quanta at the reference rig's 400 fps,
        // so every count of quanta (the ladder's windows, the sticky steer's
        // step) ran 13× faster than retail's. Gated on the same sweep as the
        // player's `frame`.
        if self.step_gate && self.sweep.begin_tolerant(now).is_none() {
            self.last_sweep = None;
            return Ok(StepReport {
                outcome: crate::time::StepOutcome::Skipped,
                steps: 0,
                simulated: 0.0,
                airborne: !self.obj.on_walkable(),
            });
        }
        // QM1 (`quantum.md` §3.1 steps 1–3): the gates, the player vector and
        // the 96 m arm, before the ladder — with the player the owner handed in.
        let player = self.player;
        self.obj.update_object_gates(player.as_ref(), now, true);
        let moveto = &mut self.moveto;
        let land = self.land.clone();
        self.obj.update_object_with(
            now,
            &mut self.quanta,
            land.as_deref().map(|l| l as &dyn Landscape),
            |obj, phys_now, quantum| Sim::moveto_tick(moveto, obj, phys_now, quantum),
        )
    }

    /// Fly a takeoff to its landing (`collision.md` §3.11): apply the takeoff velocity
    /// in **object-local** axes — the form a captured `JumpPack` carries (§3.9) — clear
    /// the ground, and run frames until the body lands or `max_seconds` elapse.
    ///
    /// This is the shape a captured jump is replayed in, so it reports what a capture
    /// can be compared against: the apex, the landing instant, and how far the landing
    /// sits off the standing law.
    pub fn fly(
        &mut self,
        takeoff_local: Vec3,
        frame_dt: f64,
        max_seconds: f64,
    ) -> Result<Flown, PhysicsError> {
        let land = self.land.clone().ok_or(PhysicsError::NoLandscape)?;
        let start = self.timer.cur_time();
        let z0 = self.obj.position.origin().z;
        // §3.11's takeoff: LeaveGround, then the velocity, then gravity.
        let _ = self.obj.set_on_walkable(false);
        self.obj.transient &= !crate::object::transient::CONTACT;
        self.obj.contact_plane = None;
        self.obj.set_local_velocity(takeoff_local);
        self.obj.calc_acceleration();
        self.airborne_since = Some(start);

        let mut f = Flown {
            landed_at: None,
            apex: 0.0,
            landing_z: z0,
            landing_offset: 0.0,
            track: vec![(start, z0)],
        };
        let mut t = start;
        while t < start + max_seconds {
            t += frame_dt;
            if self.frame(t)?.is_none() {
                continue;
            }
            let z = self.obj.position.origin().z;
            f.track.push((self.timer.cur_time(), z));
            f.apex = f.apex.max(z - z0);
            if self.obj.on_walkable() {
                f.landed_at = Some(self.timer.cur_time());
                f.landing_z = z;
                if let Some(g) = land.ground_z(&self.obj.position) {
                    f.landing_offset = z - (g + self.obj.body.standing_offset());
                }
                break;
            }
        }
        Ok(f)
    }

    /// Run frames at a fixed cadence up to `t_end`, sampling the track after every
    /// frame that ran physics.
    ///
    /// **The frame cadence is not observable in a packet capture** and retail's is the
    /// render frame rate. Its only effect on the result is where the ≤ 1/30 s
    /// unsimulated remainder falls (`frame.md` §3.4) — bounded by one MIN_QUANTUM of
    /// travel. `phys-track` quantifies that as part of its tolerance.
    pub fn advance_to(
        &mut self,
        t_end: f64,
        frame_dt: f64,
        track: &mut Vec<TrackSample>,
    ) -> Result<(), PhysicsError> {
        let mut t = self.timer.cur_time();
        while t < t_end {
            t = (t + frame_dt).min(t_end);
            if self.frame(t)?.is_some() {
                track.push(self.sample());
            }
        }
        // Always finish on the requested instant so the caller can compare at it.
        if track.last().map(|s| s.time) != Some(self.timer.cur_time()) {
            track.push(self.sample());
        }
        Ok(())
    }

    /// The object's current global velocity (ballistic; nonzero only after a jump).
    pub fn velocity(&self) -> Vec3 {
        self.obj.velocity
    }
}

/// One flown arc: what [`Sim::fly`] saw.
#[derive(Debug, Clone, PartialEq)]
pub struct Flown {
    /// When the body landed (`HitGround`), or `None` if it was still falling.
    pub landed_at: Option<f64>,
    /// The highest point above the takeoff — the ballistic apex `v_z²/19.6`.
    pub apex: f32,
    pub landing_z: f32,
    /// How far the landing sits off the standing law (`plane_z + standing_offset`).
    pub landing_offset: f32,
    /// `(time, z)` after every swept frame, the takeoff included.
    pub track: Vec<(f64, f32)>,
}

impl Flown {
    /// The flown height at an instant, linearly between samples. `None` outside the
    /// flight window.
    pub fn z_at(&self, t: f64) -> Option<f32> {
        let first = self.track.first()?;
        let last = self.track.last()?;
        if t < first.0 || t > last.0 {
            return None;
        }
        let i = self.track.partition_point(|s| s.0 <= t);
        if i == 0 {
            return Some(first.1);
        }
        let a = self.track[i - 1];
        match self.track.get(i) {
            None => Some(a.1),
            Some(b) => {
                let span = b.0 - a.0;
                if span <= 0.0 {
                    return Some(a.1);
                }
                let f = ((t - a.0) / span) as f32;
                Some(a.1 + (b.1 - a.1) * f)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::frame::{quat_for_heading, Frame};
    use ac_types::LandcellId;

    use crate::collide::Landscape;
    use crate::command::{command, HoldKey};

    fn start() -> Position {
        Position::new(
            LandcellId(0x0102_0001),
            Frame::new(Vec3::new(96.0, 96.0, 10.0), quat_for_heading(0.0)).unwrap(),
        )
    }

    fn running_state() -> Command {
        Command::MoveToState(Box::new(RawMotionState {
            current_holdkey: HoldKey::Run,
            forward_command: command::WALK_FORWARD,
            ..Default::default()
        }))
    }

    #[test]
    fn a_run_track_advances_at_the_ground_rate() {
        let mut s = Sim::new(start(), 0.0);
        s.obj.run_rate = 2.0;
        s.command(&running_state()).unwrap();
        let mut track = Vec::new();
        s.advance_to(3.0, 1.0 / 60.0, &mut track).unwrap();
        let d = start().distance(&s.obj.position);
        // 8 m/s × 3 s = 24 m, minus at most one MIN_QUANTUM of carried remainder
        // (plus f32 accumulation, which is why the upper side has a hair of slack).
        assert!(d <= 24.001 && (24.0 - d) < 8.0 / 30.0 + 1e-3, "{d} m");
        // One sample per frame that actually swept: 60 Hz frames against the 1/30 s
        // gate leave roughly every third frame outside it once the accumulated
        // f64 delta lands a hair under MIN_QUANTUM.
        assert!(track.len() > 55, "swept frames: {}", track.len());
    }

    #[test]
    fn the_track_is_bit_identical_across_runs() {
        let bits = |()| {
            let mut s = Sim::new(start(), 0.0);
            s.obj.run_rate = 2.37;
            s.command(&running_state()).unwrap();
            let mut track = Vec::new();
            s.advance_to(5.0, 1.0 / 61.0, &mut track).unwrap();
            track
                .iter()
                .map(|t| {
                    (
                        t.time.to_bits(),
                        t.position.objcell.raw(),
                        t.position.origin().to_array().map(f32::to_bits),
                        t.position.frame.quat().to_array().map(f32::to_bits),
                        t.heading.to_bits(),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(()), bits(()));
    }

    #[test]
    fn a_faster_frame_rate_changes_the_track_only_within_one_min_quantum() {
        // The unobservable-cadence claim, as an assertion.
        let end = |frame_dt: f64| {
            let mut s = Sim::new(start(), 0.0);
            s.obj.run_rate = 2.0;
            s.command(&running_state()).unwrap();
            let mut track = Vec::new();
            s.advance_to(4.0, frame_dt, &mut track).unwrap();
            s.obj.position
        };
        let a = end(1.0 / 60.0);
        let b = end(1.0 / 144.0);
        let drift = a.distance(&b);
        assert!(drift <= 8.0 / 30.0 + 1e-3, "cadence drift {drift} m");
    }

    #[test]
    fn jump_marks_the_track_airborne_instead_of_inventing_ballistics() {
        let mut s = Sim::new(start(), 0.0);
        s.obj.run_rate = 2.0;
        s.command(&running_state()).unwrap();
        let mut track = Vec::new();
        s.advance_to(1.0, 1.0 / 60.0, &mut track).unwrap();
        s.command(&Command::Jump {
            extent: 1.0,
            jump_skill: Some(0.0),
            load: 0.0,
        })
        .unwrap();
        let before = s.obj.position;
        track.clear();
        s.advance_to(2.0, 1.0 / 60.0, &mut track).unwrap();
        assert!(track.iter().all(|t| t.airborne));
        assert_eq!(s.obj.position.origin(), before.origin());
        assert!(
            s.velocity().z > 2.0,
            "the takeoff velocity is kept for the flight"
        );
    }

    #[test]
    fn turn_to_produces_an_orientation_track() {
        let mut s = Sim::new(start(), 0.0);
        s.command(&Command::TurnTo {
            heading: 270.0,
            params: Box::new(MovementParameters::default()),
        })
        .unwrap();
        let mut track = Vec::new();
        s.advance_to(4.0, 1.0 / 60.0, &mut track).unwrap();
        assert!((s.obj.position.frame.heading() - 270.0).abs() < 0.5);
        // It turned the short way: through 315°, never through 90°.
        assert!(track.iter().all(|t| t.heading > 260.0 || t.heading < 5.0));
        // And it did not translate.
        assert!(start().distance(&s.obj.position) < 1e-3);
    }

    // ---- collision: gravity, the arc, the landing, and edges -------------------------

    const BLOCK: u32 = 0x0102;

    fn ground(z: f32) -> crate::collide::FlatLandscape {
        crate::collide::FlatLandscape::block(BLOCK, z, Vec3::Z)
    }

    fn standing_at(land: &crate::collide::FlatLandscape, x: f32, y: f32) -> Sim {
        use ac_types::LandcellId;
        let start = Position::new(
            LandcellId((BLOCK << 16) | 0x25),
            Frame::new(Vec3::new(x, y, 0.0), quat_for_heading(90.0)).unwrap(),
        );
        let mut sim = Sim::with_landscape(start, 0.0, std::sync::Arc::new(land.clone()));
        sim.place_on_ground().unwrap();
        sim
    }

    /// A jump flies the parabola the takeoff velocity implies and **lands** — apex
    /// `v_z²/19.6`, flight time `2·v_z/9.8`, and the landing on the standing law
    /// (`collision.md` §3.2/§3.11, the laws §6 C5/C7 measure on captures).
    #[test]
    fn a_jump_flies_its_arc_and_lands_on_the_ground() {
        let land = ground(10.0);
        let mut sim = standing_at(&land, 108.0, 108.0);
        assert!((sim.obj.position.origin().z - 10.005).abs() < 1e-4);

        let v_z = 2.6192f32; // √(19.6·0.35), the captured floor jump (§6 C5)
        let flown = sim.fly(Vec3::new(0.0, 0.0, v_z), 1.0 / 60.0, 4.0).unwrap();
        let landed = flown.landed_at.expect("the jump must land");

        let apex_law = v_z * v_z / 19.6;
        assert!(
            (flown.apex - apex_law).abs() < 0.02,
            "apex {} vs {apex_law}",
            flown.apex
        );
        let time_law = 2.0 * v_z as f64 / 9.8;
        assert!(
            (landed - time_law).abs() < 0.2,
            "flight took {landed} s, the law says {time_law}"
        );
        assert!(
            (sim.obj.position.origin().z - 10.005).abs() < 1e-3,
            "landed at {}",
            sim.obj.position.origin().z
        );
        assert_eq!(sim.obj.hit_ground_count, 1, "HitGround fires exactly once");
        assert_eq!(sim.obj.leave_ground_count, 1);
        assert!(sim.obj.on_walkable() && sim.obj.contact());
        assert!(sim.airborne_since.is_none(), "the landing clears the flag");
    }

    /// A running jump keeps its horizontal speed through the flight — gravity acts on
    /// z alone (the measurement `phys-track` could not make: a 1 Hz position cadence
    /// cannot resolve a ~1 s flight, so this asserts the law in the sim and the corpus
    /// is where it gets a capture witness — see BACKLOG).
    #[test]
    fn a_running_jump_keeps_its_horizontal_speed_through_the_flight() {
        let land = ground(10.0);
        let mut sim = standing_at(&land, 60.0, 108.0);
        let before = sim.obj.position;
        let (vx, vz) = (8.0f32, 2.6192f32);
        // Heading 90° (east): the local +y axis points along +x in the world.
        let flown = sim.fly(Vec3::new(0.0, vx, vz), 1.0 / 60.0, 4.0).unwrap();
        let landed = flown.landed_at.expect("the jump must land");
        let d = before.get_offset(&sim.obj.position);
        let expected = vx as f64 * landed;
        assert!(
            (d.x as f64 - expected).abs() < 0.35,
            "flew {} m horizontally in {landed:.3} s at {vx} m/s (law {expected:.3})",
            d.x
        );
        assert!(d.y.abs() < 0.01, "no drift off the takeoff heading");
    }

    /// Walking off a drop shallower than the step-down height follows the ground down;
    /// a deeper one stops the body at the rim (`collision.md` §3.4/§3.6 — the ground
    /// seek's budget, and `edge_slide`'s "not standing ⇒ fall" being the *only* way
    /// off).
    #[test]
    fn a_shallow_step_is_followed_and_a_deep_one_stops_the_body() {
        for (drop, expect_crossing) in [(1.0f32, true), (4.0, false)] {
            let mut land = ground(10.0);
            // Everything east of x = 120 (cx ≥ 5) sits `drop` metres lower.
            for cx in 5..8u32 {
                for cy in 0..8u32 {
                    land.add_slope((BLOCK << 16) | (cx * 8 + cy + 1), 10.0 - drop, Vec3::Z);
                }
            }
            let mut sim = standing_at(&land, 108.0, 108.0);
            sim.obj.run_rate = 1.0;
            sim.command(&running_state()).unwrap();
            let mut track = Vec::new();
            sim.advance_to(6.0, 1.0 / 60.0, &mut track).unwrap();

            let x = sim.obj.position.origin().x;
            let z = sim.obj.position.origin().z;
            if expect_crossing {
                assert!(x > 130.0, "a {drop} m step should be walked down: x {x}");
                assert!((z - (10.005 - drop)).abs() < 0.01, "z {z} after the step");
            } else {
                assert!(
                    x < 121.0,
                    "a {drop} m drop must stop the body at the rim, not drop it: x {x}"
                );
                assert!((z - 10.005).abs() < 0.01, "z {z} at the rim");
                assert!(sim.obj.on_walkable(), "it is still standing on the top");
            }
            // Whatever happened, the body is never inside the ground (the residue is
            // the f32 plane evaluation, not a body under the surface).
            assert!(land.penetration(&sim.obj.position, &sim.obj.body) < 1e-4);
        }
    }

    /// ...and a jump off that same rim lands on the lower ground: the edge stops a
    /// walker, not a jumper (§3.11).
    #[test]
    fn a_jump_off_a_rim_lands_on_the_lower_ground() {
        let mut land = ground(10.0);
        for cx in 5..8u32 {
            for cy in 0..8u32 {
                land.add_slope((BLOCK << 16) | (cx * 8 + cy + 1), 6.0, Vec3::Z);
            }
        }
        let mut sim = standing_at(&land, 119.0, 108.0);
        let flown = sim
            .fly(Vec3::new(0.0, 8.0, 2.6192), 1.0 / 60.0, 5.0)
            .unwrap();
        assert!(flown.landed_at.is_some(), "the jumper must land");
        assert!(
            sim.obj.position.origin().x > 121.0,
            "it should have cleared the rim: x {}",
            sim.obj.position.origin().x
        );
        assert!(
            (sim.obj.position.origin().z - 6.005).abs() < 0.01,
            "landed at {} instead of the lower ground",
            sim.obj.position.origin().z
        );
    }

    /// Without ground, a body falls — and keeps falling at the parabola, which is what
    /// makes an unloaded landscape safe rather than silently solid.
    #[test]
    fn a_body_over_nothing_falls() {
        use ac_types::LandcellId;
        let start = Position::new(
            LandcellId((BLOCK << 16) | 0x25),
            Frame::new(Vec3::new(108.0, 108.0, 50.0), quat_for_heading(0.0)).unwrap(),
        );
        let land: std::sync::Arc<dyn crate::collide::Landscape + Send + Sync> =
            std::sync::Arc::new(crate::collide::EmptyLandscape);
        let mut sim = Sim::with_landscape(start, 0.0, land);
        sim.obj.set_on_walkable(false).unwrap();
        sim.obj.transient &= !crate::object::transient::CONTACT;
        sim.obj.calc_acceleration();
        let mut track = Vec::new();
        sim.advance_to(2.0, 1.0 / 60.0, &mut track).unwrap();
        let fallen = 50.0 - sim.obj.position.origin().z;
        // ~4.9·T² over 2 s, minus the un-simulated remainder of the last chunk.
        assert!((15.0..=20.0).contains(&fallen), "fell {fallen} m in 2 s");
        assert!(!sim.obj.on_walkable());
    }

    #[test]
    fn a_two_second_stall_is_discarded_not_fast_forwarded() {
        let mut s = Sim::new(start(), 0.0);
        s.obj.run_rate = 2.0;
        s.command(&running_state()).unwrap();
        let mut track = Vec::new();
        s.advance_to(1.0, 1.0 / 60.0, &mut track).unwrap();
        let before = s.obj.position;
        // One frame, 3 s later: > HUGE_QUANTUM, so nothing is simulated.
        s.frame(4.0).unwrap();
        assert!(before.distance(&s.obj.position) < 1e-4);
    }
}

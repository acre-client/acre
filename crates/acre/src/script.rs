//! The scripted movement sequence C4.3 drives against a live server: walk, run,
//! jump, take a portal.
//!
//! The runner is I/O-free for the same reason [`crate::Session`] is: it takes frame
//! times and returns [`Outgoing`] actions, so the same sequence runs live and in a
//! unit test. `main.rs` owns the socket and the clock.
//!
//! What each step is made of comes from `specs/physics/movement.md` §3.4 — a step is
//! a **key press**, i.e. a raw-motion-state edge, and §3.9 turns each edge into a
//! `MoveToState`. Nothing here reaches around the driver to move the body directly.

use crate::movement::{running, standing, walking, MoveDriver, Outgoing, ServerReaction};
use ac_physics::command::command;
use ac_physics::state::RawMotionState;
use ac_physics::PhysicsError;
use ac_types::position::Position;

/// How close to the wanted heading a turn stops (degrees). A turn is a key release,
/// so this is the hysteresis of a human letting go of an arrow key, not a tolerance
/// on anything the spec states.
const HEADING_TOLERANCE: f32 = 2.0;
/// A `RunTo` gives up on its approach after this long — a portal that never fires
/// must fail the run, not hang it.
const APPROACH_TIMEOUT: f64 = 60.0;
/// How long an approach may make no progress before it steers around whatever is in
/// the way, and how little counts as no progress.
const STALL_WINDOW: f64 = 1.5;
const STALL_PROGRESS: f32 = 1.0;
/// How far a detour turns off the direct heading, and how long it holds before the
/// approach re-aims at its target.
const DETOUR_STEP: f32 = 30.0;
const DETOUR_SECONDS: f64 = 3.0;
/// Inside this distance an approach drops from a run to a walk. A 4 m/s runner
/// covers more than a metre per physics step, so it orbits a metre-wide target
/// forever; the NonCombat walk rate (2.6 m/s) converges on it. This is how a player
/// arrives somewhere precise, and it costs the approach nothing — the run is what
/// covers the distance.
const CLOSE_IN_DISTANCE: f32 = 8.0;

/// One scripted step.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Stand still for `seconds` (the position heartbeat, and the settle after a
    /// teleport).
    Stand { seconds: f64 },
    /// Turn on the spot to a compass heading.
    Face { heading: f32 },
    /// Turn on the spot to face a world position — the heading is only known once
    /// the run has arrived somewhere, so it cannot be baked into a `Face`.
    FaceTarget { target: Position },
    /// Hold the forward key for `seconds`.
    Walk { seconds: f64 },
    /// Hold forward **and** the run key for `seconds`.
    Run { seconds: f64 },
    /// Hold the jump key for `charge_seconds`, release at `extent`, and wait for the
    /// landing (`collision.md` §3.11).
    Jump {
        extent: f32,
        charge_seconds: f64,
        /// Run into the jump instead of jumping from a standstill.
        running: bool,
    },
    /// Face `target` and run at it until within `radius`, or until the landblock
    /// changes under us — which is what taking a portal looks like from here.
    RunTo {
        target: Position,
        radius: f32,
        /// Finish the step the moment the landblock changes (the portal fired).
        finish_on_teleport: bool,
    },
}

/// Where a step is in its own little state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fresh,
    Turning,
    Moving,
    Charging,
    Airborne,
}

/// What the run proved, and what it caught (§3.9/§3.10/§3.11).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunReport {
    pub move_to_states: usize,
    pub autonomous_positions: usize,
    pub jumps: usize,
    /// Server movement addressed to us that was our own echo — acceptance.
    pub own_echoes: usize,
    /// Server movement addressed to us with `autonomous` clear: `LoseControlToServer`.
    /// **A rejection.**
    pub server_control: usize,
    /// Server positions taken by the ordinary arm (§3.11.2 (j) LOCAL 3) — the leash
    /// re-anchored, the body not moved. Routine.
    pub position_syncs: usize,
    /// Server positions taken by the force-position arm (`BlipPlayer`): the server
    /// moved us. **A rejection.**
    pub rubber_bands: usize,
    /// Positions taken by the teleport arm (a newer `TELEPORT_TS`) and adopted.
    pub teleports: usize,
    /// The landblocks the run visited, in order.
    pub blocks: Vec<u32>,
    /// Per-step travel, for the run log: `(label, metres, seconds)`.
    pub legs: Vec<(String, f32, f64)>,
    /// Distance covered on the ground, metres.
    pub travelled: f32,
    /// The worst |z − ground| while standing on the ground, metres.
    pub worst_ground_error: f32,
}

/// The scripted run: a driver, a step list, and the accounting.
pub struct Runner {
    pub driver: MoveDriver,
    pub report: RunReport,
    steps: Vec<Step>,
    idx: usize,
    phase: Phase,
    step_started: f64,
    step_start_pos: Option<Position>,
    /// The heading a `Face`/`RunTo` is turning to.
    want_heading: f32,
    /// Set by the caller when the server teleported us (a `RunTo` finishes on it).
    teleported: bool,
    last_position: Option<Position>,
    /// Stall detection for an approach: where the body was when the check last
    /// reset, and when.
    stall_from: Option<(Position, f64)>,
    /// While set, the approach holds a detour heading instead of re-aiming at its
    /// target (see [`Runner::detour`]).
    detour_until: f64,
    /// The detour offset currently applied, degrees.
    detour_angle: f32,
    /// Whether the approach currently holds the run key (see [`CLOSE_IN_DISTANCE`]).
    approach_running: bool,
}

impl Runner {
    pub fn new(driver: MoveDriver, steps: Vec<Step>) -> Runner {
        let block = driver.position().objcell.raw() >> 16;
        Runner {
            driver,
            report: RunReport {
                blocks: vec![block],
                ..RunReport::default()
            },
            steps,
            idx: 0,
            phase: Phase::Fresh,
            step_started: f64::NAN,
            step_start_pos: None,
            want_heading: 0.0,
            teleported: false,
            last_position: None,
            stall_from: None,
            detour_until: f64::NEG_INFINITY,
            detour_angle: 0.0,
            approach_running: true,
        }
    }

    pub fn finished(&self) -> bool {
        self.idx >= self.steps.len()
    }

    /// Append more steps — how the live run stages itself: it first walks back to a
    /// fixed anchor, and only then can it see (and choose) the portal to run at, since
    /// the server streams the surroundings by proximity.
    pub fn extend(&mut self, steps: impl IntoIterator<Item = Step>) {
        self.steps.extend(steps);
    }

    /// The step currently running, for a log line.
    pub fn current(&self) -> Option<&Step> {
        self.steps.get(self.idx)
    }

    /// One frame: advance the sim, run the script, and return everything to send.
    pub fn frame(&mut self, now: f64) -> Result<Vec<Outgoing>, PhysicsError> {
        let mut out = self.driver.frame(now)?;
        self.account_travel();
        self.advance(now, &mut out)?;
        for o in &out {
            if o.what.starts_with("MoveToState") {
                self.report.move_to_states += 1;
            } else if o.what.starts_with("AutonomousPosition") {
                self.report.autonomous_positions += 1;
            } else if o.what == "Jump" {
                self.report.jumps += 1;
            }
        }
        Ok(out)
    }

    /// Fold in how the server reacted (classified by [`MoveDriver`]).
    pub fn on_reaction(&mut self, r: ServerReaction) {
        match r {
            ServerReaction::OwnEcho => self.report.own_echoes += 1,
            // A suppressed walk is still `LoseControlToServer` from the wire's
            // side; the script never sets the switch, so this arm is for the
            // exhaustiveness check and counts it as what it is.
            ServerReaction::ServerControl | ServerReaction::ServerWalkSuppressed => {
                self.report.server_control += 1
            }
            // Item SY1 — the arm is the stamp's (§3.11.2 (j) LOCAL 3), never a distance.
            ServerReaction::PositionOrdinary => self.report.position_syncs += 1,
            ServerReaction::PositionTeleport => self.report.teleports += 1,
            ServerReaction::PositionBlip => self.report.rubber_bands += 1,
            ServerReaction::Stale => {}
        }
    }

    /// The caller adopted a server teleport: a running `RunTo` is satisfied.
    pub fn note_teleport(&mut self) {
        self.teleported = true;
        let block = self.driver.position().objcell.raw() >> 16;
        if self.report.blocks.last() != Some(&block) {
            self.report.blocks.push(block);
        }
        // The body moved without walking there; do not bill it as travel.
        self.last_position = Some(self.driver.position());
    }

    /// Ground truth after each frame: distance walked, and how far off the ground the
    /// body is while it claims to be standing on it.
    fn account_travel(&mut self) {
        let p = self.driver.position();
        if let Some(prev) = self.last_position {
            let d = prev.distance(&p);
            // A cross-block step is measured by `get_offset`, so it is finite and
            // small; anything huge is a teleport the caller already noted.
            if d.is_finite() && d < 10.0 {
                self.report.travelled += d;
            }
        }
        self.last_position = Some(p);
        let block = p.objcell.raw() >> 16;
        if self.report.blocks.last() != Some(&block) {
            self.report.blocks.push(block);
        }
        if let (Some(land), true) = (
            self.driver.sim.land.clone(),
            self.driver.sim.obj.on_walkable(),
        ) {
            if let Some(g) = land.ground_z(&p) {
                let err =
                    (p.frame.origin.z - (g + self.driver.sim.obj.body.standing_offset())).abs();
                if err.is_finite() {
                    self.report.worst_ground_error = self.report.worst_ground_error.max(err);
                }
            }
        }
    }

    /// The script's own state machine: enter steps, tick them, retire them.
    fn advance(&mut self, now: f64, out: &mut Vec<Outgoing>) -> Result<(), PhysicsError> {
        loop {
            let Some(step) = self.steps.get(self.idx).cloned() else {
                return Ok(());
            };
            if self.phase == Phase::Fresh {
                self.step_started = now;
                self.step_start_pos = Some(self.driver.position());
                self.stall_from = None;
                self.detour_until = f64::NEG_INFINITY;
                self.detour_angle = 0.0;
                self.approach_running = true;
                self.enter(&step, out)?;
            }
            if self.complete(&step, now)? {
                self.exit(&step, out)?;
                let travelled = self
                    .step_start_pos
                    .map(|p| p.distance(&self.driver.position()))
                    .filter(|d| d.is_finite() && *d < 1_000.0)
                    .unwrap_or(0.0);
                self.report
                    .legs
                    .push((label(&step), travelled, now - self.step_started));
                self.idx += 1;
                self.phase = Phase::Fresh;
                self.teleported = false;
                continue;
            }
            self.tick(&step, now, out)?;
            return Ok(());
        }
    }

    fn enter(&mut self, step: &Step, out: &mut Vec<Outgoing>) -> Result<(), PhysicsError> {
        match step {
            Step::Stand { .. } => {
                self.phase = Phase::Moving;
                out.extend(self.driver.set_raw_state(standing())?);
            }
            Step::Walk { .. } => {
                self.phase = Phase::Moving;
                out.extend(self.driver.set_raw_state(walking())?);
            }
            Step::Run { .. } => {
                self.phase = Phase::Moving;
                out.extend(self.driver.set_raw_state(running())?);
            }
            Step::Face { heading } => {
                self.want_heading = *heading;
                self.phase = Phase::Turning;
                let s = turning(delta_heading(self.driver.heading(), *heading), standing());
                out.extend(self.driver.set_raw_state(s)?);
            }
            Step::FaceTarget { target } => {
                self.want_heading = self.driver.position().heading(target);
                self.phase = Phase::Turning;
                let s = turning(
                    delta_heading(self.driver.heading(), self.want_heading),
                    standing(),
                );
                out.extend(self.driver.set_raw_state(s)?);
            }
            Step::RunTo { target, .. } => {
                self.want_heading = self.driver.position().heading(target);
                self.approach_running = self.driver.position().distance(target) > CLOSE_IN_DISTANCE;
                self.phase = Phase::Turning;
                let s = turning(
                    delta_heading(self.driver.heading(), self.want_heading),
                    standing(),
                );
                out.extend(self.driver.set_raw_state(s)?);
            }
            Step::Jump { running: r, .. } => {
                self.phase = Phase::Charging;
                if *r {
                    out.extend(self.driver.set_raw_state(running())?);
                }
                // §3.7: the key going down. From a standstill this is the charged
                // standing long jump; while running it is an ordinary hop.
                out.extend(self.driver.charge_jump(0.0)?);
            }
        }
        Ok(())
    }

    fn tick(&mut self, step: &Step, now: f64, out: &mut Vec<Outgoing>) -> Result<(), PhysicsError> {
        match step {
            Step::Face { heading } => {
                if self.phase == Phase::Turning
                    && delta_heading(self.driver.heading(), *heading).abs() <= HEADING_TOLERANCE
                {
                    self.phase = Phase::Moving;
                    out.extend(self.driver.set_raw_state(standing())?);
                }
            }
            Step::FaceTarget { .. } => {
                if self.phase == Phase::Turning
                    && delta_heading(self.driver.heading(), self.want_heading).abs()
                        <= HEADING_TOLERANCE
                {
                    self.phase = Phase::Moving;
                    out.extend(self.driver.set_raw_state(standing())?);
                }
            }
            Step::RunTo { target, .. } => match self.phase {
                Phase::Turning => {
                    if delta_heading(self.driver.heading(), self.want_heading).abs()
                        <= HEADING_TOLERANCE
                    {
                        self.phase = Phase::Moving;
                        let s = self.approach_state(target);
                        out.extend(self.driver.set_raw_state(s)?);
                    }
                }
                _ => {
                    // Drop to a walk for the last few metres so the approach settles
                    // on its target instead of overshooting past it every step.
                    let close = self.driver.position().distance(target) <= CLOSE_IN_DISTANCE;
                    if close == self.approach_running {
                        self.approach_running = !close;
                        let s = self.approach_state(target);
                        out.extend(self.driver.set_raw_state(s)?);
                    }
                    if let Some(angle) = self.stalled(now) {
                        // The approach is against something. C4.2 scoped collision to
                        // terrain and statics and deliberately left `edge_slide` out
                        // (`collision.md` §5), so an edge **blocks** a runner instead
                        // of skirting it — a wall is a dead stop, not a graze. Steering
                        // around it is the script's job, exactly as a player's is; the
                        // physics is not being papered over, it is being navigated.
                        let want = self.driver.position().heading(target) + angle;
                        self.want_heading = (want + 360.0) % 360.0;
                        self.detour_until = now + DETOUR_SECONDS;
                        self.detour_angle = angle;
                        self.phase = Phase::Turning;
                        let base = self.approach_state(target);
                        let s = turning(
                            delta_heading(self.driver.heading(), self.want_heading),
                            base,
                        );
                        out.extend(self.driver.set_raw_state(s)?);
                    } else if now >= self.detour_until {
                        // Re-aim if the approach has drifted off the target.
                        let want = self.driver.position().heading(target);
                        if delta_heading(self.driver.heading(), want).abs() > 10.0 {
                            self.want_heading = want;
                            self.phase = Phase::Turning;
                            let base = self.approach_state(target);
                            let s = turning(delta_heading(self.driver.heading(), want), base);
                            out.extend(self.driver.set_raw_state(s)?);
                        }
                    }
                }
            },
            Step::Jump {
                extent,
                charge_seconds,
                ..
            } if self.phase == Phase::Charging && now - self.step_started >= *charge_seconds => {
                {
                    self.phase = Phase::Airborne;
                    // The character's jump qualities are M5's (`movement.md` §3.7's
                    // `jump_skill`/`load` are weenie attributes this client has none
                    // of), so the takeoff is the spec's own floor: `jump_height`
                    // clamps to 0.35 m and `v_z` to √(19.6·0.35) = 2.6192 m/s — the
                    // value 6,790 corpus jumps land on exactly (`collision.md` §6 C5).
                    out.extend(self.driver.jump(*extent, Some(0.0), 0.0)?);
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The motion state an approach holds right now: a run until it is nearly there,
    /// then a walk (see [`CLOSE_IN_DISTANCE`]).
    fn approach_state(&mut self, target: &Position) -> RawMotionState {
        self.approach_running = self.driver.position().distance(target) > CLOSE_IN_DISTANCE;
        if self.approach_running {
            running()
        } else {
            walking()
        }
    }

    /// Has the approach stopped making progress? Returns the detour angle to try.
    ///
    /// Progress is sampled over a window rather than per frame because a runner that
    /// is turning legitimately covers no ground for a moment. Successive stalls widen
    /// the detour and alternate its sign, so a body pinned in a corner works its way
    /// out instead of grinding against the same wall.
    fn stalled(&mut self, now: f64) -> Option<f32> {
        let here = self.driver.position();
        let (from, since) = *self.stall_from.get_or_insert((here, now));
        if now - since < STALL_WINDOW {
            return None;
        }
        let moved = from.distance(&here);
        self.stall_from = Some((here, now));
        if moved.is_finite() && moved >= STALL_PROGRESS {
            self.detour_angle = 0.0;
            return None;
        }
        // 30°, -30°, 60°, -60°, 90°, -90°, then start over.
        let next = match self.detour_angle {
            a if a <= 0.0 => -a + DETOUR_STEP,
            a => -a,
        };
        Some(if next.abs() > 90.0 { DETOUR_STEP } else { next })
    }

    fn complete(&mut self, step: &Step, now: f64) -> Result<bool, PhysicsError> {
        let elapsed = now - self.step_started;
        Ok(match step {
            Step::Stand { seconds } | Step::Walk { seconds } | Step::Run { seconds } => {
                elapsed >= *seconds
            }
            Step::Face { heading } => {
                self.phase == Phase::Moving
                    && delta_heading(self.driver.heading(), *heading).abs() <= HEADING_TOLERANCE
            }
            Step::FaceTarget { .. } => {
                self.phase == Phase::Moving
                    && delta_heading(self.driver.heading(), self.want_heading).abs()
                        <= HEADING_TOLERANCE
            }
            Step::Jump { .. } => {
                // Done when the body is back on the ground after the takeoff.
                self.phase == Phase::Airborne
                    && self.driver.sim.obj.on_walkable()
                    && self.driver.sim.airborne_since.is_none()
            }
            Step::RunTo {
                target,
                radius,
                finish_on_teleport,
            } => {
                if *finish_on_teleport && self.teleported {
                    true
                } else {
                    let d = self.driver.position().distance(target);
                    (d.is_finite() && d <= *radius) || elapsed >= APPROACH_TIMEOUT
                }
            }
        })
    }

    fn exit(&mut self, step: &Step, out: &mut Vec<Outgoing>) -> Result<(), PhysicsError> {
        // Every moving step ends with the keys released — a state edge of its own.
        if matches!(
            step,
            Step::Walk { .. }
                | Step::Run { .. }
                | Step::RunTo { .. }
                | Step::Face { .. }
                | Step::FaceTarget { .. }
        ) {
            out.extend(self.driver.set_raw_state(standing())?);
        }
        Ok(())
    }
}

fn label(step: &Step) -> String {
    match step {
        Step::Stand { seconds } => format!("stand {seconds:.1}s"),
        Step::Face { heading } => format!("face {heading:.0}deg"),
        Step::FaceTarget { .. } => "face the target".to_string(),
        Step::Walk { seconds } => format!("walk {seconds:.1}s"),
        Step::Run { seconds } => format!("run {seconds:.1}s"),
        Step::Jump { running: true, .. } => "running jump".to_string(),
        Step::Jump { .. } => "standing jump".to_string(),
        Step::RunTo { .. } => "run to portal".to_string(),
    }
}

/// The shortest signed turn from `from` to `to`, in compass degrees: positive is
/// clockwise (`frame.md` §3.5's headings increase clockwise, so a positive delta is a
/// `TurnRight`).
pub fn delta_heading(from: f32, to: f32) -> f32 {
    let mut d = (to - from) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    }
    if d < -180.0 {
        d += 360.0;
    }
    d
}

/// `base` with the turn slot pressed in the direction `delta` calls for. §3.4 maps
/// `TurnLeft` onto `TurnRight` with a negated speed; the wire carries the key that
/// was actually pressed.
fn turning(delta: f32, base: RawMotionState) -> RawMotionState {
    RawMotionState {
        turn_command: if delta >= 0.0 {
            command::TURN_RIGHT
        } else {
            command::TURN_LEFT
        },
        ..base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movement::MoveDriver;
    use ac_physics::sim::Sim;
    use ac_types::frame::{Frame, Quat};
    use ac_types::position::Position;
    use ac_types::LandcellId;
    use glam::Vec3;

    fn runner(steps: Vec<Step>) -> Runner {
        let p = Position::new(
            LandcellId(0xA9B4_0019),
            Frame::new(Vec3::new(90.0, 90.0, 94.005), Quat::IDENTITY).expect("unit quat"),
        );
        Runner::new(MoveDriver::new(Sim::new(p, 100.0), [0; 9]), steps)
    }

    /// Run the script to completion (or the frame budget) at 60 fps.
    fn play(r: &mut Runner, max_seconds: f64) -> Vec<Outgoing> {
        let mut all = Vec::new();
        let mut t = 100.0;
        while !r.finished() && t < 100.0 + max_seconds {
            t += 1.0 / 60.0;
            all.extend(r.frame(t).unwrap());
        }
        all
    }

    #[test]
    fn deltas_take_the_short_way_round() {
        assert_eq!(delta_heading(350.0, 10.0), 20.0);
        assert_eq!(delta_heading(10.0, 350.0), -20.0);
        assert_eq!(delta_heading(0.0, 180.0), 180.0);
    }

    #[test]
    fn a_walk_step_moves_at_the_noncombat_walk_rate() {
        // `animation.md` §3.7: NonCombat walks at 2.6017 m/s — the rate `phys-track`
        // measured, not `movement.md` §3.5's 3.12 constant.
        let mut r = runner(vec![Step::Walk { seconds: 4.0 }]);
        play(&mut r, 6.0);
        let (label, metres, secs) = r.report.legs[0].clone();
        assert_eq!(label, "walk 4.0s");
        let speed = metres / secs as f32;
        assert!(
            (speed - 2.6017).abs() < 0.15,
            "walked {metres:.2} m in {secs:.2} s = {speed:.3} m/s"
        );
    }

    #[test]
    fn a_run_step_moves_at_four_times_the_run_rate() {
        let mut r = runner(vec![Step::Run { seconds: 4.0 }]);
        play(&mut r, 6.0);
        let (_, metres, secs) = r.report.legs[0].clone();
        let speed = metres / secs as f32;
        assert!(
            (speed - 4.0).abs() < 0.2,
            "ran {metres:.2} m in {secs:.2} s = {speed:.3} m/s (run_rate 1.0)"
        );
    }

    #[test]
    fn facing_turns_the_short_way_and_stops_inside_the_tolerance() {
        let mut r = runner(vec![Step::Face { heading: 90.0 }]);
        play(&mut r, 10.0);
        assert!(r.finished(), "the turn must terminate");
        assert!(
            delta_heading(r.driver.heading(), 90.0).abs() <= HEADING_TOLERANCE,
            "ended at {:.2} deg",
            r.driver.heading()
        );
    }

    #[test]
    fn every_step_edge_is_a_move_to_state_and_the_run_reports_positions() {
        let mut r = runner(vec![
            Step::Stand { seconds: 1.0 },
            Step::Walk { seconds: 2.0 },
            Step::Run { seconds: 2.0 },
        ]);
        play(&mut r, 10.0);
        // Three presses + two releases (Stand has no release of its own).
        assert_eq!(r.report.move_to_states, 5);
        // ~5 s of motion at 1 Hz.
        assert!(
            (4..=7).contains(&r.report.autonomous_positions),
            "{} position events",
            r.report.autonomous_positions
        );
    }

    #[test]
    fn a_standing_jump_takes_off_at_the_specs_floor_and_the_step_waits_for_it() {
        // Without a landscape nothing can land, so the step cannot complete — which
        // is exactly the "unsimulated interval" `ac-physics` refuses to fake. The
        // JumpPack still goes out, carrying √(19.6·0.35).
        let mut r = runner(vec![Step::Jump {
            extent: 1.0,
            charge_seconds: 0.3,
            running: false,
        }]);
        let sent = play(&mut r, 3.0);
        assert!(!r.finished(), "no ground to land on: the step stays open");
        let jump = sent.iter().find(|o| o.what == "Jump").expect("a JumpPack");
        match &jump.payload {
            ac_proto::outbound::ActionPayload::Jump(j) => {
                assert!((j.velocity[2] - (19.6f32 * 0.35).sqrt()).abs() < 1e-4);
                assert_eq!(j.extent, 1.0);
            }
            other => panic!("expected a Jump, got {other:?}"),
        }
    }
}

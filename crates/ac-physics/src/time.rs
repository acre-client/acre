//! The physics clock and the fixed timestep. Implemented from
//! `specs/physics/frame.md` §3.4.
//!
//! **The naming trap, up front (§4): the fixed step is `MAX_QUANTUM` = 0.2 s, not
//! `MIN_QUANTUM` = 1/30 s.** MIN gates the *sweep* (physics runs at most 30 Hz) and is
//! the drop threshold for the chunking remainder; MAX is the chunk size. Stepping at
//! 1/30 chunks diverges from retail integration for any delta over 0.2 s.
//!
//! ACE deliberately deviates here (`PhysicsGlobals.MaxQuantum = 0.1f`, with retail's
//! `0.2f` commented out as "buggy with MoveToManager turning"). The binary is the
//! authority (frame.md §4): this client chunks at 0.2 s.

/// `MIN_FRAMERATE` — 1/this is [`MAX_QUANTUM`].
pub const MIN_FRAMERATE: f64 = 5.0;
/// `MAX_FRAMERATE` — 1/this is [`MIN_QUANTUM`].
pub const MAX_FRAMERATE: f64 = 30.0;
/// The physics sweep gate **and** the chunking remainder drop threshold: 1/30 s.
pub const MIN_QUANTUM: f64 = 1.0 / MAX_FRAMERATE;
/// **The fixed integration step**: 1/5 s.
pub const MAX_QUANTUM: f64 = 1.0 / MIN_FRAMERATE;
/// A gap larger than this is discarded, not fast-forwarded.
pub const HUGE_QUANTUM: f64 = 2.0;
/// `F_EPSILON` widened to the double the timestep arithmetic uses.
pub const F_EPSILON: f64 = ac_types::frame::F_EPSILON as f64;
/// `MAX_PHYSICS_DISTANCE` — objects farther than this from the player deactivate.
pub const MAX_PHYSICS_DISTANCE: f32 = 96.0;
/// The deadband inside which a server time-sync does nothing (`Timer::set_time`).
pub const TIME_SYNC_DEADBAND: f64 = 1e-9;

/// `Timer` (§3.4): `cur_time` = a monotone QPC elapsed-seconds reading plus an offset
/// that only server time-sync moves, **forward only**. Latched once per main-loop
/// iteration; never runs backwards.
#[derive(Debug, Clone, Copy, Default)]
pub struct Timer {
    local_time: f64,
    offset: f64,
    cur_time: f64,
}

impl Timer {
    pub fn new() -> Timer {
        Timer::default()
    }

    /// `Timer::update_time` — latch the frame's clock from the raw monotone counter.
    /// A non-increasing raw read leaves both times untouched, exactly as retail does.
    pub fn update_time(&mut self, raw_seconds: f64) {
        if raw_seconds <= self.local_time {
            return;
        }
        self.local_time = raw_seconds;
        self.cur_time = self.local_time + self.offset;
    }

    /// `Timer::set_time(t)` — the server time-sync path
    /// (`ClientNet::HandleTimeSynch`). Acts only when the server time is **ahead**
    /// of `cur_time` by more than the 1e-9 deadband; then re-bases the offset so
    /// `cur_time` jumps to `t`.
    ///
    /// Not modelled: the transient-overshoot pull-back branch, which frame.md §5
    /// leaves DERIVED and un-witnessed. Forward-only is the load-bearing claim and
    /// is what this implements.
    pub fn set_time(&mut self, server_time: f64) {
        if server_time <= self.cur_time + TIME_SYNC_DEADBAND {
            return;
        }
        self.offset = server_time - self.local_time;
        self.cur_time = server_time;
    }

    pub fn cur_time(&self) -> f64 {
        self.cur_time
    }

    /// `Timer::compute_time` (§3.4): the UNLATCHED read — the raw monotone counter now,
    /// `raw_seconds`, plus the offset, without touching the frame's latch.
    pub fn compute_time(&self, raw_seconds: f64) -> f64 {
        raw_seconds + self.offset
    }

    pub fn local_time(&self) -> f64 {
        self.local_time
    }
}

/// `CPhysics::UseTime` (§3.4): the per-frame physics sweep, gated at 30 Hz.
#[derive(Debug, Clone, Copy)]
pub struct Sweep {
    last_update: f64,
}

impl Sweep {
    pub fn new(start_time: f64) -> Sweep {
        Sweep {
            last_update: start_time,
        }
    }

    /// Call once per rendered frame with the latched `cur_time`. `Some(delta)` means
    /// a sweep runs now (and `last_update` has advanced); `None` means this frame is
    /// too soon and the elapsed time **accumulates** for a later frame.
    ///
    /// A negative delta (the clock was re-based) re-syncs and runs nothing.
    pub fn begin(&mut self, cur_time: f64) -> Option<f64> {
        let delta = cur_time - self.last_update;
        if delta < 0.0 {
            self.last_update = cur_time;
            return None;
        }
        if delta < MIN_QUANTUM {
            return None;
        }
        self.last_update = cur_time;
        Some(delta)
    }

    /// **Item PH2** — what [`Self::begin`] will answer at `cur_time`, without
    /// advancing: the one sweep's decision (`physics/frame.md` §3.4, `delta ≥
    /// MIN_QUANTUM`), read by the callers that walk the object table before the
    /// player's own step latches it. A clock re-base (`delta < 0`) is no sweep.
    pub fn would_begin(&self, cur_time: f64) -> bool {
        // A re-based clock (`delta < 0`) is no sweep either; `MIN_QUANTUM > 0`
        // makes the one compare carry both arms.
        cur_time - self.last_update >= MIN_QUANTUM
    }

    /// The same gate read with the time-sync deadband (1 ns): a clock stepped
    /// in exact thirtieths of a second passes every tick as one quantum
    /// instead of skipping the ticks an ulp short and doubling the next. Used
    /// by the tracked creatures' step (item CO5d); a rendered frame is never
    /// within a nanosecond of `MIN_QUANTUM`, so in play it is the strict gate.
    pub fn begin_tolerant(&mut self, cur_time: f64) -> Option<f64> {
        let delta = cur_time - self.last_update;
        if delta < 0.0 {
            self.last_update = cur_time;
            return None;
        }
        if delta + TIME_SYNC_DEADBAND < MIN_QUANTUM {
            return None;
        }
        self.last_update = cur_time;
        Some(delta)
    }

    pub fn last_update(&self) -> f64 {
        self.last_update
    }
}

/// What [`Stepper::plan`] decided for one object this sweep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// `delta ≤ F_EPSILON`: nothing simulated, and the object's clock **resyncs** —
    /// the sliver is absorbed, not carried (§4).
    Skipped,
    /// `delta > HUGE_QUANTUM`: a stall (loading screen, debugger). The object resyncs
    /// its clock and resumes from its current state; the gap is **not** fast-forwarded.
    Discarded,
    /// One or more quanta were produced.
    Stepped,
}

/// `CPhysicsObj::update_object`'s timestep half (§3.4): the object's own clock and the
/// chunking of its elapsed time into fixed steps.
///
/// Kept separate from the object body so the loop the spec pins can be exercised on
/// its own — it is DERIVED (tick timing leaves no wire trace, frame.md §5), so the
/// pseudocode's invariants are all the evidence there is and they are unit-tested.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stepper {
    /// The object's simulated time. Advances **only by what was actually simulated**.
    pub update_time: f64,
    /// `PhysicsTimer::curr_time` — "physics now", the instant a step's body sees.
    pub phys_now: f64,
}

impl Stepper {
    pub fn new(start_time: f64) -> Stepper {
        Stepper {
            update_time: start_time,
            phys_now: start_time,
        }
    }

    /// Fill `quanta` with the steps to simulate, in order, and advance the object's
    /// clock by exactly their sum.
    ///
    /// The two skip paths differ and the difference is load-bearing (§4): the
    /// `F_EPSILON` path resyncs `update_time` (time lost), while a post-chunk
    /// remainder ≤ `MIN_QUANTUM` is **carried** — `update_time` lags `cur_time` by it
    /// and it is added to the next sweep's delta.
    pub fn plan(&mut self, cur_time: f64, quanta: &mut Vec<f64>) -> StepOutcome {
        quanta.clear();
        let mut delta = cur_time - self.update_time;
        let mut phys_now = self.update_time;

        if delta <= F_EPSILON {
            self.update_time = cur_time;
            self.phys_now = cur_time;
            return StepOutcome::Skipped;
        }
        if delta > HUGE_QUANTUM {
            self.update_time = cur_time;
            self.phys_now = cur_time;
            return StepOutcome::Discarded;
        }

        let mut tail = true;
        if delta > MAX_QUANTUM {
            loop {
                phys_now += MAX_QUANTUM;
                quanta.push(MAX_QUANTUM);
                delta -= MAX_QUANTUM;
                if delta <= MAX_QUANTUM {
                    break;
                }
            }
            if delta <= MIN_QUANTUM {
                // Dropped and carried: not simulated, not consumed.
                tail = false;
            }
        }
        if tail {
            phys_now += delta;
            quanta.push(delta);
        }

        self.update_time = phys_now;
        self.phys_now = phys_now;
        StepOutcome::Stepped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixed_step_is_max_quantum_not_min_quantum() {
        // The trap of §4, asserted as a value: chunks are 0.2 s.
        let mut s = Stepper::new(0.0);
        let mut q = Vec::new();
        assert_eq!(s.plan(0.65, &mut q), StepOutcome::Stepped);
        assert_eq!(q.len(), 4);
        assert!(q[..3].iter().all(|&x| x == MAX_QUANTUM), "{q:?}");
        assert!((q[3] - 0.05).abs() < 1e-12, "{q:?}");
    }

    #[test]
    fn one_short_frame_is_one_partial_step() {
        let mut s = Stepper::new(10.0);
        let mut q = Vec::new();
        assert_eq!(s.plan(10.1, &mut q), StepOutcome::Stepped);
        assert_eq!(q.len(), 1);
        assert!((q[0] - 0.1).abs() < 1e-12);
        assert!((s.update_time - 10.1).abs() < 1e-12);
    }

    #[test]
    fn a_remainder_under_min_quantum_is_dropped_and_carried() {
        // 0.21 s: one full chunk, then 0.01 s ≤ 1/30 which is neither simulated nor
        // consumed — update_time must lag cur_time by exactly that remainder.
        let mut s = Stepper::new(0.0);
        let mut q = Vec::new();
        assert_eq!(s.plan(0.21, &mut q), StepOutcome::Stepped);
        assert_eq!(q, vec![MAX_QUANTUM]);
        assert!((s.update_time - 0.2).abs() < 1e-12);
        // The carried 0.01 s shows up in the next sweep's delta.
        assert_eq!(s.plan(0.30, &mut q), StepOutcome::Stepped);
        assert!((q[0] - 0.1).abs() < 1e-12, "{q:?}");
    }

    #[test]
    fn a_sliver_is_absorbed_not_carried() {
        let mut s = Stepper::new(0.0);
        let mut q = Vec::new();
        assert_eq!(s.plan(0.0001, &mut q), StepOutcome::Skipped);
        assert!(q.is_empty());
        assert_eq!(
            s.update_time, 0.0001,
            "the F_EPSILON path resyncs the clock"
        );
    }

    #[test]
    fn a_gap_over_two_seconds_is_discarded_whole() {
        let mut s = Stepper::new(0.0);
        let mut q = Vec::new();
        assert_eq!(s.plan(2.5, &mut q), StepOutcome::Discarded);
        assert!(q.is_empty());
        assert_eq!(s.update_time, 2.5);
    }

    #[test]
    fn chunk_invariants_hold_across_the_whole_delta_range() {
        // frame.md §6 [B] as a transcription check: every quantum is either exactly
        // MAX_QUANTUM or a tail in (MIN_QUANTUM, MAX_QUANTUM]; the simulated total
        // never exceeds the delta and never lags it by more than MIN_QUANTUM.
        let mut q = Vec::new();
        for i in 0..20_000u32 {
            let delta = 1e-5 + (i as f64) * 1e-4; // 1e-5 … ~2.0 s
            let mut s = Stepper::new(0.0);
            let outcome = s.plan(delta, &mut q);
            if outcome != StepOutcome::Stepped {
                continue;
            }
            let total: f64 = q.iter().sum();
            for (i, &x) in q.iter().enumerate() {
                if i + 1 < q.len() {
                    assert_eq!(x, MAX_QUANTUM, "delta {delta}: interior chunk {x}");
                } else {
                    assert!(
                        x > MIN_QUANTUM - 1e-12 || q.len() == 1,
                        "delta {delta}: tail {x}"
                    );
                    assert!(x <= MAX_QUANTUM + 1e-12, "delta {delta}: tail {x}");
                }
            }
            assert!(total <= delta + 1e-12, "delta {delta} simulated {total}");
            assert!(
                delta - total <= MIN_QUANTUM + 1e-12,
                "delta {delta} lost {}",
                delta - total
            );
            assert!((s.update_time - total).abs() < 1e-12);
        }
    }

    #[test]
    fn the_sweep_gate_is_thirty_hertz() {
        let mut sw = Sweep::new(0.0);
        assert_eq!(sw.begin(0.02), None, "under 1/30 s: no physics this frame");
        // The elapsed time accumulates — last_update did not move.
        assert!(sw.begin(0.034).is_some());
        assert!((sw.last_update() - 0.034).abs() < 1e-12);
    }

    #[test]
    fn a_rebased_clock_resyncs_the_sweep_without_running_it() {
        let mut sw = Sweep::new(100.0);
        assert_eq!(sw.begin(50.0), None);
        assert_eq!(sw.last_update(), 50.0);
    }

    #[test]
    fn the_clock_never_runs_backwards() {
        let mut t = Timer::new();
        t.update_time(5.0);
        assert_eq!(t.cur_time(), 5.0);
        t.update_time(4.0); // a non-increasing raw read changes nothing
        assert_eq!(t.cur_time(), 5.0);
        t.set_time(4.0); // a server time behind us is ignored
        assert_eq!(t.cur_time(), 5.0);
        t.set_time(5.0 + 1e-12); // inside the deadband
        assert_eq!(t.cur_time(), 5.0);
        t.set_time(9.0); // ahead: jump forward
        assert_eq!(t.cur_time(), 9.0);
        t.update_time(6.0); // the offset persists
        assert_eq!(t.cur_time(), 10.0);
    }
}

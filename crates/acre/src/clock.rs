//! The process clock — `physics/frame.md` §3.4: `Timer::cur_time` is a PROCESS
//! global, latched once per main-loop iteration (`Client::UseTime` →
//! `Timer::update_time`) and moved only by `Timer::set_time`, whose one caller is
//! `ClientNet::HandleTimeSynch` (`render/sky.md` §3.8) — which handles every
//! datagram, from the connect on, whatever screen is up.
//!
//! So there is ONE [`ProcessClock`]: made where the session starts, latched and
//! fed every TimeSync by whichever loop is stepping the session — the pre-world
//! front end, or the unattended entry — and handed to the world's `App`, which
//! keeps latching and feeding the same clock. Item WL5c measured what two clocks
//! did: a fresh one at world entry ran the first seconds on local time (the
//! wrong time of day) and the first TimeSync's ~3×10⁸ s jump went into one
//! physics sweep, whose `CPhysics::UpdateTexVelocity` (`render/sky.md` §3.6.2)
//! took all of it — the cloud dish's texture offset at ±3.9×10⁶ units.

use ac_physics::sim::Sim;
use ac_physics::time::{Sweep, Timer};
use std::time::Instant;

/// `Timer`, with the monotone counter's base it is latched from, and the one
/// other process global a world's time runs on.
///
/// **Item WL5d — it survives Exit to Character.** `Frontend::leave_world` takes
/// it back from the App ([`ProcessClock::carried`]) and the next world entry gets
/// it again, so one clock lives from the first datagram to process exit and
/// `cur_time` never runs backwards (§3.4).
#[derive(Debug, Clone)]
pub struct ProcessClock {
    /// The counter's base: `local_time` is seconds since this.
    pub t0: Instant,
    pub timer: Timer,
    /// `CPhysics::last_update` — `physics/frame.md` §3.4: its two writers are the
    /// sweep's store and the re-base arm, and *"the field is referenced nowhere
    /// else in either image (closed census … all inside `UseTime`)"*. Nothing
    /// resets it when a world is left, so the first sweep of the next world is
    /// measured from the last sweep of the one before. 0.0 until a world has run
    /// (the value this client's first `Sim` has always started from).
    pub physics_last_update: f64,
    /// The world atmosphere's process state (`render/sky.md` §3.12,
    /// `render/lighting.md` §3.10, item WL5f): what the App's
    /// `AtmosphereClock` held, after the relogin's reset — handed to the next
    /// world, so it draws the left world's last light tick until its own.
    pub atmosphere: crate::atmosphere::AtmosphereClock,
    /// The region's calendar, for `GameTime::UseTime` at character selection
    /// (§3.12 (d)) — the front end holds no DATs. `None` before a first world.
    pub game_time: Option<ac_dat::region::GameTime>,
    /// **Item FX6 (LO4)** — the input manager's `m_ttLastInputEvent`
    /// (`net/messages-outbound.md` §3.22.5.1, A·R423): a PROCESS global, 0 from its ctor
    /// (built at `Device::Init`), set to `Timer::cur_time` by every `FireInputEvent` and by
    /// `GetInput`'s mouse move, on every screen. The App's idle arm reads it, so a world
    /// entry measures from the last input before it, never from a per-world 0.
    pub last_input_event: f64,
}

impl Default for ProcessClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessClock {
    pub fn new() -> Self {
        Self {
            t0: Instant::now(),
            timer: Timer::new(),
            physics_last_update: 0.0,
            atmosphere: Default::default(),
            game_time: None,
            last_input_event: 0.0,
        }
    }

    /// `m_ttLastInputEvent = Timer::cur_time` — an input event (§3.22.5.1's writers).
    pub fn stamp_input(&mut self) {
        self.last_input_event = self.timer.cur_time();
    }

    /// The process clock as a world leaves it (`Frontend::leave_world`): the
    /// App's counter base and `Timer`, its physics sweep's `last_update`, and
    /// its atmosphere after `SmartBox::Reset(1)`'s share of it
    /// ([`crate::atmosphere::AtmosphereClock::reset_for_relogin`]).
    pub fn carried(
        t0: Instant,
        timer: Timer,
        sweep: &Sweep,
        mut atmosphere: crate::atmosphere::AtmosphereClock,
        game_time: Option<ac_dat::region::GameTime>,
        last_input_event: f64,
    ) -> Self {
        atmosphere.reset_for_relogin();
        Self {
            t0,
            timer,
            physics_last_update: sweep.last_update(),
            atmosphere,
            game_time,
            last_input_event,
        }
    }

    /// `CPhysics::UseTime`'s gate on the process's `last_update`
    /// (`physics/frame.md` §3.4): the sweep KEEPS RUNNING while no world is
    /// loaded (A·R149), so the next world's first sweep is one ordinary
    /// interval. `Some(delta)` when it ran.
    pub fn sweep(&mut self) -> Option<f64> {
        let mut s = Sweep::new(self.physics_last_update);
        let d = s.begin(self.timer.cur_time());
        self.physics_last_update = s.last_update();
        d
    }

    /// One main-loop pass with no world loaded, after [`Self::latch`]: the
    /// sweep, then the atmosphere's idle tick (`render/sky.md` §3.12). `held`:
    /// whether a front-end viewport holds a live mesh of a GfxObj (item TEXV1).
    pub fn idle_tick(&mut self, held: &dyn Fn(ac_types::DataId) -> bool) {
        let d = self.sweep();
        let now = self.timer.cur_time();
        self.atmosphere
            .tick_idle(self.game_time.as_ref(), now, d, held);
    }

    /// A new world's physics sweep continues `CPhysics::last_update` (§3.4) —
    /// the sweep only; the player object's own clock is the `Sim`'s.
    pub fn seed_sweep(&self, sim: &mut Sim) {
        sim.sweep = Sweep::new(self.physics_last_update);
    }

    /// `Timer::compute_time` — the unlatched read of the same clock (`physics/frame.md` §3.4).
    pub fn compute_time(&self) -> f64 {
        self.timer.compute_time(self.t0.elapsed().as_secs_f64())
    }

    /// `Timer::update_time` on the monotone counter — once per loop iteration.
    pub fn latch(&mut self) {
        self.timer.update_time(self.t0.elapsed().as_secs_f64());
    }

    /// `ClientNet::HandleTimeSynch` → `Timer::set_time` for every TimeSync one
    /// stepped datagram carried (forward only; `set_time`'s own rule).
    pub fn on_step(&mut self, step: &crate::Step) {
        for e in &step.events {
            if let crate::Event::TimeSync { time } = e {
                self.timer.set_time(*time);
            }
        }
    }
}

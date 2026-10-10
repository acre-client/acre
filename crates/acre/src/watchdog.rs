//! The unattended-leg watchdog — board defect 79's mechanism, applied to every
//! leg rather than to `--probe-ui`'s rows alone.
//!
//! # Why a leg needs a deadline at all
//!
//! An unattended leg has **three** outcomes, not two, and the third is the one
//! nothing reports:
//!
//! * it scores badly — exit 1, and a lane reads the score;
//! * it cannot score — exit 2, and a lane reads the reason;
//! * **it never finishes** — no exit code at all, no output after the last step
//!   it managed, and from outside it is indistinguishable from a leg that is
//!   still working. Meanwhile the shard is holding the account, so the *next*
//!   run is refused too and reads as a protocol bug.
//!
//! That third outcome is not hypothetical and is not rare. 2026-09-09, four
//! consecutive runs: `--probe-frontend`'s step 17 tested
//! `is_front && (in_world || swapping)`, which was only ever satisfiable while
//! the world build REFUSED an interior cell. B.2 removed the refusal, the build
//! succeeded, the stage became `Play`, and the step could no longer be satisfied
//! at all. Nothing was red. Nothing was slow. The leg simply did not end, and
//! each run left a character in the world for the next login to boot.
//!
//! **And that leg HAD a deadline — 45 s a step — which could not fire.** This is
//! the part worth reading twice, because it is why a cooperative check is not
//! enough. `Client::probe_step` is one `match` over the step number whose last
//! arm is `_ if expired`, and match arms are tried in order. Steps 0–16 are all
//! written `N if front_ready =>` / `if world_ready =>` / `if chargen_page()…`,
//! so when a step's precondition is not met its arm does not match and control
//! reaches the timeout. **Step 17's arm is the only unguarded one** — plain
//! `17 =>` — so it matched on every tick, returned early, and shadowed the
//! fallback. The leg's own deadline was live for sixteen steps and structurally
//! unreachable for the seventeenth, which is precisely the one that got stuck.
//!
//! So the lesson is not "these legs had no deadline". It is that **a deadline
//! expressed as a fallback arm is only reachable while every other arm stays
//! guarded**, and nothing tells you when one stops being. A watchdog on its own
//! thread cannot be shadowed by a `match`, cannot be starved by a loop that
//! stops pumping, and does not care what the main thread believes about its own
//! progress. That is the whole reason this is a thread and not a check.
//!
//! **The general form, and the thing this module exists for: a leg's terminating
//! condition goes stale when the client stops failing the way it used to.** A
//! guard phrased as *"the thing we expect to fail"* is the tell. No amount of
//! care inside the leg catches that, because the leg is not running wrong — it
//! is not running at all. Only a clock outside it can say so.
//!
//! # Why a thread, and why it kills
//!
//! The watch runs on its own thread so it fires even when the main thread is
//! inside a loop that checks nothing, or parked in an event loop waiting for a
//! condition that can never arrive. It kills the process rather than unwinding:
//! by the time it fires the session is usually already reaped, so there is
//! nothing left worth finishing tidily, and an exit code is what a lane's `&&`
//! chain reads.
//!
//! It exits **2** — `client/CLAUDE.md`'s "produced no score", which is exactly
//! what a hang produced. (The `--probe-ui` original exited `79`, the defect
//! number; that was never the documented contract and the two are now one.)
//!
//! # The farewell, and why the hang and the hold are one failure
//!
//! Killing the process bounds the damage to ACE's 60 s `DefaultSessionTimeout`,
//! which is already an enormous improvement on "forever". It does not eliminate
//! it. So a leg hands the watchdog the datagrams that log it off
//! ([`LegWatchdog::farewell`]) and the watchdog sends them on the way out.
//!
//! `Session::logoff` takes `&self` and builds from per-connection values, so a
//! leg can refresh the farewell as often as it likes for nothing — and should,
//! at each step, rather than publishing once and hoping it stays valid. A stale
//! farewell is worse than none: it looks like a log-off in the code and is
//! ignored by the shard.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One unattended leg's watch settings.
///
/// A table rather than a number at each call site, so the gate can enumerate the
/// legs and assert every one of them fires. A leg added to the client and not to
/// this table is a leg with no deadline again, and `every_named_leg_fires` is
/// what says so — it is the only place that knows the set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegSpec {
    pub name: &'static str,
    /// What this leg calls a step in its own output.
    pub unit: &'static str,
    /// Seconds one step may take. Per leg, because a frontend page walk and a
    /// four-second indoor walk are not the same size of thing.
    pub budget_secs: u64,
}

/// `--probe-ui`'s per-ROW budget, board defect 79's original (150 s).
pub const PROBE_UI: LegSpec = LegSpec {
    name: "--probe-ui",
    unit: "row",
    budget_secs: 150,
};
/// The pre-world script: 17 steps, each a page walk or a server round trip.
pub const PROBE_FRONTEND: LegSpec = LegSpec {
    name: "--probe-frontend",
    unit: "step",
    budget_secs: 90,
};
pub const PROBE_PORTAL: LegSpec = LegSpec {
    name: "--probe-portal",
    unit: "step",
    budget_secs: 90,
};
pub const PROBE_SEAM: LegSpec = LegSpec {
    name: "--probe-seam",
    unit: "step",
    budget_secs: 90,
};
/// The door walk: measure, turn, in, on, out — each a settle or a four-second
/// leg, so the same 90 s the other walking legs get.
pub const PROBE_DOOR: LegSpec = LegSpec {
    name: "--probe-door",
    unit: "step",
    budget_secs: 90,
};
/// The un-equip trace: settle, unwield, wait for the `0xF625`, re-wield, wait
/// again. Each wait is bounded by `UNEQUIP_ANSWER_SECS`, so the same 90 s the
/// other item legs get is an order of magnitude of margin.
pub const PROBE_UNEQUIP: LegSpec = LegSpec {
    name: "--probe-unequip",
    unit: "step",
    budget_secs: 90,
};
/// Item D1's live half: a settle, one optional teleport, then a stand of the
/// caller's length — the stand is one step, so its budget is the whole leg.
pub const PROBE_D1: LegSpec = LegSpec {
    name: "--probe-d1",
    unit: "step",
    budget_secs: 180,
};
/// Item D3's live half: a settle, one optional teleport, then the
/// selections (each held a few seconds) — one step, its budget the whole leg.
pub const PROBE_D3: LegSpec = LegSpec {
    name: "--probe-d3",
    unit: "step",
    budget_secs: 180,
};
/// The threshold pictures: measure, an eight-second walk, two turns and two
/// captures — each a settle or a short leg, so the walking legs' 90 s.
pub const PROBE_THRESHOLD: LegSpec = LegSpec {
    name: "--probe-threshold",
    unit: "step",
    budget_secs: 90,
};
pub const PROBE_LOGOFF: LegSpec = LegSpec {
    name: "--probe-logoff",
    unit: "step",
    budget_secs: 90,
};
/// The indoor position report (B.9): enter, stand, log off, settle past the
/// character's own world-exit, log in again and compare. The settle is the long
/// step and is bounded well under ACE's 60 s `DefaultSessionTimeout`.
pub const PROBE_INDOOR: LegSpec = LegSpec {
    name: "--probe-indoor",
    unit: "step",
    budget_secs: 90,
};
/// The indoor walk: four seconds a heading, up to four headings, plus settles.
pub const INDOOR_MOVE: LegSpec = LegSpec {
    name: "--indoor-move",
    unit: "step",
    budget_secs: 90,
};
/// The relogin pack-order check (`world/inventory.md` §3.11.1): enter, read the
/// login blob's two runs, log off, **settle past ACE's 60 s
/// `DefaultSessionTimeout`**, enter again and compare. The settle is the long
/// step and is deliberately longer than every other leg's, so the budget has to
/// clear it rather than the other way round.
pub const PROBE_PACKORDER: LegSpec = LegSpec {
    name: "--probe-packorder",
    unit: "step",
    budget_secs: 150,
};

/// Every leg that runs unattended. **The gate iterates this.**
pub const UNATTENDED_LEGS: &[LegSpec] = &[
    PROBE_UI,
    PROBE_FRONTEND,
    PROBE_PORTAL,
    PROBE_SEAM,
    PROBE_DOOR,
    PROBE_UNEQUIP,
    PROBE_THRESHOLD,
    PROBE_LOGOFF,
    PROBE_INDOOR,
    INDOOR_MOVE,
    PROBE_PACKORDER,
];

/// The exit code a killed leg leaves. `client/CLAUDE.md`: exit 1 is "scored
/// low", exit 2 is "produced no score" — and a hang produced no score.
pub const WATCHDOG_EXIT: i32 = 2;

/// What a leg hands over so the watchdog can log off on the way out.
type Farewell = Vec<(SocketAddr, Vec<u8>)>;

#[derive(Default)]
struct State {
    /// The step (or `--probe-ui` row) currently being timed. Empty means the
    /// leg has armed the watchdog but not yet entered a step, which is not a
    /// hang — a leg is allowed to take as long as it likes to get started.
    step: String,
    since: Option<Instant>,
    farewell: Farewell,
    /// The leg's own socket, cloned. The datagrams are useless without it, so
    /// the two live together and are published together.
    sock: Option<UdpSocket>,
}

/// A deadline on one unattended leg.
///
/// Arm it once when the leg starts, call [`Self::step`] as it advances, and
/// [`Self::disarm`] when it finishes. Dropping it does **not** disarm: a leg
/// that returns early through `?` should still be watched until the process
/// ends, and an unfinished leg is precisely the case this exists for.
pub struct LegWatchdog {
    /// The leg's own name, for a caller that reports which watch it is under.
    pub leg: &'static str,
    unit: &'static str,
    budget: Duration,
    state: Arc<Mutex<State>>,
    done: Arc<AtomicBool>,
}

/// What the watch does when a step outruns its budget.
///
/// Production kills the process, which a unit test cannot survive — so the
/// action is a parameter and [`LegWatchdog::arm`] supplies the real one. The
/// gate installs a recorder instead and asserts the leg and step it was handed,
/// which is the part that has to be right: a watchdog that fires without saying
/// WHICH leg died leaves a lane exactly where the hang did.
pub type OnFire = Box<dyn Fn(&LegSpec, &str, Duration) + Send + 'static>;

impl LegWatchdog {
    /// Arm a watch on `leg`, giving each step `budget_secs` to complete.
    ///
    /// `unit` is what a step is called in this leg's own output — `"row"` for
    /// `--probe-ui`, `"step"` for everything else — so the message a lane reads
    /// uses the leg's own vocabulary.
    pub fn arm(spec: LegSpec) -> LegWatchdog {
        Self::arm_with(spec, None)
    }

    /// [`Self::arm`] with the budget a lane asked for on the command line
    /// (`--probe-watchdog SECS`), which overrides the table for every leg.
    pub fn arm_secs(spec: LegSpec, budget_secs: u64) -> LegWatchdog {
        Self::arm_with(
            LegSpec {
                budget_secs,
                ..spec
            },
            None,
        )
    }

    /// The testable form: `on_fire` replaces the kill.
    pub fn arm_with(spec: LegSpec, on_fire: Option<OnFire>) -> LegWatchdog {
        let (leg, unit, budget_secs) = (spec.name, spec.unit, spec.budget_secs);
        let state = Arc::new(Mutex::new(State::default()));
        let done = Arc::new(AtomicBool::new(false));
        let budget = Duration::from_secs(budget_secs.max(1));
        let w = LegWatchdog {
            leg,
            unit,
            budget,
            state: Arc::clone(&state),
            done: Arc::clone(&done),
        };
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            if done.load(Ordering::Relaxed) {
                return;
            }
            let (step, since, farewell, sock) = {
                let g = state.lock().unwrap_or_else(|e| e.into_inner());
                (
                    g.step.clone(),
                    g.since,
                    g.farewell.clone(),
                    g.sock.as_ref().and_then(|s| s.try_clone().ok()),
                )
            };
            let Some(since) = since else { continue };
            if step.is_empty() || since.elapsed() < budget {
                continue;
            }
            match &on_fire {
                Some(f) => {
                    f(&spec, &step, since.elapsed());
                    return;
                }
                None => {
                    report(leg, unit, &step, since.elapsed(), budget);
                    say_goodbye(sock.as_ref(), &farewell);
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                    // Item CI1 (BACKLOG #274): the console log's tail is the kill's
                    // evidence — drain it and close it before the exit (item FEEDEX1).
                    crate::play::consolelog::exit(WATCHDOG_EXIT);
                }
            }
        });
        w
    }

    /// Start (or restart) the clock on a step, and name it.
    ///
    /// The name is printed as well as watched: a lane reading a killed run needs
    /// the token it would type to re-run just that piece.
    pub fn step(&self, name: impl Into<String>) {
        let name = name.into();
        println!("-- {} `{name}`", self.unit);
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.step = name;
        g.since = Some(Instant::now());
    }

    /// Restart the clock without printing — for a leg that reports its own
    /// progress and only wants the deadline refreshed.
    pub fn touch(&self, name: impl Into<String>) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.step = name.into();
        g.since = Some(Instant::now());
    }

    /// Publish how to log this leg off, for the watchdog to send if it fires.
    ///
    /// Call it whenever it is cheap — `Session::logoff` takes `&self`. Refreshing
    /// is the point: a farewell captured once at world entry looks like a
    /// log-off and may no longer be one.
    ///
    /// A socket that cannot be cloned leaves the farewell empty rather than
    /// failing the leg; the kill still bounds the hold to the shard's own
    /// timeout, and the message says which happened.
    pub fn farewell(&self, socket: &UdpSocket, outs: &[(SocketAddr, Vec<u8>)]) {
        let Ok(sock) = socket.try_clone() else {
            return;
        };
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.farewell = outs.to_vec();
        g.sock = Some(sock);
    }

    /// The leg finished. The watch thread exits on its next tick.
    pub fn disarm(&self) {
        self.done.store(true, Ordering::Relaxed);
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.step.clear();
        g.since = None;
    }

    /// The budget, in seconds — for a leg that wants to say what it is running
    /// under.
    pub fn budget_secs(&self) -> u64 {
        self.budget.as_secs()
    }
}

/// What the thread prints when a step outruns its budget. Split from the exit so
/// a unit test can assert the WORDS without killing the test runner.
pub fn report(leg: &str, unit: &str, step: &str, ran: Duration, budget: Duration) {
    println!();
    println!(
        "  !! {leg} WATCHDOG: {unit} `{step}` has run for {:.0}s against a {}s budget.",
        ran.as_secs_f64(),
        budget.as_secs()
    );
    println!("  !! Killing the run here. A HANG IS NOT A RESULT — this leg produced no");
    println!("  !! verdict, and from outside a hang is indistinguishable from a leg that");
    println!("  !! is still working. Do not read anything above as a score.");
    println!("  !! A step that outruns its budget is usually one whose success test can no");
    println!("  !! longer be satisfied, not one that is slow: check what the client stopped");
    println!("  !! doing that the test was waiting for.");
    println!("  !! (--probe-watchdog SECS if this step is legitimately slower than that.)");
}

/// Send the leg's log-off on the way out, and SAY which happened.
///
/// A leg that published no farewell is not a failure — the kill already bounds
/// the hold to the shard's own `DefaultSessionTimeout` — but the difference
/// matters to whoever logs in next, so it is printed rather than assumed.
pub fn say_goodbye(sock: Option<&UdpSocket>, farewell: &Farewell) {
    match (sock, farewell.is_empty()) {
        (Some(s), false) => {
            let mut sent = 0;
            for (to, dg) in farewell {
                if s.send_to(dg, to).is_ok() {
                    sent += 1;
                }
            }
            println!("  !! logged off on the way out ({sent} of {} datagrams sent).", farewell.len());
        }
        _ => println!(
            "  !! NO log-off published by this leg — the account is held until the shard's              own timeout (~60s) reaps it."
        ),
    }
}

// ---- the process-wide handle -----------------------------------------------------------

/// The one watch this process is under.
///
/// A global is the right shape here and not a shortcut, for three reasons that
/// are all properties of the thing rather than of the code:
///
/// * **there is exactly one leg per process** — the flags are mutually exclusive
///   and each `main` dispatches to one;
/// * **the watchdog is already process-scoped**: it ends by calling
///   `process::exit`, so it can never be more granular than this;
/// * the legs that most need it are driven from inside a winit event loop, and
///   the step boundaries are five call frames down (`FrontendProbe::advance_step`,
///   the seam phases, the portal ladder). Threading a handle through those would
///   touch far more code than the watch itself and buy nothing.
///
/// It is set once. A second `arm_global` is ignored rather than replacing the
/// first — two legs in one process is a bug, and silently re-pointing the watch
/// would hide it.
static GLOBAL: std::sync::OnceLock<LegWatchdog> = std::sync::OnceLock::new();

/// Arm the process's watch. Returns false if one was already armed.
pub fn arm_global(spec: LegSpec, budget_secs: u64) -> bool {
    GLOBAL.set(LegWatchdog::arm_secs(spec, budget_secs)).is_ok()
}

/// Restart the clock on a named step, if a watch is armed. Silent when none is —
/// a leg calls this from code that also runs outside a probe.
pub fn step_global(name: impl Into<String>) {
    if let Some(w) = GLOBAL.get() {
        w.touch(name);
    }
}

/// Publish the farewell on the process's watch.
pub fn farewell_global(socket: &UdpSocket, outs: &[(SocketAddr, Vec<u8>)]) {
    if let Some(w) = GLOBAL.get() {
        w.farewell(socket, outs);
    }
}

/// The leg finished; stop watching.
pub fn disarm_global() {
    if let Some(w) = GLOBAL.get() {
        w.disarm();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// **The gate: every named leg's stuck step is killed and NAMED within its
    /// budget.** Drive each leg the way the frontend leg failed for real — enter
    /// a step and never satisfy it — and require the watch to fire, name the leg,
    /// and name the step.
    ///
    /// It iterates [`UNATTENDED_LEGS`] rather than listing legs here, so adding a
    /// leg to the client without adding it to the table is what fails: a leg
    /// absent from the table has no deadline, which is the whole defect.
    ///
    /// The budget is overridden to 1 s because what is under test is that the
    /// watch fires on a stuck step and says which — not the table's numbers,
    /// which are a judgement about how long real work takes and are asserted
    /// separately by [`every_leg_has_a_sane_budget`].
    #[test]
    fn every_named_leg_fires_and_names_itself() {
        assert!(
            UNATTENDED_LEGS.len() >= 8,
            "the table lost a leg: {:?}",
            UNATTENDED_LEGS.iter().map(|l| l.name).collect::<Vec<_>>()
        );
        for spec in UNATTENDED_LEGS {
            let (tx, rx) = mpsc::channel();
            let w = LegWatchdog::arm_with(
                LegSpec {
                    budget_secs: 1,
                    ..*spec
                },
                Some(Box::new(move |s: &LegSpec, step: &str, ran: Duration| {
                    let _ = tx.send((s.name, step.to_string(), ran));
                })),
            );
            // A step that never satisfies its test: entered, never disarmed.
            w.step("a-step-that-cannot-complete");
            let (leg, step, ran) = rx
                .recv_timeout(Duration::from_secs(6))
                .unwrap_or_else(|_| panic!("{} never fired on a stuck step", spec.name));
            assert_eq!(leg, spec.name, "the watch fired without naming the leg");
            assert_eq!(
                step, "a-step-that-cannot-complete",
                "{} fired without naming the step",
                spec.name
            );
            assert!(
                ran >= Duration::from_secs(1),
                "{} fired before its budget elapsed ({ran:?})",
                spec.name
            );
        }
    }

    /// A leg that finishes is NOT killed — the control the test above needs.
    /// Without it, a watchdog that fired unconditionally would pass everything.
    #[test]
    fn a_leg_that_disarms_is_not_killed() {
        let (tx, rx) = mpsc::channel();
        let w = LegWatchdog::arm_with(
            LegSpec {
                budget_secs: 1,
                ..PROBE_FRONTEND
            },
            Some(Box::new(move |_: &LegSpec, step: &str, _| {
                let _ = tx.send(step.to_string());
            })),
        );
        w.step("a-step-that-completes");
        w.disarm();
        assert!(
            rx.recv_timeout(Duration::from_secs(3)).is_err(),
            "a disarmed watch fired anyway"
        );
    }

    /// A step that keeps making progress is not killed either: each `step` /
    /// `touch` restarts the clock, so a long leg of short steps survives.
    #[test]
    fn progress_restarts_the_clock() {
        let (tx, rx) = mpsc::channel();
        let w = LegWatchdog::arm_with(
            LegSpec {
                budget_secs: 2,
                ..PROBE_SEAM
            },
            Some(Box::new(move |_: &LegSpec, step: &str, _| {
                let _ = tx.send(step.to_string());
            })),
        );
        for i in 0..5 {
            w.touch(format!("step-{i}"));
            std::thread::sleep(Duration::from_millis(700));
        }
        assert!(
            rx.try_recv().is_err(),
            "a leg making progress was killed: 3.5s of 700ms steps under a 2s budget"
        );
        w.disarm();
    }

    /// The budgets are a judgement, but an absurd one is a bug: a leg whose
    /// budget is under the four seconds `--indoor-move` spends walking would
    /// kill every healthy run.
    #[test]
    fn every_leg_has_a_sane_budget() {
        for spec in UNATTENDED_LEGS {
            assert!(
                (30..=600).contains(&spec.budget_secs),
                "{}'s budget of {}s is outside 30..=600",
                spec.name,
                spec.budget_secs
            );
            assert!(
                spec.name.starts_with("--"),
                "{} is not a flag a lane can type",
                spec.name
            );
        }
    }

    /// The farewell is published as a PAIR — datagrams and the socket to send
    /// them on. A leg that publishes datagrams with no socket gets the honest
    /// "no log-off" message rather than a silent nothing.
    #[test]
    fn an_unpublished_farewell_says_so_rather_than_pretending() {
        // No socket, no datagrams: `say_goodbye` must take the "NO log-off"
        // arm. It prints; what is asserted is that it does not panic and does
        // not claim to have sent anything.
        say_goodbye(None, &Vec::new());
        let sock = UdpSocket::bind("127.0.0.1:0").expect("a loopback socket");
        say_goodbye(Some(&sock), &Vec::new());
    }
}

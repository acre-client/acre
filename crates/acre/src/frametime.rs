//! Per-frame stage timing for the play loop — the measurement the Frame-cadence
//! roadmap row asked for before anything was touched, and the numbers its gate
//! is written against.
//!
//! This is an instrument, not a spec consumer: nothing here comes from
//! `specs/`, and it decides nothing the client draws. It lives in the library
//! rather than the binary for one reason (`client/CLAUDE.md`, "File placement
//! silently decides gateability"): the summary, the capture-cadence model and
//! the budget check are what the headless timing gate runs, so they have to be
//! reachable from `xtask` and unit-testable here.
//!
//! Three things it measures, kept apart on purpose:
//!
//! 1. **Stages** — wall time between successive [`StageClock::mark`]s inside
//!    one frame, named by the caller. Whatever the loop does between two marks
//!    is billed to the second mark's name.
//! 2. **The frame period** — [`FrameSample::period_ms`], the time from one
//!    frame's `begin` to the next's. This is the presentation cadence a 60 fps
//!    screen capture sees, and [`capture_cadence`] turns a run of periods into
//!    the same gap histogram the roadmap row's video method produces.
//! 3. **The wait** — [`FrameSample::wait_ms`], from one frame's `end` to the
//!    next's `begin`: the event loop, `about_to_wait`, and any input handling
//!    the caller bills through [`StageClock::outside`].
//!
//! An instrument, not a reading of retail: the capture model in
//! `capture_cadence` is a statement about how a fixed-rate recorder samples a
//! presented frame sequence, validated against ShadowPlay clips of our own
//! client (2026-09-10: real {2:200, 3:244} vs modelled {2:224, 3:242}).

use std::collections::BTreeMap;
use std::fmt;
use std::time::Instant;

/// One frame's timing, as recorded by [`StageClock`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrameSample {
    /// Time since the previous frame's `begin`, ms. The presentation period.
    /// `0.0` on the first frame of a run.
    pub period_ms: f64,
    /// Time from the previous frame's `end` to this frame's `begin`, ms.
    /// `0.0` on the first frame.
    pub wait_ms: f64,
    /// `begin` to `end`, ms — the sum of the stages plus whatever fell between
    /// the last mark and `end`.
    pub total_ms: f64,
    /// The stages in the order they were marked. A name can repeat inside one
    /// frame (a stage that runs twice); [`summarize`] sums repeats per frame.
    pub stages: Vec<(&'static str, f64)>,
    /// Whether this frame drew a DIFFERENT picture from the one before it —
    /// the caller says so through [`StageClock::note_change`] when the camera
    /// stepped, the dynamics re-uploaded or the HUD recomposed. A frame that
    /// re-presents the same picture is invisible to a screen capture, which is
    /// what [`capture_cadence`] models.
    pub changed: bool,
}

impl FrameSample {
    /// The per-frame print line: `n`, the three envelope numbers, then every
    /// stage as `name=ms`. One line per frame is what the roadmap row asked for
    /// ("print frame time and the time of each stage").
    pub fn line(&self, n: usize) -> String {
        let mut s = format!(
            "ft {n:5} period={:7.2} wait={:6.2} total={:7.2} chg={}",
            self.period_ms,
            self.wait_ms,
            self.total_ms,
            u8::from(self.changed)
        );
        for (name, ms) in &self.stages {
            s.push_str(&format!(" {name}={ms:.2}"));
        }
        s
    }
}

/// The stage clock. Cheap when off: every method returns at once.
#[derive(Debug, Default)]
pub struct StageClock {
    on: bool,
    begun: Option<Instant>,
    last_mark: Option<Instant>,
    prev_begin: Option<Instant>,
    prev_end: Option<Instant>,
    cur: Vec<(&'static str, f64)>,
    outside: Vec<(&'static str, f64)>,
    changed: bool,
    /// Every completed frame since [`StageClock::start`].
    pub frames: Vec<FrameSample>,
    /// **Item HH13** — the last two completed frames, kept ALWAYS (recording
    /// is on or off; `frames` fills only while on): the crossing line prints
    /// the crossing frame's stages against the frame before it. The cost is
    /// one `Instant::now` per mark, ~20 a frame.
    pub last: Option<FrameSample>,
    pub before_last: Option<FrameSample>,
}

impl StageClock {
    /// Begin recording. Frames before this are not counted.
    pub fn start(&mut self) {
        self.on = true;
        self.frames.clear();
        self.prev_begin = None;
        self.prev_end = None;
        self.outside.clear();
    }

    /// Stop recording; the samples stay in `frames`.
    pub fn stop(&mut self) {
        self.on = false;
        self.begun = None;
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// The top of a frame.
    pub fn begin(&mut self) {
        let now = Instant::now();
        self.cur.clear();
        self.cur.append(&mut self.outside);
        self.changed = false;
        self.begun = Some(now);
        self.last_mark = Some(now);
    }

    /// This frame's picture differs from the previous frame's. Say so from the
    /// site that knows — the camera step, the dynamics upload, the HUD upload.
    pub fn note_change(&mut self) {
        if self.on {
            self.changed = true;
        }
    }

    /// Bill everything since the previous mark (or `begin`) to `stage`.
    pub fn mark(&mut self, stage: &'static str) {
        let Some(last) = self.last_mark else { return };
        let now = Instant::now();
        self.cur.push((stage, ms(now, last)));
        self.last_mark = Some(now);
        // Item HH13c: the draw thread's DAT lookups since the previous mark
        // are billed to this stage too (`datfiles::take_dat_lookups_by_stage`).
        crate::datfiles::bill_lookups(stage);
    }

    /// Bill work that happened OUTSIDE the frame body (an input event handled
    /// by the event loop between two redraws) to `stage` on the next frame.
    pub fn outside(&mut self, stage: &'static str, since: Instant) {
        self.outside.push((stage, ms(Instant::now(), since)));
    }

    /// The bottom of a frame. Returns the sample just recorded while
    /// recording is on; the last two samples are kept either way.
    pub fn end(&mut self) -> Option<&FrameSample> {
        let begun = self.begun.take()?;
        let now = Instant::now();
        let sample = FrameSample {
            period_ms: self.prev_begin.map(|p| ms(begun, p)).unwrap_or(0.0),
            wait_ms: self.prev_end.map(|p| ms(begun, p)).unwrap_or(0.0),
            total_ms: ms(now, begun),
            stages: std::mem::take(&mut self.cur),
            changed: self.changed,
        };
        self.prev_begin = Some(begun);
        self.prev_end = Some(now);
        self.before_last = self.last.take();
        self.last = Some(sample.clone());
        if !self.on {
            return None;
        }
        self.frames.push(sample);
        self.frames.last()
    }
}

fn ms(later: Instant, earlier: Instant) -> f64 {
    later.duration_since(earlier).as_secs_f64() * 1000.0
}

/// Order statistics over one named quantity.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub name: String,
    pub n: usize,
    pub mean: f64,
    pub median: f64,
    pub p95: f64,
    pub max: f64,
    /// This quantity's mean as a fraction of the mean frame total — where the
    /// time goes. Meaningless for `period` and `wait`, left 0 there.
    pub share: f64,
}

impl Stats {
    pub fn of(name: &str, values: &[f64], total_mean: f64) -> Stats {
        let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let n = v.len();
        let mean = if n == 0 {
            0.0
        } else {
            v.iter().sum::<f64>() / n as f64
        };
        Stats {
            name: name.to_string(),
            n,
            mean,
            median: percentile(&v, 50.0),
            p95: percentile(&v, 95.0),
            max: v.last().copied().unwrap_or(0.0),
            share: if total_mean > 0.0 {
                mean / total_mean
            } else {
                0.0
            },
        }
    }
}

/// Nearest-rank percentile over an ascending slice; 0 for an empty one.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The run's summary: the envelope, then every stage, in descending mean.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub frames: usize,
    pub period: Stats,
    pub wait: Stats,
    pub total: Stats,
    pub stages: Vec<Stats>,
}

impl Summary {
    /// The stage stats by name, if the run marked it.
    pub fn stage(&self, name: &str) -> Option<&Stats> {
        self.stages.iter().find(|s| s.name == name)
    }
}

/// Per-stage and envelope statistics over a run. Repeats of one stage name
/// inside a frame are summed for that frame, so a stage's `n` is the number of
/// FRAMES it ran in, never the number of marks.
pub fn summarize(frames: &[FrameSample]) -> Summary {
    let totals: Vec<f64> = frames.iter().map(|f| f.total_ms).collect();
    let total_mean = if totals.is_empty() {
        0.0
    } else {
        totals.iter().sum::<f64>() / totals.len() as f64
    };
    // First-frame period/wait are 0 by construction, not measurements.
    let periods: Vec<f64> = frames.iter().skip(1).map(|f| f.period_ms).collect();
    let waits: Vec<f64> = frames.iter().skip(1).map(|f| f.wait_ms).collect();
    let mut per_stage: BTreeMap<&'static str, Vec<f64>> = BTreeMap::new();
    for f in frames {
        let mut this: BTreeMap<&'static str, f64> = BTreeMap::new();
        for (name, v) in &f.stages {
            *this.entry(name).or_insert(0.0) += v;
        }
        for (name, v) in this {
            per_stage.entry(name).or_default().push(v);
        }
    }
    let mut stages: Vec<Stats> = per_stage
        .iter()
        .map(|(name, v)| Stats::of(name, v, total_mean))
        .collect();
    stages.sort_by(|a, b| b.mean.partial_cmp(&a.mean).unwrap());
    Summary {
        frames: frames.len(),
        period: Stats::of("period", &periods, 0.0),
        wait: Stats::of("wait", &waits, 0.0),
        total: Stats::of("total", &totals, total_mean),
        stages,
    }
}

impl fmt::Display for Summary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "{:<14} {:>5} {:>8} {:>8} {:>8} {:>8} {:>6}",
            "stage", "n", "mean", "median", "p95", "max", "share"
        )?;
        let row = |f: &mut fmt::Formatter<'_>, s: &Stats, share: bool| {
            writeln!(
                f,
                "{:<14} {:>5} {:>8.2} {:>8.2} {:>8.2} {:>8.2} {:>6}",
                s.name,
                s.n,
                s.mean,
                s.median,
                s.p95,
                s.max,
                if share {
                    format!("{:.0}%", s.share * 100.0)
                } else {
                    String::from("-")
                }
            )
        };
        row(f, &self.period, false)?;
        row(f, &self.wait, false)?;
        row(f, &self.total, true)?;
        for s in &self.stages {
            row(f, s, true)?;
        }
        Ok(())
    }
}

/// What a fixed-rate screen capture would see of a run of frame periods.
///
/// The roadmap row's method is: capture at 60 fps, difference consecutive
/// captured frames, and histogram the gaps between visible changes. This is
/// the same computation over the loop's own presentation times instead of
/// pixels — a captured frame shows the most recently presented frame, and a
/// "change" is a captured frame that shows a different one from its
/// predecessor. It cannot see GPU latency or the compositor; it can see the
/// CPU-side period distribution, which is what a headless run has.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Cadence {
    /// Captured frames between one visible change and the next → how often.
    pub gaps: BTreeMap<u32, u32>,
    /// New frames per second of capture time.
    pub new_frames_per_sec: f64,
    /// Of the captured frames, what fraction showed a new picture.
    pub changed_fraction: f64,
}

/// `frames[0]`'s period is 0 by construction and stands for the first present;
/// every later frame is presented `period_ms` after the one before it. A
/// captured sample shows a new picture when at least one frame flagged
/// [`FrameSample::changed`] was presented since the previous sample — frames
/// that re-present an unchanged picture never count, however many there are.
pub fn capture_cadence(frames: &[FrameSample], capture_hz: f64) -> Cadence {
    if frames.len() < 2 || capture_hz <= 0.0 {
        return Cadence::default();
    }
    // Presentation instants, seconds.
    let mut present = Vec::with_capacity(frames.len());
    let mut t = 0.0;
    present.push(0.0);
    for f in &frames[1..] {
        t += f.period_ms / 1000.0;
        present.push(t);
    }
    let end = t;
    let dt = 1.0 / capture_hz;
    let mut last_change: Option<u32> = None;
    let mut gaps = BTreeMap::new();
    let mut changes = 0u32;
    let mut captured = 0u32;
    // The last frame index a sample has seen; frames (seen, i] are new to
    // this sample.
    let mut seen = 0usize;
    let mut k = 0u32;
    loop {
        let sample = k as f64 * dt;
        if sample > end {
            break;
        }
        let mut i = seen;
        while i + 1 < present.len() && present[i + 1] <= sample {
            i += 1;
        }
        captured += 1;
        let new_picture = frames[seen + 1..=i].iter().any(|f| f.changed);
        seen = i;
        if new_picture {
            if let Some(prev) = last_change {
                *gaps.entry(k - prev).or_insert(0) += 1;
                changes += 1;
            }
            last_change = Some(k);
        }
        k += 1;
    }
    let secs = captured as f64 / capture_hz;
    Cadence {
        gaps,
        new_frames_per_sec: if secs > 0.0 {
            changes as f64 / secs
        } else {
            0.0
        },
        changed_fraction: if captured > 1 {
            changes as f64 / (captured - 1) as f64
        } else {
            0.0
        },
    }
}

impl fmt::Display for Cadence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "new frames/s {:.1}, changed {:.0}% of captured frames, gaps {{",
            self.new_frames_per_sec,
            self.changed_fraction * 100.0
        )?;
        let mut first = true;
        for (g, n) in &self.gaps {
            if !first {
                write!(f, ", ")?;
            }
            first = false;
            write!(f, "{g}: {n}")?;
        }
        write!(f, "}}")
    }
}

/// One observed step of a tracked point — how far it moved and how long the
/// previous position had stood before it moved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyStep {
    /// Distance from the previous position, metres.
    pub dist_m: f32,
    /// Wall time the previous position stood, ms.
    pub held_ms: f64,
    /// Wall time since the tracker's first observation, ms.
    pub at_ms: f64,
}

/// The body-motion tracker the Indoor-frame-time row asked for: feed it a
/// position every time you look, and it records a [`BodyStep`] each time the
/// position CHANGES. Two of these run side by side in `--frame-timing` — one on
/// the simulation's position (`physics/frame.md` §3.4's sweep, at most 30 Hz)
/// and one on the position the DRAWN body was last uploaded at — so the
/// summary can say whether the pop the eye sees is the sweep's or something
/// coarser (`physics/animation.md` §3.12: a step of a foot or more is *not*
/// retail's discreteness).
#[derive(Debug, Default)]
pub struct BodyTrack {
    last: Option<([f32; 3], Instant)>,
    first: Option<Instant>,
    pub steps: Vec<BodyStep>,
}

impl BodyTrack {
    /// Observe the point at `now`. Returns the step if it moved.
    pub fn observe(&mut self, now: Instant, pos: [f32; 3]) -> Option<BodyStep> {
        let first = *self.first.get_or_insert(now);
        let Some((prev, since)) = self.last else {
            self.last = Some((pos, now));
            return None;
        };
        if prev == pos {
            return None;
        }
        let d = [pos[0] - prev[0], pos[1] - prev[1], pos[2] - prev[2]];
        let step = BodyStep {
            dist_m: (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt(),
            held_ms: ms(now, since),
            at_ms: ms(now, first),
        };
        self.last = Some((pos, now));
        self.steps.push(step);
        Some(step)
    }

    /// Order statistics over the steps' sizes and the hold before each — the
    /// pop size and cadence, as numbers.
    pub fn summary(&self) -> BodySummary {
        let dist: Vec<f64> = self.steps.iter().map(|s| f64::from(s.dist_m)).collect();
        let held: Vec<f64> = self.steps.iter().map(|s| s.held_ms).collect();
        BodySummary {
            dist_m: Stats::of("step m", &dist, 0.0),
            held_ms: Stats::of("held ms", &held, 0.0),
        }
    }
}

/// [`BodyTrack::summary`]'s two rows.
#[derive(Debug, Clone, PartialEq)]
pub struct BodySummary {
    pub dist_m: Stats,
    pub held_ms: Stats,
}

impl fmt::Display for BodySummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} steps: size median {:.3} m (p95 {:.3}, max {:.3}); held median {:.1} ms (p95 {:.1}, max {:.1})",
            self.dist_m.n,
            self.dist_m.median,
            self.dist_m.p95,
            self.dist_m.max,
            self.held_ms.median,
            self.held_ms.p95,
            self.held_ms.max
        )
    }
}

/// A ceiling on one quantity's p95, in ms. `name` is a stage name, or one of
/// the envelope rows `period` / `wait` / `total`.
#[derive(Debug, Clone, PartialEq)]
pub struct Budget {
    pub name: &'static str,
    pub p95_ms: f64,
}

/// Every budget the summary breaks, one line each; empty means all held. A
/// budget on a stage the run never marked is a break too — a gate that is
/// silent about a stage that vanished would bless the wrong fix.
pub fn check_budgets(summary: &Summary, budgets: &[Budget]) -> Vec<String> {
    let mut out = Vec::new();
    for b in budgets {
        let got = match b.name {
            "period" => Some(&summary.period),
            "wait" => Some(&summary.wait),
            "total" => Some(&summary.total),
            other => summary.stage(other),
        };
        match got {
            None => out.push(format!(
                "{}: never ran (budget p95 <= {:.2} ms)",
                b.name, b.p95_ms
            )),
            Some(s) if s.p95 > b.p95_ms => out.push(format!(
                "{}: p95 {:.2} ms over budget {:.2} ms (median {:.2}, max {:.2}, n {})",
                b.name, s.p95, b.p95_ms, s.median, s.max, s.n
            )),
            Some(_) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(stages: &[(&'static str, f64)], period: f64) -> FrameSample {
        FrameSample {
            period_ms: period,
            wait_ms: 0.5,
            total_ms: stages.iter().map(|s| s.1).sum(),
            stages: stages.to_vec(),
            changed: true,
        }
    }

    #[test]
    fn stage_repeats_sum_per_frame() {
        let frames = vec![
            frame(&[("a", 1.0), ("b", 2.0), ("a", 3.0)], 0.0),
            frame(&[("a", 2.0), ("b", 2.0)], 10.0),
        ];
        let s = summarize(&frames);
        let a = s.stage("a").unwrap();
        assert_eq!(a.n, 2);
        assert!((a.mean - 3.0).abs() < 1e-9, "{a:?}");
        assert_eq!(a.max, 4.0);
        // The first frame's period is not a measurement.
        assert_eq!(s.period.n, 1);
        assert_eq!(s.period.mean, 10.0);
        // Descending mean: a (3.0) before b (2.0).
        assert_eq!(s.stages[0].name, "a");
    }

    #[test]
    fn percentile_is_nearest_rank() {
        let v: Vec<f64> = (1..=100).map(|x| x as f64).collect();
        assert_eq!(percentile(&v, 50.0), 50.0);
        assert_eq!(percentile(&v, 95.0), 95.0);
        assert_eq!(percentile(&v, 100.0), 100.0);
        assert_eq!(percentile(&[7.0], 95.0), 7.0);
        assert_eq!(percentile(&[], 95.0), 0.0);
    }

    /// `n` frames `period` ms apart, every one drawing a new picture.
    fn presented(n: usize, period: f64) -> Vec<FrameSample> {
        (0..n)
            .map(|i| FrameSample {
                period_ms: if i == 0 { 0.0 } else { period },
                changed: true,
                ..Default::default()
            })
            .collect()
    }

    /// A steady 50 ms period captured at 60 Hz: every third captured frame
    /// shows a new picture — the roadmap row's "ours" pattern.
    #[test]
    fn capture_sees_every_third_frame_at_50ms() {
        let c = capture_cadence(&presented(200, 50.0), 60.0);
        // 50 ms is exactly three 60 Hz samples, so the float sum lands a few
        // presents a hair either side of a sample: gap 3 dominates, 2 and 4
        // are the rounding residue.
        let threes = c.gaps.get(&3).copied().unwrap_or(0);
        assert!(threes >= 190, "{c}");
        assert!(c.gaps.keys().all(|g| (2..=4).contains(g)), "{c}");
        assert!((c.new_frames_per_sec - 20.0).abs() < 0.5, "{c}");
    }

    /// A steady 16.67 ms period: every captured frame is new (gap 1).
    #[test]
    fn capture_sees_every_frame_at_60hz() {
        let c = capture_cadence(&presented(300, 1000.0 / 60.0), 60.0);
        let ones = c.gaps.get(&1).copied().unwrap_or(0);
        assert!(ones >= 295, "{c}");
        assert!(c.new_frames_per_sec > 58.0, "{c}");
    }

    /// 33.3 ms periods (a 30 Hz picture) at a 60 Hz capture: gap 2 throughout —
    /// the pattern the row attributes to retail's camera quantum.
    #[test]
    fn capture_sees_gap_two_at_30hz() {
        let c = capture_cadence(&presented(300, 1000.0 / 30.0), 60.0);
        let twos = c.gaps.get(&2).copied().unwrap_or(0);
        assert!(twos >= 295, "{c}");
    }

    /// A 160 fps loop whose picture only changes every fifth frame (a 32 Hz
    /// camera step) reads as gap 2 at a 60 Hz capture — the re-presented
    /// frames between steps are invisible, however many there are.
    #[test]
    fn capture_ignores_frames_that_re_present_the_same_picture() {
        let mut frames = presented(800, 6.25);
        for (i, f) in frames.iter_mut().enumerate() {
            f.changed = i % 5 == 0;
        }
        let c = capture_cadence(&frames, 60.0);
        // 32 Hz beats against the 60 Hz sampler: gap 2 dominates and the
        // beat shows as an occasional gap 1, never a run of them.
        let twos = c.gaps.get(&2).copied().unwrap_or(0);
        assert!(twos >= 130, "{c}");
        assert!(c.gaps.get(&1).copied().unwrap_or(0) < 30, "{c}");
        assert!(c.gaps.keys().all(|g| *g <= 2), "{c}");
        // Nothing flagged: nothing visible.
        for f in &mut frames {
            f.changed = false;
        }
        let none = capture_cadence(&frames, 60.0);
        assert!(none.gaps.is_empty(), "{none}");
        assert_eq!(none.new_frames_per_sec, 0.0);
    }

    #[test]
    fn budgets_name_the_break_and_the_missing_stage() {
        let frames: Vec<FrameSample> = (0..20)
            .map(|i| frame(&[("record", 4.0 + i as f64), ("net", 0.1)], 16.0))
            .collect();
        let s = summarize(&frames);
        let broken = check_budgets(
            &s,
            &[
                Budget {
                    name: "record",
                    p95_ms: 10.0,
                },
                Budget {
                    name: "net",
                    p95_ms: 1.0,
                },
                Budget {
                    name: "hud",
                    p95_ms: 1.0,
                },
            ],
        );
        assert_eq!(broken.len(), 2, "{broken:?}");
        // Nearest-rank p95 of 4..=23 (20 values) is the 19th: 22.
        assert!(broken[0].starts_with("record: p95 22.00"), "{}", broken[0]);
        assert!(broken[1].starts_with("hud: never ran"), "{}", broken[1]);
    }

    #[test]
    fn body_track_records_only_moves_and_the_hold_before_each() {
        let mut t = BodyTrack::default();
        let t0 = Instant::now();
        assert!(t.observe(t0, [0.0, 0.0, 0.0]).is_none());
        // Standing still is not a step, however many times it is observed.
        assert!(t.observe(t0, [0.0, 0.0, 0.0]).is_none());
        let s = t.observe(t0, [3.0, 4.0, 0.0]).unwrap();
        assert!((s.dist_m - 5.0).abs() < 1e-6, "{s:?}");
        assert!(t.observe(t0, [3.0, 4.0, 0.0]).is_none());
        let s2 = t.observe(t0, [3.0, 4.0, 1.0]).unwrap();
        assert!((s2.dist_m - 1.0).abs() < 1e-6, "{s2:?}");
        assert_eq!(t.steps.len(), 2);
        let sum = t.summary();
        assert_eq!(sum.dist_m.n, 2);
        assert_eq!(sum.dist_m.max, 5.0);
        assert!(sum.held_ms.max >= 0.0);
        let line = sum.to_string();
        assert!(line.starts_with("2 steps: size median"), "{line}");
    }

    #[test]
    fn clock_bills_between_marks_and_outside_work() {
        let mut c = StageClock::default();
        // Off: nothing recorded.
        c.begin();
        c.mark("a");
        assert!(c.end().is_none());
        c.start();
        let t = Instant::now();
        c.outside("input", t);
        c.begin();
        c.mark("a");
        c.mark("b");
        let s = c.end().unwrap().clone();
        assert_eq!(s.stages.len(), 3);
        assert_eq!(s.stages[0].0, "input");
        assert_eq!(s.stages[1].0, "a");
        assert_eq!(s.period_ms, 0.0);
        c.begin();
        c.mark("a");
        let s2 = c.end().unwrap();
        assert!(s2.period_ms >= 0.0 && s2.wait_ms >= 0.0);
        assert_eq!(c.frames.len(), 2);
    }
}

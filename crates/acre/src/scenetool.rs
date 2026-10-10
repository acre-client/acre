//! `SceneTool`'s frame-rate counter — `render/pipeline.md` §3.10.4 (A·R306), the one source
//! every reader of `m_FramesPerSecond` takes (item UC1: the `@framerate` meter,
//! `world/envcell.md` §3.13.2.2 'The meter itself').
//!
//! Retail keeps it in statics: `SceneTool::Startup` zeroes the 20-entry table and the rate
//! once, at boot (its only caller is `Device::StartupGraphicsEngine`); `UpdateFPSCounter` is
//! reached from exactly one place, the tail of `SceneTool::EndFrame` right after `Flip`, so a
//! frame that presents nothing records nothing. Nothing re-zeroes the table afterwards — a
//! device reset, a resolution change, a world entry all leave it running — so this client keeps
//! it process-wide too, across the front end and every login.

use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// `F_EPSILON` (0.0002f) — the sum must exceed it before a rate is published (§3.10.4 step 3).
const F_EPSILON: f64 = 0.0002_f32 as f64;

/// `m_LastFrameTimes` / `m_LastFlipTime` / `m_FramesPerSecond`.
#[derive(Debug, Clone, PartialEq)]
pub struct FpsCounter {
    /// `float[20]`, entry 0 the newest.
    pub last_frame_times: [f32; 20],
    /// A `double`, BSS 0.0.
    pub last_flip_time: f64,
    pub frames_per_second: f32,
}

impl FpsCounter {
    /// `SceneTool::Startup`'s `REP STOSD` of 20 zero dwords, and the rate zeroed.
    pub const fn new() -> FpsCounter {
        FpsCounter {
            last_frame_times: [0.0; 20],
            last_flip_time: 0.0,
            frames_per_second: 0.0,
        }
    }

    /// `SceneTool::UpdateFPSCounter` at local time `now` (§3.10.4 steps 2–4, in order): sum
    /// the 20 entries AS THEY STAND onto a `double`, publish `(float)(20.0 / sum)` only above
    /// `F_EPSILON` (else 0), then shift, record `(float)(now − last_flip)` as entry 0 and
    /// latch `now`.
    pub fn update(&mut self, now: f64) {
        let mut sum = 0.0_f64;
        for t in self.last_frame_times {
            sum += f64::from(t);
        }
        self.frames_per_second = 0.0;
        if sum > F_EPSILON {
            self.frames_per_second = (20.0 / sum) as f32;
        }
        self.last_frame_times.copy_within(0..19, 1);
        self.last_frame_times[0] = (now - self.last_flip_time) as f32;
        self.last_flip_time = now;
    }
}

impl Default for FpsCounter {
    fn default() -> Self {
        FpsCounter::new()
    }
}

static COUNTER: Mutex<FpsCounter> = Mutex::new(FpsCounter::new());
/// The `Timer`'s start — `Timer::compute_local_time`'s zero (the QPC source; `Instant` is QPC
/// on Windows).
static TIMER_START: OnceLock<Instant> = OnceLock::new();

/// `Timer::compute_local_time` — seconds since the timer started.
pub fn local_time() -> f64 {
    TIMER_START
        .get_or_init(Instant::now)
        .elapsed()
        .as_secs_f64()
}

/// Boot: the timer starts and `SceneTool::Startup` zeroes the counter. Called once, at process
/// start, before the first window; a process that never calls it starts the timer at its first
/// presented frame.
pub fn startup() {
    TIMER_START.get_or_init(Instant::now);
    if let Ok(mut c) = COUNTER.lock() {
        *c = FpsCounter::new();
    }
}

/// `SceneTool::EndFrame`'s tail — call right after every `present()`.
pub fn end_frame() {
    let now = local_time();
    if let Ok(mut c) = COUNTER.lock() {
        c.update(now);
    }
}

/// **Item MM2 — `SceneTool::PurgeOldGraphicsResources`' cadence** (`world/memory.md` S10,
/// `physics/frame.md` §3.7 W9h): it acts when `local_time − last > 5.0` s.
pub const PURGE_INTERVAL: f64 = 5.0;
/// S10: `PurgeOldResources(120.0)` — a device copy unused for MORE than this is purged.
pub const PURGE_AGE: f64 = 120.0;
/// S10's `last`, a static (0.0 at boot) restamped only when the cadence acts.
static PURGE_LAST: Mutex<f64> = Mutex::new(0.0);

/// S10's cadence test: true — and `last` restamped — when more than [`PURGE_INTERVAL`] has
/// passed since the last time it acted.
pub fn purge_due(now: f64) -> bool {
    let Ok(mut last) = PURGE_LAST.lock() else {
        return false;
    };
    if now - *last > PURGE_INTERVAL {
        *last = now;
        true
    } else {
        false
    }
}

/// **`SceneTool::IsAvailableVideoMemoryLow`** (`world/memory.md` S10): low when the device's
/// total video memory is under 12 MiB, or `GetAvailableTextureMem` is under 24 MiB, or under a
/// quarter of the total. [DERIVED — platform, ruled 2026-10-04] wgpu exposes neither total nor
/// available video memory, so this answers "not low" — on a modern card retail's answer too
/// (A·R442: the purge never fires there). What the platform would read: DXGI
/// `IDXGIAdapter3::QueryVideoMemoryInfo` on D3D12, `VK_EXT_memory_budget` on Vulkan.
pub fn is_available_video_memory_low() -> bool {
    false
}

/// `Render::GetFramerate` — one read of `m_FramesPerSecond`.
pub fn frames_per_second() -> f32 {
    COUNTER.lock().map(|c| c.frames_per_second).unwrap_or(0.0)
}

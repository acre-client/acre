//! `Render`'s degrade globals and `Render::CalcDegLevel`'s once-a-tick run (item OP4;
//! `world/envcell.md` §3.13.2.2(a)–(h), `render/pipeline.md` §3.10.4).
//!
//! Retail keeps them in statics — `deg_mul`, `degmulhist`, the two `*_2dsq`, the light caps —
//! and `SmartBox::UseTime` runs `CalcDegLevel` once per client frame from the process's first
//! frame, the pre-world screens included ((h)1), on `SceneTool::m_FramesPerSecond` as the last
//! `EndFrame` published it ([`crate::scenetool::frames_per_second`]). So this client keeps one
//! process-wide [`Lod`] and ticks it from both frame loops (the front end's and the world's).
//! The three preferences are its backing globals: a Config edit writes the store, and the next
//! tick copies them in — nothing resets `deg_mul`, the history or the ring ((h)3–4).

use std::sync::{Mutex, OnceLock};

use ac_render::lod::Lod;

use crate::display::RenderPreferences;

fn state() -> &'static Mutex<Lod> {
    static LOD: OnceLock<Mutex<Lod>> = OnceLock::new();
    LOD.get_or_init(|| Mutex::new(Lod::default()))
}

/// `SmartBox::UseTime` → `Render::CalcDegLevel` (§3.13.2.2(d)): the three backing globals
/// from the store (`Render.AutomaticDegrades`, `Render.GraphicsPerformance`,
/// `Render.DegradeDistance`), then one tick on the published 20-frame mean.
pub fn calc_deg_level(p: &RenderPreferences) {
    let fps = crate::scenetool::frames_per_second();
    if let Ok(mut lod) = state().lock() {
        lod.auto_update_deg_mul = p.automatic_degrades;
        lod.user_bias = p.graphics_performance;
        lod.degrade_distance = p.degrade_distance;
        lod.calc_deg_level(fps);
    }
}

/// The degrade globals as they stand — `get_degrade`'s reads, the knees, the light caps and
/// the `@framerate` meter's `DEG:`.
pub fn lod() -> Lod {
    state().lock().map(|l| l.clone()).unwrap_or_default()
}

//! The LOD driver's `Render` state — `world/envcell.md` §3.13.2.2 (A·R132):
//! the three preferences, `Render::deg_mul` and its history, and the four
//! globals `Render::SetDegradeLevelInternal` writes.
//!
//! # What this module is
//!
//! `GfxObjDegradeInfo::get_degrade` (`ac_dat::degrade`) reads a bias; this is
//! where the bias comes from. It is `Render.GraphicsPerformance` when
//! `Render.AutomaticDegrades` is off, and `Render::deg_mul` when it is on —
//! the output of `Render::CalcDegLevel`, a five-band controller over the
//! 20-frame frame rate ([`Lod::calc_deg_level`]). The same function writes the
//! object pass's NEAR/FAR knee (`Render::object_distance_2dsq`,
//! §3.13.2.1(e)) and the two light budgets, so the LOD bias, the part sort's
//! arm and the light caps are one knob (§3.13.2.2(b)).
//!
//! # The seeds, which is most of what a session runs at
//!
//! Two C++ static initialisers assign the IDEAL sort distances into the
//! SQUARED globals **unsquared** (§3.13.2.2(f)): `object_distance_2dsq = 25.0`,
//! `particle_distance_2dsq = 16.0`, so the near/far knee is **5 m** (object) and
//! **4 m** (particle) until the first *accepted* adaptive step — and with
//! `Render.AutomaticDegrades` off (the captured retail machine's ini,
//! `ScreenShot00114`: `DEG: 0.00`) `SetDegradeLevelInternal` never runs and the
//! seeds hold for the whole session. `deg_mul` and `degmulhist` are BSS
//! (§6.2 `D7`), so both start at zero.
//!
//! # The controller is built; its input is not wired
//!
//! [`Lod::calc_deg_level`] is §3.13.2.2(d) transcribed and tested against the
//! recipe's `X1` walk. Its one input, `SceneTool::m_FramesPerSecond`, is
//! `20 / Σ(last 20 frame times)` (§3.13.2.2(c), CONFIRMED) — but what a
//! frame time IS (`compute_local_time() − m_LastFlipTime`, the present-to-
//! present interval) is `render/pipeline.md` §3.10.4, decompilation-only and
//! unconfirmed, and the first 20 frames' contents are unstated. So nothing in
//! production calls it: the ledger's U11 row carries it, and until it lands
//! `deg_mul` stays at its BSS 0.0 — numerically the captured state — whichever
//! way the preference is set.

use ac_dat::DegradeState;

/// `MIN`/`IDEAL`/`MAX_OBJECT_SORT_DISTANCE` (§3.13.2.2(b), named `.rdata`).
pub const OBJECT_SORT_DISTANCE: [f32; 3] = [8.0, 25.0, 50.0];
/// `MIN`/`IDEAL`/`MAX_PARTICLE_SORT_DISTANCE`.
pub const PARTICLE_SORT_DISTANCE: [f32; 3] = [8.0, 16.0, 25.0];
/// `Render::min_framerate` / `ideal_framerate` / `max_framerate` — `.data`
/// 8 / 10 / 20; no preference registers any of them (§3.13.2.2(d)3).
pub const FRAMERATE: [f32; 3] = [8.0, 10.0, 20.0];
/// `Render.DegradeDistance`'s registered seed (`.data` 50.0).
pub const DEGRADE_DISTANCE_DEFAULT: f32 = 50.0;
/// `Render.DegradeDistance`'s slider range (`ui/widgets.md` §4.11).
pub const DEGRADE_DISTANCE_RANGE: std::ops::RangeInclusive<f32> = 0.0..=100.0;
/// `Render.GraphicsPerformance`'s slider range.
pub const GRAPHICS_PERFORMANCE_RANGE: std::ops::RangeInclusive<f32> = -1.0..=1.0;
/// `Render.AutomaticDegrades`'s registered seed: `auto_update_deg_mul`'s
/// `.data` byte is 1 (§3.13.2.2(e), recipe `R1`).
pub const AUTOMATIC_DEGRADES_DEFAULT: bool = true;
/// `render/lighting.md` §3.2's `.data` caps — `SetDegradeLevelInternal`'s
/// `bias = 0` row, frozen for the session when the controller never runs.
pub const MAX_STATIC_LIGHTS_SEED: i32 = 40;
pub const MAX_DYNAMIC_LIGHTS_SEED: i32 = 7;

/// `Render`'s degrade globals.
#[derive(Debug, Clone, PartialEq)]
pub struct Lod {
    /// `Render::auto_update_deg_mul` — the `Render.AutomaticDegrades`
    /// preference.
    pub auto_update_deg_mul: bool,
    /// `Render::s_rUserSuppliedDegradeBias` — `Render.GraphicsPerformance`.
    pub user_bias: f32,
    /// `Render::s_rDegradeDistance` — `Render.DegradeDistance`.
    pub degrade_distance: f32,
    /// `Render::deg_mul` — BSS, so 0.0.
    pub deg_mul: f32,
    /// `degmulhist` — 30 floats, BSS.
    pub degmulhist: [f32; 30],
    /// `Render::object_distance_2dsq` — the static initialiser's UNSQUARED
    /// 25.0 until the first accepted step (§3.13.2.2(f)).
    pub object_distance_2dsq: f32,
    /// `Render::particle_distance_2dsq` — unsquared 16.0 likewise.
    pub particle_distance_2dsq: f32,
    /// `Render::max_static_lights` / `max_dynamic_lights`.
    pub max_static_lights: i32,
    pub max_dynamic_lights: i32,
}

impl Default for Lod {
    /// Every registered seed and every static initialiser.
    fn default() -> Self {
        Lod::new(AUTOMATIC_DEGRADES_DEFAULT, 0.0, DEGRADE_DISTANCE_DEFAULT)
    }
}

impl Lod {
    /// The globals at session start, with the three preferences read in
    /// (`Render::Startup` overwrites each backing global from the store).
    pub fn new(automatic_degrades: bool, graphics_performance: f32, degrade_distance: f32) -> Lod {
        Lod {
            auto_update_deg_mul: automatic_degrades,
            user_bias: graphics_performance,
            degrade_distance,
            deg_mul: 0.0,
            degmulhist: [0.0; 30],
            object_distance_2dsq: OBJECT_SORT_DISTANCE[1],
            particle_distance_2dsq: PARTICLE_SORT_DISTANCE[1],
            max_static_lights: MAX_STATIC_LIGHTS_SEED,
            max_dynamic_lights: MAX_DYNAMIC_LIGHTS_SEED,
        }
    }

    /// The bias `get_degrade` sees (§3.13.2 step 4) — and the `DEG:` the
    /// `@framerate` meter prints, which is the same expression.
    pub fn bias(&self) -> f32 {
        if self.auto_update_deg_mul {
            self.deg_mul
        } else {
            self.user_bias
        }
    }

    /// This frame's inputs to the draw: `get_degrade`'s four `Render` reads and
    /// the object pass's knee. `degrades_disabled` is §3.13.4's reveal, held
    /// on the `CameraSet` by the caller.
    pub fn frame(&self, degrades_disabled: bool) -> LodFrame {
        LodFrame {
            state: DegradeState {
                degrades_disabled,
                degrade_distance: self.degrade_distance,
                bias: self.bias(),
                force_level: -1,
            },
            object_distance_2dsq: self.object_distance_2dsq,
            particle_distance_2dsq: self.particle_distance_2dsq,
        }
    }

    /// `Render::SetDegradeLevelInternal(bias)` (§3.13.2.2(b)): the raw bias
    /// stored first, before any branch — no clamp here — then the two sort
    /// distances lerped between their named endpoints and SQUARED on the way
    /// out, and the two light caps truncated toward zero (`__ftol2`).
    pub fn set_degrade_level_internal(&mut self, bias: f32) {
        self.deg_mul = bias;
        let b = bias as f64;
        let [omin, oideal, omax] = OBJECT_SORT_DISTANCE.map(f64::from);
        let [pmin, pideal, pmax] = PARTICLE_SORT_DISTANCE.map(f64::from);
        let (d, p, dynamic) = if bias < 0.0 {
            (
                oideal + (oideal - omin) * b,
                pideal + (pideal - pmin) * b,
                7.0 + 2.0 * b,
            )
        } else {
            (
                oideal - (oideal - omax) * b,
                pideal - (pideal - pmax) * b,
                7.0 + 3.0 * b,
            )
        };
        self.object_distance_2dsq = (d * d) as f32;
        self.particle_distance_2dsq = (p * p) as f32;
        self.max_static_lights = (40.0 + 20.0 * b) as i32;
        self.max_dynamic_lights = dynamic as i32;
    }

    /// `Render::CalcDegLevel` (§3.13.2.2(d)), one client tick, on the 20-frame
    /// mean frame rate `fps`:
    ///
    /// 1. shift `degmulhist[1..30]` down one — unconditionally, first;
    /// 2. with the preference off, record `deg_mul` and return (no call);
    /// 3. five triangular weights over `fps` from `min/ideal/max_framerate`;
    /// 4. `new = clamp(deg_mul + Σwδ / Σw, −1, +1)`;
    /// 5. skip the whole update when ANY of `degmulhist[0..29]` is within
    ///    0.01 of `new` — the only hysteresis on this path;
    /// 6. record the bias now in force.
    pub fn calc_deg_level(&mut self, fps: f32) {
        self.degmulhist.copy_within(1..30, 0);
        if !self.auto_update_deg_mul {
            self.degmulhist[29] = self.deg_mul;
            return;
        }
        let f = fps as f64;
        let [min, ideal, max] = FRAMERATE.map(f64::from);
        let tri = |peak: f64, half: f64| (1.0 - (f - peak).abs() / half).max(0.0);
        // Bands 2–4 as the body writes them: `1 − |2f − (a+b)| / (a − b)`.
        let tri2 = |a: f64, b: f64| (1.0 - (2.0 * f - (a + b)).abs() / (a - b)).max(0.0);
        let p1 = 0.75 * min;
        let w1 = if f < p1 {
            1.0
        } else {
            tri(p1, (min + ideal) / 2.0 - p1)
        };
        let w2 = tri2(0.25 * min + 0.75 * ideal, min);
        let w3 = tri2((ideal + max) / 2.0, (ideal + min) / 2.0);
        let w4 = tri2(max, 0.25 * max + 0.75 * ideal);
        let p5 = 1.25 * max;
        let w5 = if f > p5 {
            1.0
        } else {
            tri(p5, p5 - (ideal + max) / 2.0)
        };
        let weights = [w1, w2, w3, w4, w5];
        let deltas = [-0.15, -0.02, 0.0, 0.01, 0.10];
        let sum_w: f64 = weights.iter().sum();
        let sum_wd: f64 = weights.iter().zip(deltas).map(|(w, d)| w * d).sum();
        // (d)4's two literal stores, +1.0 and -1.0.
        let new = ((self.deg_mul as f64 + sum_wd / sum_w) as f32).clamp(-1.0, 1.0);
        let near = self.degmulhist[..29]
            .iter()
            .any(|&h| ((h as f64) - (new as f64)).abs() < 0.01);
        if !near {
            self.set_degrade_level_internal(new);
        }
        self.degmulhist[29] = self.deg_mul;
    }
}

/// One frame's LOD inputs, as the draw consumes them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LodFrame {
    /// `get_degrade`'s four `Render` reads.
    pub state: DegradeState,
    /// `Render::object_distance_2dsq` — §3.13.2.1(e)'s NEAR/FAR knee, compared
    /// with a strict `<` against the object's squared 2-D distance.
    pub object_distance_2dsq: f32,
    /// `Render::particle_distance_2dsq` — the same knee for an object with
    /// `PARTICLE_EMITTER_PS` set (§3.13.2.1(e)): an emitter's hidden object.
    pub particle_distance_2dsq: f32,
}

impl Default for LodFrame {
    /// The registered seeds with no reveal.
    fn default() -> Self {
        Lod::default().frame(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §3.13.2.2(f) / recipe `X1`'s captured machine: `AutomaticDegrades=False`,
    /// `GraphicsPerformance=0.00` — the controller never runs, the bias is
    /// 0.00, the knee stays at the UNSQUARED seeds and the caps at 40 / 7.
    #[test]
    fn the_captured_machine_never_runs_the_controller() {
        let mut l = Lod::new(false, 0.0, 50.0);
        for _ in 0..100 {
            l.calc_deg_level(678.17);
        }
        assert_eq!(l.bias(), 0.0);
        assert_eq!(l.object_distance_2dsq, 25.0);
        assert_eq!(l.particle_distance_2dsq, 16.0);
        assert_eq!((l.max_static_lights, l.max_dynamic_lights), (40, 7));
    }

    /// §3.13.2.2(e): at the captured 678 fps band 5 alone has weight, δ is
    /// +0.10, and the bias walks 0.0 → +1.0 in ten ticks, then freezes by
    /// (d)5 — and at +1 the knee is 50 m (2500) and the caps are 60 / 10.
    #[test]
    fn the_adaptive_arm_walks_to_plus_one_in_ten_ticks_and_freezes() {
        let mut l = Lod::new(true, 0.0, 50.0);
        for tick in 1..=10 {
            l.calc_deg_level(678.17);
            assert!(
                (l.deg_mul - tick as f32 * 0.1).abs() < 1e-5,
                "tick {tick}: {}",
                l.deg_mul
            );
        }
        let frozen = l.deg_mul;
        assert!((frozen - 1.0).abs() < 1e-5);
        for _ in 0..50 {
            l.calc_deg_level(678.17);
        }
        assert_eq!(l.deg_mul, frozen);
        assert!((l.object_distance_2dsq - 2500.0).abs() < 0.1);
        assert!((l.particle_distance_2dsq - 625.0).abs() < 0.1);
        assert_eq!((l.max_static_lights, l.max_dynamic_lights), (60, 10));
    }

    /// Below `0.75 × min` = 6 fps the controller walks to −1 and every sort
    /// distance collapses to its MIN (8 m → 64).
    #[test]
    fn a_slow_client_walks_to_minus_one() {
        let mut l = Lod::new(true, 0.0, 50.0);
        for _ in 0..40 {
            l.calc_deg_level(3.0);
        }
        assert_eq!(l.deg_mul, -1.0);
        assert!((l.object_distance_2dsq - 64.0).abs() < 1e-3);
        assert_eq!((l.max_static_lights, l.max_dynamic_lights), (20, 5));
    }

    /// §3.13.2.2(b)'s table, the six endpoints: 8/25/50 and 8/16/25 at
    /// −1/0/+1, squared.
    #[test]
    fn set_degrade_level_internal_is_the_named_lerp() {
        let mut l = Lod::default();
        for (bias, o, p) in [
            (-1.0, 64.0, 64.0),
            (0.0, 625.0, 256.0),
            (1.0, 2500.0, 625.0),
        ] {
            l.set_degrade_level_internal(bias);
            assert_eq!(l.object_distance_2dsq, o);
            assert_eq!(l.particle_distance_2dsq, p);
        }
    }

    /// §3.13.2.2(d)4's floor: with the retail anchors Σw never reaches 0 — it
    /// is 2/3 at 9 and 15 fps — so the divide is safe everywhere a frame rate
    /// can be.
    #[test]
    fn the_weights_never_all_vanish() {
        for tenth in 0..=2000 {
            let mut l = Lod::new(true, 0.0, 50.0);
            l.calc_deg_level(tenth as f32 / 10.0);
            assert!(l.deg_mul.is_finite(), "{} fps", tenth as f32 / 10.0);
        }
    }
}

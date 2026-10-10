//! The sky's clock and its tables — `render/sky.md` §3.5–§3.8 (A·R120, A·R145).
//!
//! Pure functions of the REGION record (`dat/region.md` §3.4–§3.5) and of
//! `Timer::cur_time`; nothing here draws. Three numbers get called "the time" and
//! they are kept apart exactly as §3.8's table keeps them:
//!
//! 1. `Timer::cur_time` — the TimeSync double, forward-only (`ac_physics::time`);
//! 2. [`GameClock::present_time_of_day`] — the day fraction, the `t` every sky,
//!    lighting and fog lookup takes;
//! 3. [`GameClock::present_time_in_day_unit`] — the fraction within the named
//!    slot, which feeds the in-game clock string ONLY.
//!
//! From (2) the day's look is two lookups and one weight: the day GROUP (a hash of
//! the DATE, [`calc_present_day_group`]), the bracketing `SkyTimeOfDay` rows
//! ([`get_time_of_day`]) and `frac`, which drives every lerp in
//! [`get_lighting`], [`get_world_fog`] and [`get_sky`]'s replacements.
//!
//! [`LScapeTime`] is `GameTime::UseTime` + `LScape::UseTime` in
//! `render/lighting.md` §3.9's order (A·R147): the clock first; then, once the
//! table has a viewer cell, [`GameSky::use_time`] EVERY frame (the day group, the
//! sky objects, their frames and their three terms, §3.6/§3.6.1); then the fog
//! block on `SkyDesc::tick_size` (0.8 s) with the light tick
//! (`SkyDesc::light_tick_size`, 15 s) NESTED inside it. [`GfxVelocities`] is the
//! cloud dish's UV scroll (§3.6.2), run by the physics sweep, not by this clock.

use ac_dat::region::{DayGroup, GameTime, SkyDesc, SkyTimeOfDay};
use ac_types::DataId;

/// The degree scale `SkyDesc::GetLighting` multiplies both angles by — the double
/// at its own address, twice (§3.7).
pub const DEG_TO_RAD: f64 = 0.017_453_292_519_943_295;

/// `LScape::UseTime`'s light tick when there is no region (§3.7: "3.0 if there is
/// no region").
pub const NO_REGION_LIGHT_TICK: f64 = 3.0;

/// `SmartBox::SetWorldAmbientLight`'s sun share: `|sun| · 0.2f + level` (§3.7).
pub const SUN_AMBIENT_SHARE: f32 = 0.2;

/// A colour word is `0xAARRGGBB` (§3.1): byte 0 is BLUE. Returns `[r, g, b]`.
pub fn rgb_of(word: u32) -> [u8; 3] {
    [(word >> 16) as u8, (word >> 8) as u8, word as u8]
}

/// `(uchar)(int)(lo + (hi − lo) · frac)` — the FILD/FSUB/FMUL/FADD/`__ftol2`
/// shape, a TRUNCATION with no `+0.5` (§3.7, the A·R80 trap).
fn lerp_channel(lo: u8, hi: u8, frac: f32) -> u8 {
    let (lo, hi) = (f64::from(lo), f64::from(hi));
    (lo + (hi - lo) * f64::from(frac)) as i32 as u8
}

fn lerp_rgb(lo: u32, hi: u32, frac: f32) -> [u8; 3] {
    let (a, b) = (rgb_of(lo), rgb_of(hi));
    [
        lerp_channel(a[0], b[0], frac),
        lerp_channel(a[1], b[1], frac),
        lerp_channel(a[2], b[2], frac),
    ]
}

/// `lo + (hi − lo) · frac` on two stored floats, in the x87's wider precision.
fn lerp(lo: f32, hi: f32, frac: f32) -> f64 {
    let (lo, hi) = (f64::from(lo), f64::from(hi));
    lo + (hi - lo) * f64::from(frac)
}

// -------------------------------------------------------------------------------------
// §3.8 the clock
// -------------------------------------------------------------------------------------

/// `GameTime`'s runtime half (§3.8): what `UseTime` / `CalcDayBegin` /
/// `CalcTimeOfDay` write.
#[derive(Debug, Clone, PartialEq)]
pub struct GameClock {
    /// 0 unless something sets it (§3.8).
    pub clock_offset: f64,
    /// `GameTime.TimeZeroDelta` from the user's config, else 0 (§3.8). This client
    /// reads no such config key: the ledger's U14 (ADR 0009 §14).
    pub time_zero_start_delta: f64,
    /// `< 0` until the first `CalcDayBegin`.
    pub time_of_day_begin: f64,
    /// When `CalcTimeOfDay` next runs, in `t`'s seconds. Zero = "now": the value
    /// `GameSky::OnTimeAdjustment` writes to force a recompute (§3.8).
    pub time_of_next_event: f64,
    /// `(float)((t − time_of_day_begin) / day_length)` — THE sky's `t`.
    pub present_time_of_day: f32,
    pub current_year: i32,
    pub current_day: i32,
    /// Index into `GameTime::seasons`: the last whose `begin <= current_day`.
    pub current_season: Option<usize>,
    /// Index into `GameTime::times_of_day`: the named slot.
    pub current_time_of_day: Option<usize>,
    /// The fraction within the named slot — the clock string only, never the sky.
    pub present_time_in_day_unit: f32,
}

impl Default for GameClock {
    fn default() -> Self {
        Self {
            clock_offset: 0.0,
            time_zero_start_delta: 0.0,
            time_of_day_begin: -1.0,
            time_of_next_event: 0.0,
            present_time_of_day: 0.0,
            current_year: 0,
            current_day: 0,
            current_season: None,
            current_time_of_day: None,
            present_time_in_day_unit: 0.0,
        }
    }
}

impl GameClock {
    /// `GameTime::UseTime` (§3.8), every frame, on `Timer::cur_time`.
    pub fn use_time(&mut self, gt: &GameTime, cur_time: f64) {
        let t = cur_time + self.clock_offset + self.time_zero_start_delta;
        if self.time_of_day_begin < 0.0 {
            self.calc_day_begin(gt, t);
        }
        let day_length = f64::from(gt.day_length);
        self.present_time_of_day = ((t - self.time_of_day_begin) / day_length) as f32;
        if t >= self.time_of_next_event {
            if self.present_time_of_day >= 1.0 {
                self.calc_day_begin(gt, t);
                self.present_time_of_day = ((t - self.time_of_day_begin) / day_length) as f32;
            }
            self.calc_time_of_day(gt);
        }
    }

    /// `GameTime::CalcDayBegin(t)` (§3.8).
    pub fn calc_day_begin(&mut self, gt: &GameTime, t: f64) {
        let day_length = f64::from(gt.day_length);
        let year_length = day_length * f64::from(gt.days_per_year);
        let d = t + gt.zero_time_of_year;
        let year_index = (d / year_length).floor() as i32;
        self.current_year = year_index + gt.zero_year;
        let rem = d - f64::from(year_index) * year_length;
        self.current_day = (rem / day_length).floor() as i32;
        self.current_season = gt.seasons.iter().rposition(|s| s.begin <= self.current_day);
        self.time_of_day_begin = t - (rem - f64::from(self.current_day) * day_length);
    }

    /// `GameTime::CalcTimeOfDay` (§3.8): the last `TimeOfDay` whose `begin <=` the
    /// day fraction, the fraction within it, and `time_of_next_event` at the next
    /// slot's start (or the end of the day). The event is compared against `t` in
    /// `UseTime`, so it is held in `t`'s seconds: the day's start plus the slot's
    /// fraction of a day.
    pub fn calc_time_of_day(&mut self, gt: &GameTime) {
        let day_length = f64::from(gt.day_length);
        let f = self.present_time_of_day;
        let slots = &gt.times_of_day;
        let Some(i) = slots
            .iter()
            .rposition(|s| s.begin <= f)
            .or(if slots.is_empty() { None } else { Some(0) })
        else {
            self.current_time_of_day = None;
            self.time_of_next_event = self.time_of_day_begin + day_length;
            return;
        };
        let begin = slots[i].begin;
        let next = slots.get(i + 1).map_or(1.0, |s| s.begin);
        self.current_time_of_day = Some(i);
        self.present_time_in_day_unit =
            ((f64::from(f) - f64::from(begin)) / (f64::from(next) - f64::from(begin))) as f32;
        self.time_of_next_event = self.time_of_day_begin + f64::from(next) * day_length;
    }
}

// -------------------------------------------------------------------------------------
// §3.5 which day group
// -------------------------------------------------------------------------------------

/// `SkyDesc::CalcPresentDayGroup` (§3.5): a hash of the DATE, never of `t`; the
/// field `chance_of_occur` is read by nothing.
pub fn calc_present_day_group(year: i32, day: i32, days_per_year: i32, num_groups: usize) -> u32 {
    let d = year.wrapping_mul(days_per_year).wrapping_add(day);
    let h = (d as u32)
        .wrapping_mul(0x6A42_FDB2)
        .wrapping_sub(0x7541_E9AE) as i32;
    // `u = (float)h, plus 4294967296.0f if h < 0` — h read as unsigned.
    let mut u = h as f32;
    if h < 0 {
        u += 4_294_967_296.0_f32;
    }
    let n = num_groups as u32 as f32;
    // The product of two floats and 2⁻³² is exact in a double, which is what
    // `floor` takes; then `__ftol2` truncates.
    let g = (f64::from(n) * f64::from(u) * (1.0 / 4_294_967_296.0)).floor() as i64 as u32;
    if g as usize >= num_groups {
        0
    } else {
        g
    }
}

// -------------------------------------------------------------------------------------
// §3.6 the bracket
// -------------------------------------------------------------------------------------

/// `DayGroup::GetTimeOfDay(t, &lo, &hi, &frac)` (§3.6): `None` (and nothing
/// written) when the group has no rows. The wrap goes to entry 0 over
/// `1.0f − lo.begin`.
pub fn get_time_of_day(rows: &[SkyTimeOfDay], t: f32) -> Option<(usize, usize, f32)> {
    let n = rows.len();
    if n == 0 {
        return None;
    }
    let i = rows
        .iter()
        .rposition(|r| r.begin <= t)
        .unwrap_or(0)
        .min(n - 1);
    let lo = f64::from(rows[i].begin);
    let (hi, span) = if i == n - 1 {
        (0, f64::from(1.0_f32 - rows[i].begin))
    } else {
        (i + 1, f64::from(rows[i + 1].begin) - lo)
    };
    Some((i, hi, ((f64::from(t) - lo) / span) as f32))
}

// -------------------------------------------------------------------------------------
// §3.7 the sun, the ambient, the fog
// -------------------------------------------------------------------------------------

/// `CRegionDesc::GetLighting`'s four outputs (§3.7). Colours `[r, g, b]`, alpha
/// forced opaque.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lighting {
    pub amb_level: f32,
    pub amb_color: [u8; 3],
    /// The sun VECTOR: its length is the brightness.
    pub sun_vec: [f32; 3],
    pub sun_color: [u8; 3],
}

impl Lighting {
    /// A day group with no `SkyTimeOfDay` rows (§3.7): `amb_level = 0.3f`, both
    /// colours opaque white, `sun_vec = (0.5, 0.0, 0.8)`.
    pub const FALLBACK: Lighting = Lighting {
        amb_level: 0.3,
        amb_color: [255; 3],
        sun_vec: [0.5, 0.0, 0.8],
        sun_color: [255; 3],
    };

    /// `|sun_vec|` — the brightness.
    pub fn sun_brightness(&self) -> f32 {
        let [x, y, z] = self.sun_vec.map(f64::from);
        (x * x + y * y + z * z).sqrt() as f32
    }
}

/// `SkyDesc::GetLighting(t, …)` (§3.7).
pub fn get_lighting(group: &DayGroup, t: f32) -> Lighting {
    let Some((lo, hi, frac)) = get_time_of_day(&group.sky_times, t) else {
        return Lighting::FALLBACK;
    };
    let (lo, hi) = (&group.sky_times[lo], &group.sky_times[hi]);
    let amb_level = lerp(lo.amb_bright, hi.amb_bright, frac) as f32;
    let bright = lerp(lo.dir_bright, hi.dir_bright, frac);
    let pitch = lerp(lo.dir_pitch, hi.dir_pitch, frac) * DEG_TO_RAD;
    let head = lerp(lo.dir_heading, hi.dir_heading, frac) * DEG_TO_RAD;
    let sun_vec = [
        (bright * head.sin() * pitch.cos()) as f32,
        (bright * head.cos() * pitch.cos()) as f32,
        (bright * pitch.sin()) as f32,
    ];
    Lighting {
        amb_level,
        amb_color: lerp_rgb(lo.amb_color, hi.amb_color, frac),
        sun_vec,
        sun_color: lerp_rgb(lo.dir_color, hi.dir_color, frac),
    }
}

/// `SkyDesc::GetWorldFog`'s three outputs (§3.7): `start = min_world_fog`,
/// `end = max_world_fog` (`render/lighting.md` §3.8.3).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldFog {
    pub start: f32,
    pub end: f32,
    pub color: [u8; 3],
}

/// `SkyDesc::GetWorldFog(t, …)` (§3.7): `None` unless both bracketing rows exist
/// and both carry `world_fog != 0`.
pub fn get_world_fog(group: &DayGroup, t: f32) -> Option<WorldFog> {
    let (lo, hi, frac) = get_time_of_day(&group.sky_times, t)?;
    let (lo, hi) = (&group.sky_times[lo], &group.sky_times[hi]);
    if lo.world_fog == 0 || hi.world_fog == 0 {
        return None;
    }
    Some(WorldFog {
        start: lerp(lo.min_world_fog, hi.min_world_fog, frac) as f32,
        end: lerp(lo.max_world_fog, hi.max_world_fog, frac) as f32,
        color: lerp_rgb(lo.world_fog_color, hi.world_fog_color, frac),
    })
}

// -------------------------------------------------------------------------------------
// §3.6 the per-object state
// -------------------------------------------------------------------------------------

/// `CelestialPosition` (§3.1) — one sky object's state for a time of day.
/// `luminosity` / `max_bright` / `transparent` are PERCENTAGES; `−1.0` means
/// "leave this alone".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CelestialPosition {
    /// `None` = `INVALID_DID`, not drawn.
    pub gfx_id: Option<DataId>,
    pub pes_id: Option<DataId>,
    pub heading: f32,
    pub rotation: f32,
    pub tex_velocity: [f32; 2],
    pub transparent: f32,
    pub luminosity: f32,
    pub max_bright: f32,
    pub properties: u32,
}

/// `SkyDesc::GetSky(t, out)` (§3.6): the window (strict at both ends; equal times
/// = always), the angle sweep, then the LOW row's replacements with the lerp of
/// the fields both rows gate in.
pub fn get_sky(group: &DayGroup, t: f32) -> Vec<CelestialPosition> {
    let mut out: Vec<CelestialPosition> = group
        .sky_objects
        .iter()
        .map(|o| {
            let always = o.begin_time == o.end_time;
            let rotation = if always {
                o.begin_angle
            } else {
                (f64::from(o.begin_angle)
                    + (f64::from(t) - f64::from(o.begin_time))
                        * (f64::from(o.end_angle) - f64::from(o.begin_angle))
                        / (f64::from(o.end_time) - f64::from(o.begin_time))) as f32
            };
            CelestialPosition {
                gfx_id: if always || (o.begin_time < t && t < o.end_time) {
                    o.default_gfx_object
                } else {
                    None
                },
                pes_id: o.default_pes_object,
                heading: 0.0,
                rotation,
                tex_velocity: o.tex_velocity,
                transparent: -1.0,
                luminosity: -1.0,
                max_bright: -1.0,
                properties: o.properties,
            }
        })
        .collect();
    let Some((lo, hi, frac)) = get_time_of_day(&group.sky_times, t) else {
        return out;
    };
    let (lo, hi) = (&group.sky_times[lo], &group.sky_times[hi]);
    for r in &lo.replacements {
        // Retail matches the resolved object POINTER and, on a miss, writes one
        // element past the array (§4 point 3). Retail data never misses; a
        // client does not write out of bounds, so an index past the list is
        // skipped.
        let Some(p) = out.get_mut(r.object_index as usize) else {
            continue;
        };
        if let Some(g) = r.gfx_obj_id {
            p.gfx_id = Some(g);
        }
        if r.rotate != 0.0 {
            p.heading = r.rotate;
        }
        if r.luminosity > 0.0 || r.max_bright > 0.0 || r.transparent >= 0.0 {
            let Some(h) = hi
                .replacements
                .iter()
                .find(|h| h.object_index == r.object_index)
            else {
                continue;
            };
            if r.luminosity > 0.0 && h.luminosity > 0.0 {
                p.luminosity = lerp(r.luminosity, h.luminosity, frac) as f32;
            }
            if r.max_bright > 0.0 && h.max_bright > 0.0 {
                p.max_bright = lerp(r.max_bright, h.max_bright, frac) as f32;
            }
            if r.transparent >= 0.0 && h.transparent >= 0.0 {
                p.transparent = lerp(r.transparent, h.transparent, frac) as f32;
            }
        }
    }
    out
}

// -------------------------------------------------------------------------------------
// §3.6.1 what the three setters write into a part
// -------------------------------------------------------------------------------------

/// `GameSky::UseTime`'s percentage scale — the three `0.01f` multiplies (§3.6).
pub const SKY_PERCENT: f32 = 0.01;

/// `LScape::min_ambient` (§3.7, A·R147): 0.2f, the floor on the ambient LEVEL
/// only, applied after `GetLighting` and again after the `m_fAlwaysDaylight`
/// re-fetch. Inert on retail data (the lowest `amb_bright` is 0.25).
pub const MIN_AMBIENT: f32 = 0.2;

/// One `CPhysicsPart`'s three animated terms and its NoDraw bit (§3.6.1):
/// `curLuminosity` (+0xD4), `curDiffuse` (+0xD0), `curTranslucency` (+0xCC),
/// `draw_state & 1`. A part holds a private `CMaterial` exactly while the three
/// differ from the GfxObj's own — `0.0 / 1.0 / 0.0` when the GfxObj has none,
/// which is every GfxObj in the DAT ([`PartTerms::has_material`]); while it
/// does, `CMaterial + 0x0C` IS the `D3DMATERIAL9` the device binds:
/// `Emissive.rgb = luminosity`, `Diffuse.rgb = diffuse` (and `Ambient`, both
/// colour sources `FromMaterial`), every alpha `= 1 − translucency`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PartTerms {
    pub luminosity: f32,
    pub diffuse: f32,
    pub translucency: f32,
    pub no_draw: bool,
}

impl PartTerms {
    /// A part as `CPhysicsPart` makes it: the GfxObj's (absent) material's
    /// terms, drawn.
    pub const DEFAULT: PartTerms = PartTerms {
        luminosity: 0.0,
        diffuse: 1.0,
        translucency: 0.0,
        no_draw: false,
    };

    /// `!CurSettingsAreDefault()` — gate (d): the part keeps its private
    /// material; at the defaults it goes back to the shared one (`NULL`, both
    /// colour sources `FromVertex`).
    pub fn has_material(&self) -> bool {
        !(self.translucency == 0.0 && self.diffuse == 1.0 && self.luminosity == 0.0)
    }

    /// `CPhysicsPart::SetLuminosity(v)` on the immediate arm: gate (c), then
    /// the field (`CMaterial::SetLuminositySimple` → `Emissive.rgb`).
    pub fn set_luminosity(&mut self, v: f32) {
        if v != self.luminosity {
            self.luminosity = v;
        }
    }

    /// `CPhysicsPart::SetDiffusion(v)` (`SetDiffuseSimple` → `Diffuse.rgb`).
    pub fn set_diffusion(&mut self, v: f32) {
        if v != self.diffuse {
            self.diffuse = v;
        }
    }

    /// `CPhysicsObj::SetTranslucency(v, 0.0)` then the part's setter: the
    /// object floors `v` at `translucencyOriginal` (`+0xB8`, `original`); gate
    /// (b) — `v == 1.0f` sets NoDraw and returns with the field untouched, any
    /// other value clears it; gate (c); then the field (every alpha `1 − v`).
    /// Gate (a), a `CLOAKED_PS` owner, is never a sky object.
    pub fn set_translucency(&mut self, v: f32, original: f32) {
        let v = v.max(original);
        if v == 1.0 {
            self.no_draw = true;
            return;
        }
        self.no_draw = false;
        if v != self.translucency {
            self.translucency = v;
        }
    }
}

// -------------------------------------------------------------------------------------
// §3.4 / §3.6 the sky objects
// -------------------------------------------------------------------------------------

/// One materialised sky object — `GameSky::MakeObject`'s `CPhysicsObj` as the
/// sky tick leaves it (§3.4, §3.6 step 5). Every part of it takes the same three
/// calls, so one [`PartTerms`] stands for all of them.
#[derive(Debug, Clone, PartialEq)]
pub struct CelestialObject {
    /// Which materialisation this is: a destroy-and-remake is a new serial.
    pub serial: u64,
    /// The GfxObj or Setup DataId `makeObject` was given.
    pub gfx: DataId,
    /// `default_pes_object` — the Setup's particle script (`render/particles.md`).
    pub pes: Option<DataId>,
    pub properties: u32,
    /// The `SetTextureVelocity` pair `MakeObject` registered (§3.6.2).
    pub tex_velocity: [f32; 2],
    /// §3.4(a): identity, origin zero, then `CalcFrame`'s quaternion.
    pub frame: ac_types::Frame,
    pub terms: PartTerms,
}

/// `GameSky` (§3.1): the `CelestialPosition` array (`sky_obj_pos`) and the
/// object array (`sky_obj`), index for index.
#[derive(Debug, Clone)]
pub struct GameSky {
    pub positions: Vec<CelestialPosition>,
    pub objects: Vec<Option<CelestialObject>>,
    /// `GameSky::s_weatherEnabled` — 1 at load (`.data`, §3.10).
    weather_latch: bool,
    next_serial: u64,
}

impl Default for GameSky {
    fn default() -> Self {
        Self {
            positions: Vec::new(),
            objects: Vec::new(),
            weather_latch: true,
            next_serial: 1,
        }
    }
}

impl GameSky {
    /// `GameSky::UseTime` after its day group and `t` (§3.6 steps 3–5):
    /// `GetSky`, `CreateDeletePhysicsObjects`, then per object the identity
    /// Frame, `CalcFrame`, and the three setters on the gates the DAT left.
    /// `group` is `None` only when the region carries no such group, and then
    /// nothing is touched (`CRegionDesc::GetSky`'s null guard).
    pub fn use_time(&mut self, group: Option<&DayGroup>, t: f32, weather_enabled: bool) {
        let Some(group) = group else {
            return;
        };
        self.positions = get_sky(group, t);
        self.create_delete_physics_objects(weather_enabled);
        for i in 0..self.positions.len() {
            let p = self.positions[i];
            // §3.4(a): identity, three zero origin dwords, `Frame::cache`; only
            // for `properties & 4`, sky object 0's origin over it.
            let mut frame = ac_types::Frame::IDENTITY;
            if p.properties & 4 != 0 {
                if let Some(Some(o0)) = self.objects.first() {
                    frame.origin = o0.frame.origin;
                }
            }
            calc_frame(&mut frame, p.heading, p.rotation);
            let Some(Some(obj)) = self.objects.get_mut(i) else {
                continue;
            };
            obj.frame = frame;
            // The three percentages, `−1` = leave alone: `>` for the first two,
            // `>=` for translucency; the sky passes `time = 0.0` = the
            // immediate arm, which applies the END value (§3.6.1).
            if p.luminosity > 0.0 {
                obj.terms.set_luminosity(p.luminosity * SKY_PERCENT);
            }
            if p.max_bright > 0.0 {
                obj.terms.set_diffusion(p.max_bright * SKY_PERCENT);
            }
            if p.transparent >= 0.0 {
                // `translucencyOriginal` is 0.0 on a sky object (§3.6.1).
                obj.terms.set_translucency(p.transparent * SKY_PERCENT, 0.0);
            }
        }
    }

    /// `GameSky::CreateDeletePhysicsObjects` (§3.4, CORRECTED by A·R273), in
    /// its order: (1) `flipped` and the `s_weatherEnabled` latch; (2) THE TAIL —
    /// every live object at or past the new count is removed and deleted
    /// (`CPhysicsObj::Destroy`), its slot left null, and the array NEVER
    /// shrinks: it keeps its high-water length and the draws skip the nulls
    /// (§3.13's Rainy 19 → Sunny 7); (3) grow to the new count; (4) per slot
    /// below it, a null slot is made, and a live one whose `gfx_id` or
    /// `properties` differ — or, with `flipped`, whose `properties & 4` is set
    /// — is deleted and re-made.
    fn create_delete_physics_objects(&mut self, weather_enabled: bool) {
        let flipped = self.weather_latch != weather_enabled;
        self.weather_latch = weather_enabled;
        let n = self.positions.len();
        for slot in self.objects.iter_mut().skip(n) {
            *slot = None;
        }
        if self.objects.len() < n {
            self.objects.resize(n, None);
        }
        for i in 0..n {
            let p = self.positions[i];
            let remake = match &self.objects[i] {
                None => true,
                Some(o) => {
                    Some(o.gfx) != p.gfx_id
                        || o.properties != p.properties
                        || (flipped && o.properties & 4 != 0)
                }
            };
            if remake {
                self.objects[i] = None;
                self.objects[i] = self.make_object(&p, weather_enabled);
            }
        }
    }

    /// `GameSky::MakeObject(did, tex_velocity, after, weather)` (§3.4): null
    /// for `did == 0` or for a weather object with weather off. The object's
    /// cell (`after` = `properties & 1`) is read off `properties` at the draw.
    fn make_object(
        &mut self,
        p: &CelestialPosition,
        weather_enabled: bool,
    ) -> Option<CelestialObject> {
        let gfx = p.gfx_id?;
        if p.properties & 4 != 0 && !weather_enabled {
            return None;
        }
        let serial = self.next_serial;
        self.next_serial += 1;
        Some(CelestialObject {
            serial,
            gfx,
            pes: p.pes_id,
            properties: p.properties,
            tex_velocity: p.tex_velocity,
            frame: ac_types::Frame::IDENTITY,
            terms: PartTerms::DEFAULT,
        })
    }

    /// `GameSky::SetInactive` (`render/sky.md` §3.12 (b), the relogin's
    /// `LScape::release_all`): the `CelestialPosition` array emptied and
    /// `CreateDeletePhysicsObjects` run over it — every sky object destroyed.
    /// The container stays (with its weather latch and serial counter); the next
    /// world's first working `GameSky::UseTime` re-makes the objects.
    pub fn set_inactive(&mut self) {
        self.positions.clear();
        // §3.4 step 2 over an empty list: every slot is the tail.
        self.objects.fill(None);
    }

    /// The objects `GameSky::Draw(0)` draws, in array order (§3.2): skip
    /// `properties & 1` (pass 1's), skip `properties & 4` unless weather is on,
    /// skip `properties & 2` (the cloud dish) when `m_override_enabled && GetFFFogEnable()`
    /// — `skip_clouds`, the caller's (the admin override, §3.10.2).
    pub fn pass0(
        &self,
        weather_enabled: bool,
        skip_clouds: bool,
    ) -> impl Iterator<Item = &CelestialObject> {
        self.objects.iter().flatten().filter(move |o| {
            o.properties & 1 == 0
                && (o.properties & 4 == 0 || weather_enabled)
                && !(skip_clouds && o.properties & 2 != 0)
        })
    }

    /// How many `properties & 4` (weather) objects are live — a log's count.
    pub fn weather_objects_live(&self) -> usize {
        self.objects
            .iter()
            .flatten()
            .filter(|o| o.properties & 4 != 0)
            .count()
    }

    /// The objects `GameSky::Draw(1)` draws (§3.2): `after_sky_cell` whole —
    /// every `properties & 1` object — and only while `weather_enabled`
    /// (`LScape::draw` makes the call under that byte test and the pass tests
    /// it again). The caller adds the body's own gate, `is_player_outside()`
    /// (the PLAYER's cell, not the viewer's).
    pub fn pass1(&self, weather_enabled: bool) -> impl Iterator<Item = &CelestialObject> {
        self.objects
            .iter()
            .flatten()
            .filter(move |o| weather_enabled && o.properties & 1 != 0)
    }
}

/// `GameSky::UpdatePosition(viewer)`'s per-object origin (§3.4(b)): a weather
/// object (`properties & 4`) takes the VIEWER's own block-local origin, its `z`
/// overwritten with `−120.0` unless `properties & 8`; any other object keeps
/// the origin the sky tick left (`interpolate_origin` at `t = 0`). The
/// quaternion is untouched; the object's cell becomes the viewer's
/// (`set_cell_id_recursive`, §3.4(c)), so the block term is zero.
pub fn update_position(
    o: &CelestialObject,
    viewer_origin: ac_types::frame::Vec3,
) -> ac_types::Frame {
    let mut f = o.frame;
    if o.properties & 4 != 0 {
        f.origin = viewer_origin;
        if o.properties & 8 == 0 {
            f.origin.z = WEATHER_Z;
        }
    }
    f
}

/// `LScape::weather_enabled` (`render/sky.md` §3.10): the client's weather
/// display switch, **1 at load** (inside `.data`'s raw image), written by
/// exactly one site, `SmartBox::EnableWeather(int)` ([`Self::enable_weather`]),
/// whose two callers are the PlayerModule's `OnInitialize` / `OnChanged(4)`
/// (§3.10.1 — option `0x04` ON means weather OFF).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WeatherEnabled(pub bool);

impl Default for WeatherEnabled {
    fn default() -> Self {
        Self(true)
    }
}

impl WeatherEnabled {
    /// `SmartBox::EnableWeather(arg)`: `weather_enabled = (arg != 0)`.
    pub fn enable_weather(&mut self, arg: i32) {
        self.0 = arg != 0;
    }
}

/// §3.4(b)'s `0xC2F00000` stored into `Frame + 0x3C` for a weather object
/// without `properties & 8`.
pub const WEATHER_Z: f32 = -120.0;

/// `GameSky::CalcFrame(frame, heading, rotation)` (§3.4(a)): the QUATERNION
/// only — `heading != 0` → `Frame::set_heading(heading)`; `rotation != 0` →
/// `Frame::grotate(0, −rotation·π/180, 0)`, the degree scale a DOUBLE.
pub fn calc_frame(frame: &mut ac_types::Frame, heading: f32, rotation: f32) {
    if heading != 0.0 {
        frame.set_heading(heading);
    }
    if rotation != 0.0 {
        let y = (-f64::from(rotation) * (std::f64::consts::PI / 180.0)) as f32;
        frame.grotate(ac_types::frame::Vec3::new(0.0, y, 0.0));
    }
}

// -------------------------------------------------------------------------------------
// §3.6.2 the texture velocities
// -------------------------------------------------------------------------------------

/// `GfxVelocityDesc` (§3.6.2), 0x14 bytes: the GfxObj, texture units per
/// second, and the accumulated offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GfxVelocityDesc {
    pub id: DataId,
    pub offset: [f32; 2],
    pub total: [f32; 2],
}

/// `CPhysics::texture_velocity_gids` (§3.6.2): process-wide, keyed by GfxObj
/// DataId — not by object, not by part.
#[derive(Debug, Clone, Default)]
pub struct GfxVelocities {
    pub descs: Vec<GfxVelocityDesc>,
}

impl GfxVelocities {
    /// `CPhysics::AddGfxVelocity(id, u, v)`: an existing entry's `offset` is
    /// overwritten and its `total` kept; `(0, 0)` deletes it (swap-with-last);
    /// a new id appends with `total` zero.
    pub fn add(&mut self, id: DataId, u: f32, v: f32) {
        if let Some(i) = self.descs.iter().position(|d| d.id == id) {
            if u == 0.0 && v == 0.0 {
                self.descs.swap_remove(i);
            } else {
                self.descs[i].offset = [u, v];
            }
        } else if u != 0.0 || v != 0.0 {
            self.descs.push(GfxVelocityDesc {
                id,
                offset: [u, v],
                total: [0.0, 0.0],
            });
        }
    }

    /// `CPhysics::UpdateTexVelocity((float)dt)` — run by the physics sweep, so
    /// only on a frame whose `delta >= MIN_QUANTUM` (`physics/frame.md` §3.4),
    /// with that full delta. `using(id)` is `DBCache::GetIfUsing`: a GfxObj no
    /// live object holds drops out (swap-with-last, then `continue` — the entry
    /// swapped in waits for the next sweep). The wrap is LAGGING and one-sided:
    /// the `−1.0` lands on the step after `total >= 1.0`, and nothing tests 0.
    pub fn update(&mut self, dt: f32, using: impl Fn(DataId) -> bool) {
        let mut i = 0;
        while i < self.descs.len() {
            if !using(self.descs[i].id) {
                self.descs.swap_remove(i);
                i += 1;
                continue;
            }
            let d = &mut self.descs[i];
            let mut du = dt * d.offset[0];
            if d.total[0] >= 1.0 {
                du -= 1.0;
            }
            let mut dv = dt * d.offset[1];
            if d.total[1] >= 1.0 {
                dv -= 1.0;
            }
            d.total[0] += du;
            d.total[1] += dv;
            i += 1;
        }
    }

    /// `MeshBuffer::m_vUVDelta` for a GfxObj (`CGfxObj::TexVelocity` wrote it,
    /// `m_bUseUVAnimation` set), or `None` when no entry names it.
    pub fn delta(&self, id: DataId) -> Option<[f32; 2]> {
        self.descs.iter().find(|d| d.id == id).map(|d| d.total)
    }
}

// -------------------------------------------------------------------------------------
// LScape::UseTime — `render/lighting.md` §3.9's order
// -------------------------------------------------------------------------------------

/// What one `LScape::UseTime` produced besides the sky objects (§3.7, §3.9).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LScapeTick {
    /// `LScape::set_landscape_lighting`'s four stored values — floored by
    /// `min_ambient`, or the `m_fAlwaysDaylight` re-fetch — when the 15 s light
    /// tick ran this frame.
    pub lighting: Option<Lighting>,
    /// When the 0.8 s tick ran: `GetWorldFog`'s answer (`None` = it refused).
    pub fog: Option<Option<WorldFog>>,
}

/// `LScape`'s seven admin-override globals (`render/sky.md` §3.10.2) — BSS zero at load;
/// only `0xEA60`'s fog arms write them (`net/messages-inbound.md` §3.23). Colours are the
/// `RGBAUnion` dword's four bytes as `[r, g, b, a]`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AdminOverride {
    /// `m_override_enabled`.
    pub enabled: bool,
    pub ambient_level: f32,
    pub ambient_color: [u8; 4],
    /// `m_override_fog_min` — 0 in every arm.
    pub fog_min: f32,
    pub fog_max: f32,
    pub fog_color: [u8; 4],
    /// `m_override_transition` — ONE `t`, advanced `+0.04f` by both blend blocks.
    pub transition: f32,
}

/// One arm of `CPlayerSystem::Handle_Admin__Environs(v)` (`net/messages-inbound.md` §3.23).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AdminEnviron {
    /// `v` 0–6 or 9999: the seven globals (transition and fog min always 0) and
    /// `ClientUISystem::m_bRadarBlank`.
    Fog {
        over: AdminOverride,
        radar_blank: bool,
    },
    /// `0x65 ≤ v ≤ 0x7C` with a table slot: `PlaySoundFromCenter(sound_type, UI table)`.
    Sound { sound_type: u32 },
    /// `0x73`, `0x74`, `0x7C`: in the sound range, nothing plays.
    SoundSilent,
    /// Every other `v` (signed): nothing written, nothing played.
    Nothing,
}

/// `0xAARRGGBB` → `[r, g, b, a]`.
fn rgba(d: u32) -> [u8; 4] {
    [(d >> 16) as u8, (d >> 8) as u8, d as u8, (d >> 24) as u8]
}

/// §3.23's handler, every arm: the fog table (ambient level / colour, fog max / colour,
/// radar) and the sound arms' `SoundType` (`v + 0x11` for `0x65`–`0x72`, `v + 0x0F` for
/// `0x75`–`0x7B`). `v` is compared SIGNED.
pub fn admin_environ(v: i32) -> AdminEnviron {
    let fog = |level: f32, amb: u32, max: f32, fog: u32, radar_blank: bool| AdminEnviron::Fog {
        over: AdminOverride {
            enabled: true,
            ambient_level: level,
            ambient_color: rgba(amb),
            fog_min: 0.0,
            fog_max: max,
            fog_color: rgba(fog),
            transition: 0.0,
        },
        radar_blank,
    };
    match v {
        0 => AdminEnviron::Fog {
            over: AdminOverride::default(),
            radar_blank: false,
        },
        1 => fog(0.4, 0x6496_0000, 50.0, 0x6496_0000, false),
        2 => fog(0.3, 0x6432_0096, 50.0, 0x6432_0096, false),
        3 => fog(0.4, 0x6464_6464, 30.0, 0x6464_6464, false),
        4 => fog(0.3, 0x641E_6400, 50.0, 0x641E_6400, false),
        5 => fog(0.8, 0x6496_9696, 40.0, 0x6400_0000, false),
        6 => fog(0.8, 0x6496_9696, 40.0, 0x6400_0000, true),
        9999 => fog(0.4, 0x3264_6464, 30.0, 0x6464_6464, false),
        0x65..=0x72 => AdminEnviron::Sound {
            sound_type: v as u32 + 0x11,
        },
        0x75..=0x7B => AdminEnviron::Sound {
            sound_type: v as u32 + 0x0F,
        },
        0x73 | 0x74 | 0x7C => AdminEnviron::SoundSilent,
        _ => AdminEnviron::Nothing,
    }
}

/// One byte of the blend (`render/sky.md` §3.10.2): `FILD c`, `FILD (c − o)`, `FMUL t`,
/// `FSUBP`, `__ftol2` — `trunc(c − (c − o)·t)`.
fn blend_byte(c: u8, o: u8, t: f32) -> u8 {
    let (c, o) = (f64::from(c), f64::from(o));
    (c - (c - o) * f64::from(t)).trunc() as u8
}

/// `GameTime` + `LScape::UseTime` (`render/lighting.md` §3.9, A·R147).
#[derive(Debug, Clone, Default)]
pub struct LScapeTime {
    pub clock: GameClock,
    /// `SkyDesc::present_day_group` — `CalcDayGroup`, GameSky's first act,
    /// every frame.
    pub present_day_group: u32,
    /// `LScape::sky`.
    pub sky: GameSky,
    /// `LScape::next_tick` / `next_light_tick` — BSS doubles, 0.0 at load, so
    /// both are due on the first qualifying frame (§3.9 point 4).
    next_tick: f64,
    next_light_tick: f64,
    /// `LScape::m_fAlwaysDaylight` — false at load; one writer, [`Self::set_day`].
    pub always_daylight: bool,
    /// The admin override (`render/sky.md` §3.10.2, item SN4).
    pub admin: AdminOverride,
}

impl LScapeTime {
    /// One frame of `SmartBox::UseTime`'s tail (§3.9): `GameTime::UseTime`
    /// (the clock, first), then `LScape::UseTime` — nothing until the table has
    /// a viewer cell (`loaded`); `GameSky::UseTime` every frame, unthrottled;
    /// then, on `next_tick <= cur_time`, the fog block with the light tick
    /// NESTED inside it on `next_light_tick < cur_time`.
    pub fn use_time(
        &mut self,
        gt: &GameTime,
        sky: Option<&SkyDesc>,
        cur_time: f64,
        loaded: bool,
        weather_enabled: bool,
        fog_enabled: bool,
    ) -> LScapeTick {
        self.clock.use_time(gt, cur_time);
        let mut out = LScapeTick::default();
        if !loaded {
            return out;
        }
        let Some(sky) = sky else {
            return out;
        };
        // `GameSky::UseTime`: `CalcDayGroup` first, then `t`, `GetSky`, the
        // objects (§3.6). `LScape::UseTime` runs only under the clock's null
        // test, so `t` is always this frame's `present_time_of_day`.
        self.present_day_group = calc_present_day_group(
            self.clock.current_year,
            self.clock.current_day,
            gt.days_per_year,
            sky.day_groups.len(),
        );
        let t = self.clock.present_time_of_day;
        let group = sky.day_groups.get(self.present_day_group as usize);
        self.sky.use_time(group, t, weather_enabled);
        let t0 = cur_time;
        if self.next_tick <= cur_time {
            self.next_tick = sky.tick_size + cur_time;
            if self.next_light_tick < cur_time {
                out.lighting = group.map(|g| self.landscape_lighting(g, t));
                self.next_light_tick = sky.light_tick_size + t0;
            }
            let mut fog = group.and_then(|g| get_world_fog(g, t));
            // §3.10.2's fog block: only with `m_fFogEnabled` and a `GetWorldFog` answer.
            if fog_enabled {
                if let Some(f) = fog.as_mut() {
                    self.blend_fog(f);
                }
            }
            out.fog = Some(fog);
        }
        out
    }

    /// The light tick's feed (§3.7): `GetLighting`, the `min_ambient` floor on
    /// the level, the weather-override blend (skipped: `m_override_enabled` is
    /// BSS zero, §3.10), then `set_landscape_lighting`'s store — which, with
    /// `m_fAlwaysDaylight`, re-fetches `GetLighting(0.5f)` and floors it again.
    /// A group with no rows answers `Lighting::FALLBACK` (level 0.3, above the
    /// floor).
    fn landscape_lighting(&mut self, group: &DayGroup, t: f32) -> Lighting {
        let floor = |mut l: Lighting| {
            if l.amb_level < MIN_AMBIENT {
                l.amb_level = MIN_AMBIENT;
            }
            l
        };
        let mut l = floor(get_lighting(group, t));
        // §3.10.2's light block, after the floor and before the store — whose
        // `m_fAlwaysDaylight` re-fetch replaces it (the `t` still advanced).
        self.blend_light(&mut l);
        if self.always_daylight {
            floor(get_lighting(group, 0.5))
        } else {
            l
        }
    }

    /// §3.10.2's light block: with the override on, `t ≥ 1` takes the override's level and
    /// colour; else each lerps from the DAY's value by `t` and `t += 0.04f`. The alpha
    /// byte is blended too in retail; this client's `Lighting` carries no alpha and what
    /// reads it is UNKNOWN (§3.10.2), so only r, g, b are kept.
    fn blend_light(&mut self, l: &mut Lighting) {
        let o = self.admin;
        if !o.enabled {
            return;
        }
        let t = o.transition;
        if t >= 1.0 {
            l.amb_level = o.ambient_level;
            l.amb_color = [o.ambient_color[0], o.ambient_color[1], o.ambient_color[2]];
        } else {
            l.amb_level = (f64::from(l.amb_level)
                - f64::from(l.amb_level - o.ambient_level) * f64::from(t))
                as f32;
            for i in 0..3 {
                l.amb_color[i] = blend_byte(l.amb_color[i], o.ambient_color[i], t);
            }
            self.admin.transition = t + 0.04f32;
        }
    }

    /// §3.10.2's fog block — the same shape over min, max and the colour.
    fn blend_fog(&mut self, f: &mut WorldFog) {
        let o = self.admin;
        if !o.enabled {
            return;
        }
        let t = o.transition;
        if t >= 1.0 {
            f.start = o.fog_min;
            f.end = o.fog_max;
            f.color = [o.fog_color[0], o.fog_color[1], o.fog_color[2]];
        } else {
            let lerp = |d: f32, o: f32| (f64::from(d) - f64::from(d - o) * f64::from(t)) as f32;
            f.start = lerp(f.start, o.fog_min);
            f.end = lerp(f.end, o.fog_max);
            for i in 0..3 {
                f.color[i] = blend_byte(f.color[i], o.fog_color[i], t);
            }
            self.admin.transition = t + 0.04f32;
        }
    }

    /// `LScape::SetDay(int)` (§3.7): `m_fAlwaysDaylight = (arg != 0)`, then both
    /// tick clocks zeroed so both are due on the very next frame. Its one caller
    /// is the `day` console command (`ClientCommunicationSystem::DoDay`).
    pub fn set_day(&mut self, on: bool) {
        self.always_daylight = on;
        self.next_tick = 0.0;
        self.next_light_tick = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::region::{Season, SkyObjectReplace, TimeOfDay};

    /// `dat/region.md` §3.4's calendar as retail ships it: 7620 s days, 360 a year,
    /// P.Y. 10 at zero, 3600 s into the year at zero.
    fn calendar() -> GameTime {
        GameTime {
            zero_time_of_year: 3600.0,
            zero_year: 10,
            day_length: 7620.0,
            days_per_year: 360,
            year_spec: "P.Y.".into(),
            times_of_day: vec![
                TimeOfDay {
                    begin: 0.0,
                    is_night: 1,
                    name: "a".into(),
                },
                TimeOfDay {
                    begin: 0.3125,
                    is_night: 0,
                    name: "b".into(),
                },
                TimeOfDay {
                    begin: 0.5,
                    is_night: 0,
                    name: "c".into(),
                },
            ],
            week_days: vec![],
            seasons: vec![
                Season {
                    begin: 0,
                    name: "s0".into(),
                },
                Season {
                    begin: 210,
                    name: "Leafcull".into(),
                },
            ],
        }
    }

    /// §3.8's worked row: header `m_time` 536652838.30319494 → P.Y. 205, day 227,
    /// Leafcull, `present_time_of_day` 0.35411, and §3.5's hash → group 0.
    #[test]
    fn the_worked_clock_row() {
        let gt = calendar();
        let mut c = GameClock::default();
        c.use_time(&gt, 536_652_838.303_194_94);
        assert_eq!(c.current_year, 205);
        assert_eq!(c.current_day, 227);
        assert_eq!(c.current_season, Some(1));
        assert!(
            (c.present_time_of_day - 0.35411).abs() < 5e-6,
            "{}",
            c.present_time_of_day
        );
        assert_eq!(c.current_time_of_day, Some(1));
        assert_eq!(calc_present_day_group(205, 227, 360, 20), 0);
    }

    /// The day rolls over at `present_time_of_day >= 1.0` on the end-of-day
    /// event, and not before.
    #[test]
    fn the_day_rolls_on_its_last_event() {
        let gt = calendar();
        let mut c = GameClock::default();
        c.use_time(&gt, 0.0);
        let day = c.current_day;
        let begin = c.time_of_day_begin;
        c.use_time(&gt, begin + 7619.0);
        assert_eq!(c.current_day, day);
        c.use_time(&gt, begin + 7621.0);
        assert_eq!(c.current_day, day + 1);
        assert!(c.present_time_of_day < 0.001);
    }

    fn row(begin: f32, amb: f32, fog: i32) -> SkyTimeOfDay {
        SkyTimeOfDay {
            begin,
            dir_bright: 0.5,
            dir_heading: 90.0,
            dir_pitch: 0.0,
            dir_color: 0xFF10_2030,
            amb_bright: amb,
            amb_color: 0xFFFF_FFFF,
            min_world_fog: 0.0,
            max_world_fog: 400.0,
            world_fog_color: 0xFF00_0000,
            world_fog: fog,
            replacements: vec![],
        }
    }

    #[test]
    fn the_bracket_wraps_to_row_zero_over_one_minus_begin() {
        let rows = vec![row(0.0, 0.1, 1), row(0.5, 0.2, 1), row(0.999, 0.3, 1)];
        assert_eq!(get_time_of_day(&rows, 0.25), Some((0, 1, 0.5)));
        let (lo, hi, frac) = get_time_of_day(&rows, 0.9995).unwrap();
        assert_eq!((lo, hi), (2, 0));
        assert!((frac - 0.5).abs() < 1e-3);
        assert_eq!(get_time_of_day(&[], 0.5), None);
    }

    #[test]
    fn channels_truncate_and_blue_is_byte_zero() {
        assert_eq!(rgb_of(0xFF3C_3C50), [60, 60, 80]);
        // 10 + (11 − 10) · 0.99 = 10.99 → 10, not 11.
        assert_eq!(lerp_channel(10, 11, 0.99), 10);
    }

    #[test]
    fn fog_refuses_unless_both_rows_carry_it() {
        let mut g = DayGroup {
            chance_of_occur: 5.0,
            day_name: "x".into(),
            sky_objects: vec![],
            sky_times: vec![row(0.0, 0.1, 1), row(0.5, 0.2, 0)],
        };
        assert!(get_world_fog(&g, 0.25).is_none());
        g.sky_times[1].world_fog = 1;
        assert!(get_world_fog(&g, 0.25).is_some());
        g.sky_times.clear();
        assert!(get_world_fog(&g, 0.25).is_none());
        assert_eq!(get_lighting(&g, 0.25), Lighting::FALLBACK);
    }

    #[test]
    fn replacements_lerp_only_where_both_rows_gate_in() {
        let rep = |lum: f32, tr: f32| SkyObjectReplace {
            object_index: 0,
            gfx_obj_id: None,
            rotate: 270.0,
            transparent: tr,
            luminosity: lum,
            max_bright: -1.0,
        };
        let mut lo = row(0.0, 0.1, 1);
        lo.replacements = vec![rep(10.0, 0.0)];
        let mut hi = row(0.5, 0.2, 1);
        hi.replacements = vec![rep(30.0, -1.0)];
        let g = DayGroup {
            chance_of_occur: 5.0,
            day_name: "x".into(),
            sky_objects: vec![ac_dat::region::SkyObject {
                begin_time: 0.0,
                end_time: 0.0,
                begin_angle: 0.0,
                end_angle: 0.0,
                tex_velocity: [0.0; 2],
                default_gfx_object: Some(DataId::new(0x0100_15EE)),
                default_pes_object: None,
                properties: 0,
            }],
            sky_times: vec![lo, hi],
        };
        let s = get_sky(&g, 0.25);
        assert_eq!(s[0].heading, 270.0);
        assert!((s[0].luminosity - 20.0).abs() < 1e-5);
        // `transparent` passes on the low row only: left at −1.
        assert_eq!(s[0].transparent, -1.0);
        assert_eq!(s[0].max_bright, -1.0);
    }

    /// §3.6.1 gate (b): a translucency of exactly 1.0f NoDraws the part and
    /// leaves the field; anything else clears the bit. `100 × 0.01f` is 1.0f.
    #[test]
    fn a_full_translucency_is_nodraw_and_keeps_the_field() {
        let mut p = PartTerms::DEFAULT;
        p.set_translucency(70.0 * SKY_PERCENT, 0.0);
        assert!(!p.no_draw);
        assert!((p.translucency - 0.7).abs() < 1e-6);
        assert!(p.has_material());
        assert_eq!(100.0_f32 * SKY_PERCENT, 1.0);
        p.set_translucency(100.0 * SKY_PERCENT, 0.0);
        assert!(p.no_draw);
        assert!(
            (p.translucency - 0.7).abs() < 1e-6,
            "the field is untouched"
        );
        p.set_translucency(0.0, 0.0);
        assert!(!p.no_draw);
        assert!(!p.has_material(), "back at 0/1/0: the shared material");
        // The object's floor at `translucencyOriginal`.
        p.set_translucency(0.1, 0.25);
        assert_eq!(p.translucency, 0.25);
    }

    /// §3.6.2 / §3.11.1: the cloud dish at (−0.013, +0.013) has scrolled
    /// (−0.130, +0.130) after 10 s of 1/30 s sweeps, to within one quantum.
    #[test]
    fn the_dish_scrolls_its_worked_offset_in_ten_seconds() {
        let dish = DataId::new(0x0100_4C36);
        let mut v = GfxVelocities::default();
        v.add(dish, -0.013, 0.013);
        for _ in 0..300 {
            v.update((1.0_f64 / 30.0) as f32, |_| true);
        }
        let [u, w] = v.delta(dish).unwrap();
        assert!((u + 0.130).abs() < 4.3e-4, "{u}");
        assert!((w - 0.130).abs() < 4.3e-4, "{w}");
        // Re-issuing the velocity keeps the total; (0, 0) deletes the entry.
        v.add(dish, -0.013, 0.013);
        assert_eq!(v.delta(dish), Some([u, w]));
        v.add(dish, 0.0, 0.0);
        assert_eq!(v.delta(dish), None);
    }

    /// §3.6.2: the wrap is lagging and one-sided — the −1 lands on the step
    /// AFTER `total >= 1.0`, and a negative total is never wrapped.
    #[test]
    fn the_wrap_lags_by_one_step_and_only_tests_one() {
        let g = DataId::new(0x0100_0001);
        let mut v = GfxVelocities::default();
        v.add(g, -0.5, 0.5);
        v.update(2.0, |_| true); // total (−1.0, 1.0)
        assert_eq!(v.delta(g), Some([-1.0, 1.0]));
        v.update(0.2, |_| true); // v: 1.0 ≥ 1 → 0.1 − 1; u keeps falling
        let [u, w] = v.delta(g).unwrap();
        assert!((u + 1.1).abs() < 1e-6 && (w - 0.1).abs() < 1e-6, "{u} {w}");
        // A GfxObj no live object holds drops out.
        v.update(0.2, |_| false);
        assert_eq!(v.delta(g), None);
    }

    /// §3.4(a): `CalcFrame` writes the quaternion only — a heading is a yaw
    /// about global z, a rotation a global rotate about −y.
    #[test]
    fn calc_frame_yaws_then_rotates_about_minus_y() {
        let mut f = ac_types::Frame::IDENTITY;
        calc_frame(&mut f, 0.0, 90.0);
        // +x (the sun quad's side) goes to +z: rising in the x–z plane.
        let x = f.local_to_global_vec(ac_types::frame::Vec3::X);
        assert!((x.z - 1.0).abs() < 1e-5 && x.x.abs() < 1e-5, "{x:?}");
        assert_eq!(f.origin, ac_types::frame::Vec3::ZERO);
        let mut h = ac_types::Frame::IDENTITY;
        calc_frame(&mut h, 270.0, 0.0);
        assert!((h.heading() - 270.0).abs() < 1e-3, "{}", h.heading());
    }

    fn sky_object(did: u32, begin: f32, end: f32, props: u32) -> ac_dat::region::SkyObject {
        ac_dat::region::SkyObject {
            begin_time: begin,
            end_time: end,
            begin_angle: -20.0,
            end_angle: 190.0,
            tex_velocity: [0.0; 2],
            default_gfx_object: Some(DataId::new(did)),
            default_pes_object: None,
            properties: props,
        }
    }

    /// §3.6/§3.4: the window materialises and retires objects; a weather
    /// object is never made with weather off; pass 0 skips `properties & 1`.
    #[test]
    fn objects_follow_the_window_and_the_weather_switch() {
        let g = DayGroup {
            chance_of_occur: 5.0,
            day_name: "x".into(),
            sky_objects: vec![
                sky_object(0x0100_15EE, 0.0, 0.0, 0),
                sky_object(0x0100_1348, 0.16, 0.94, 0),
                sky_object(0x0100_4C44, 0.0, 0.0, 5),
            ],
            sky_times: vec![row(0.0, 0.4, 1)],
        };
        let mut s = GameSky::default();
        s.use_time(Some(&g), 0.05, false);
        assert!(s.objects[0].is_some());
        assert!(s.objects[1].is_none(), "the sun is out at 0.05");
        assert!(s.objects[2].is_none(), "weather off: never made");
        let box_serial = s.objects[0].as_ref().unwrap().serial;
        s.use_time(Some(&g), 0.5, false);
        assert!(s.objects[1].is_some(), "the sun is up");
        assert_eq!(s.objects[0].as_ref().unwrap().serial, box_serial, "kept");
        s.use_time(Some(&g), 0.5, true);
        assert!(s.objects[2].is_some(), "weather on: made");
        assert_eq!(s.pass0(true, false).count(), 2, "props & 1 is pass 1's");
    }

    fn sky_desc() -> SkyDesc {
        SkyDesc {
            tick_size: 0.8,
            light_tick_size: 15.0,
            day_groups: vec![DayGroup {
                chance_of_occur: 5.0,
                day_name: "x".into(),
                sky_objects: vec![],
                sky_times: vec![row(0.0, 0.1, 1), row(0.5, 0.3, 1)],
            }],
        }
    }

    /// `render/lighting.md` §3.9: nothing before a viewer cell; both clocks
    /// due on the first frame; the fog every 0.8 s; the light tick NESTED — due
    /// at 115.0 but not run until the next 0.8 s tick; `min_ambient` floors the
    /// level; `SetDay` re-arms both.
    #[test]
    fn the_light_tick_nests_inside_the_fog_tick() {
        let gt = calendar();
        let sky = sky_desc();
        let mut l = LScapeTime::default();
        let none = l.use_time(&gt, Some(&sky), 99.0, false, false, true);
        assert_eq!(none, LScapeTick::default(), "no viewer cell yet");
        let first = l.use_time(&gt, Some(&sky), 100.0, true, false, true);
        assert!(first.lighting.is_some() && first.fog.is_some());
        let t = l.clock.present_time_of_day;
        let want = get_lighting(&sky.day_groups[0], t)
            .amb_level
            .max(MIN_AMBIENT);
        assert_eq!(first.lighting.unwrap().amb_level, want);
        // A level under 0.2 is floored to `min_ambient`, at any `t`.
        let mut flat = sky_desc();
        for r in &mut flat.day_groups[0].sky_times {
            r.amb_bright = 0.1;
        }
        let floored = LScapeTime::default().use_time(&gt, Some(&flat), 100.0, true, false, true);
        assert_eq!(floored.lighting.unwrap().amb_level, MIN_AMBIENT);
        assert_eq!(
            l.use_time(&gt, Some(&sky), 100.5, true, false, true),
            LScapeTick::default()
        );
        let fog_only = l.use_time(&gt, Some(&sky), 100.8, true, false, true);
        assert!(fog_only.fog.is_some() && fog_only.lighting.is_none());
        let at_due = l.use_time(&gt, Some(&sky), 115.0, true, false, true);
        assert!(
            at_due.fog.is_some() && at_due.lighting.is_none(),
            "strict <"
        );
        assert_eq!(
            l.use_time(&gt, Some(&sky), 115.1, true, false, true),
            LScapeTick::default()
        );
        let both = l.use_time(&gt, Some(&sky), 115.8, true, false, true);
        assert!(both.fog.is_some() && both.lighting.is_some());
        l.set_day(true);
        let day = l.use_time(&gt, Some(&sky), 116.0, true, false, true);
        assert!(day.lighting.is_some(), "SetDay zeroed both clocks");
        // `GetLighting(0.5f)`: row 1's level exactly.
        assert!((day.lighting.unwrap().amb_level - 0.3).abs() < 1e-6);
    }
}

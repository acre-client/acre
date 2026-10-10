//! The pure laws of `audio/sound.md` §3.3–§3.5: the row pick, the probability gate, the
//! distance law and its whole-dB conversion, the pan, and DirectSound's volume/pan → the
//! two channel gains. No state, no device.

/// `VOL_MIN_DIST` — the 5 m knee (§3.5.2).
pub const VOL_MIN_DIST: f32 = 5.0;
/// `VOL_MIN` — the −50 dB floor; quieter plays are dropped (§3.5.2).
pub const VOL_MIN: i32 = -50;
/// The ln → dB chain's factor (§3.5.2): `dB = ceil(ln(g) · INV_LOG_OF_2 · 6.0206)`.
pub const DB_PER_DOUBLING: f64 = 6.0206;
/// `SoundBuf::Play`'s ±15 pan clamp (§3.5.3).
pub const PAN_MAX: i32 = 15;
/// `Random::rand`'s upper clamp — `u < 1` always (§3.3): 0.99999988 = `1 − 2⁻²³`.
pub const ROLL_MAX: f32 = 1.0 - f32::EPSILON;

/// §3.3 step 2: `i = trunc(u · (n − 1))`, `i ≥ n` → nothing. With `u < 1` the last row of
/// a list is never picked (and `n = 1` always picks row 0).
pub fn pick_row(u: f32, n: usize) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let i = (u * (n as u32 - 1) as f32) as usize;
    (i < n).then_some(i)
}

/// `SoundManager::PlayProbability` (§3.5.1): `rand() · (1/32767) < p` with the C runtime's
/// `rand()` in `0..=32767` — so `p = 1.0` fails once in 32,768 and `p = 0` never plays.
pub fn play_probability(crt_rand: u32, p: f32) -> bool {
    (crt_rand as f32) * (1.0 / 32767.0) < p
}

/// §3.5.2's `GetAttenuation(dist, vol, is_ambient)` result.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Attenuation {
    /// Play at this whole dB (≤ 0).
    Play { db: i32, gain: f32, raw_db: f64 },
    /// `g ≤ 0` (a zero pref or volume) — dropped.
    Silent { gain: f32 },
    /// Below −50 dB after the ceil — dropped.
    BelowFloor { gain: f32, raw_db: f64 },
}

/// `SoundManager::GetAttenuation` (§3.5.2): full volume inside 5 m, `25·vol/d²` beyond,
/// clamped to 1, times the effect or ambient pref; the ceil of `20·log10 g` (by the ln
/// chain); dropped below −50 dB. `pref` is the caller's choice of
/// `effect_sound_volume` / `ambient_sound_volume`.
pub fn attenuation(dist: f32, vol: f32, pref: f32) -> Attenuation {
    let mut g = if dist < VOL_MIN_DIST {
        vol
    } else {
        VOL_MIN_DIST * VOL_MIN_DIST * vol / (dist * dist)
    };
    g = g.min(1.0);
    g *= pref;
    if g.is_nan() || g <= 0.0 {
        return Attenuation::Silent { gain: g };
    }
    let raw_db = f64::from(g).ln() * (1.0 / std::f64::consts::LN_2) * DB_PER_DOUBLING;
    let db = raw_db.ceil() as i32;
    if db < VOL_MIN {
        return Attenuation::BelowFloor { gain: g, raw_db };
    }
    Attenuation::Play {
        db,
        gain: g,
        raw_db,
    }
}

/// §3.5.3's pan, whole dB: 0 in Mono (`SoundFeatures = 1`) or inside the 5 m dead zone
/// (`trunc(dist) ≥ 5` pans); else `trunc(−15 · sin Δ)` with `Δ = fmod(bearing(source →
/// listener) − listener heading, 360)` folded above 180. Compass degrees throughout.
pub fn pan(features: u32, dist: f32, bearing_to_listener: f32, listener_heading: f32) -> i32 {
    if features == 1 {
        return 0;
    }
    // `fmod` keeps the sign of the dividend.
    let mut delta = (bearing_to_listener - listener_heading) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    }
    if dist.trunc() >= VOL_MIN_DIST {
        (-15.0 * (delta * std::f32::consts::PI / 180.0).sin()) as i32
    } else {
        0
    }
}

/// DirectSound's volume and pan as the two channel gains (§3.5.3's last paragraph):
/// `gain = 10^(dB/20)`; `SoundBuf::Play` clamps pan to ±15; `pan > 0` attenuates the LEFT
/// channel by `pan` dB, `pan < 0` the right.
pub fn channel_gains(db: i32, pan: i32) -> (f32, f32) {
    let g = 10f32.powf(db as f32 / 20.0);
    let pan = pan.clamp(-PAN_MAX, PAN_MAX);
    let (mut l, mut r) = (g, g);
    if pan > 0 {
        l *= 10f32.powf(-(pan as f32) / 20.0);
    } else if pan < 0 {
        r *= 10f32.powf(pan as f32 / 20.0);
    }
    (l, r)
}

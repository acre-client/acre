//! The ambient layer — `audio/sound.md` §3.6 (`Ambient.obj`): the region's intermittent and
//! continuous sounds, rebuilt at every cell change and played off a time-ordered queue.
//!
//! **Data** (§3.6.1, `dat/region.md` §3.5): the region's 37 `AmbientSTBDesc {stb_id,
//! sounds[]}`, each sound `{stype, volume, base_chance, min_rate, max_rate}`, continuous iff
//! `base_chance == 0`; `min_rate` / `max_rate` are SECONDS between tries. Each `(desc, index)`
//! becomes one [`AmbientSound`] the first time a cell offers it; the list only grows.
//!
//! **The rebuild** (§3.6.2, `world/crossing.md` §1.7 steps 21–24) is driven by the caller:
//! [`Ambient::init_sounds`], then — only outdoors or `seen_outside` — one
//! [`Ambient::add_sound`] per land cell of the nine full-detail blocks, then
//! [`Ambient::update_play_queue`] and [`Ambient::release_sound_tables`].
//! **The schedule** (§3.6.3) is [`Ambient::use_time`], every frame.
//!
//! A "loop" is a retrigger: nothing here loops a buffer; a continuous sound is its Wave
//! replayed from the start every `min_rate` seconds as a new voice (§3.6.3).

use ac_dat::region::AmbientStb;
use ac_types::{Frame, Position};
use glam::Vec3;

use crate::manager::{Play, Records, SoundManager};
use crate::rng::Roll;

/// `Ambient::ambient_sound_min_dist` — 20 m (squared 400) (§3.6.1).
pub const MIN_DIST_SQ: f32 = 400.0;
/// `Ambient::ambient_sound_max_dist` — 120 m (squared 14,400).
pub const MAX_DIST_SQ: f32 = 14_400.0;
/// `Ambient::ambient_sound_min_vol` — a continuous sound below it cannot be heard.
pub const MIN_VOL: f32 = 0.03;
/// `DIR_ANGLE_IN_RAD` (ambient.cpp's copy) — π/8.
pub const DIR_ANGLE: f32 = std::f32::consts::PI / 8.0;
/// The in-block radius `min_dist · 0.5` = 10 m; the horizontal test `min_dist_sq · 0.5`.
pub const IN_BLOCK_RADIUS: f32 = 10.0;
pub const IN_BLOCK_SQ: f32 = MIN_DIST_SQ * 0.5;
/// The in-block near edge `VOL_MIN_DIST − 1` = 4 m.
pub const IN_BLOCK_NEAR: f32 = 4.0;
/// `F_EPSILON`.
pub const F_EPSILON: f32 = 0.0002;

/// `CalcDir`'s answer (§3.6.2): a compass octant, or the viewer's own block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
    NW,
    InViewerBlock,
}

impl Dir {
    pub const COMPASS: [Dir; 8] = [
        Dir::N,
        Dir::NE,
        Dir::E,
        Dir::SE,
        Dir::S,
        Dir::SW,
        Dir::W,
        Dir::NW,
    ];

    /// `LandDefs::heading` — compass radians: N 0, NE π/4, E π/2 … NW 7π/4.
    pub fn heading(self) -> f32 {
        let q = std::f32::consts::FRAC_PI_4;
        match self {
            Dir::N | Dir::InViewerBlock => 0.0,
            Dir::NE => q,
            Dir::E => 2.0 * q,
            Dir::SE => 3.0 * q,
            Dir::S => 4.0 * q,
            Dir::SW => 5.0 * q,
            Dir::W => 6.0 * q,
            Dir::NW => 7.0 * q,
        }
    }
}

/// `CalcWeight(off)` (§3.6.2): 1 inside 20 m, `400 / d²` out to 120 m, 0 beyond.
pub fn calc_weight(off: Vec3) -> f32 {
    let d2 = off.length_squared();
    if d2 > MAX_DIST_SQ {
        0.0
    } else if d2 <= MIN_DIST_SQ {
        1.0
    } else {
        MIN_DIST_SQ / d2
    }
}

/// `CalcDir(off)` (§3.6.2): horizontal `d² < 200` → the viewer's block; else, x east and y
/// north, `|x| < F_EPSILON` or `|y|/|x| > 2` → N / S; else `|y| < F_EPSILON` or
/// `|x|/|y| > 2` → E / W; else the diagonal quadrant.
pub fn calc_dir(off: Vec3) -> Dir {
    let (x, y) = (off.x, off.y);
    if x * x + y * y < IN_BLOCK_SQ {
        return Dir::InViewerBlock;
    }
    if x.abs() < F_EPSILON || y.abs() / x.abs() > 2.0 {
        return if y >= 0.0 { Dir::N } else { Dir::S };
    }
    if y.abs() < F_EPSILON || x.abs() / y.abs() > 2.0 {
        return if x >= 0.0 { Dir::E } else { Dir::W };
    }
    match (x >= 0.0, y >= 0.0) {
        (true, true) => Dir::NE,
        (false, true) => Dir::NW,
        (true, false) => Dir::SE,
        (false, false) => Dir::SW,
    }
}

/// One `{direction, min_dist, max_dist}` of an Intermit (up to 8).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundDir {
    pub dir: Dir,
    pub min: f32,
    pub max: f32,
}

/// `IntermitSound` / `ConstantSound`'s own fields.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Intermit {
        play_chance: f32,
        dirs: Vec<SoundDir>,
    },
    Constant {
        current_volume: f32,
    },
}

/// One `AmbientSound` (§3.6.1): a `(desc, index)` pair.
#[derive(Debug, Clone, PartialEq)]
pub struct AmbientSound {
    pub desc: usize,
    pub index: usize,
    pub sound_count: f32,
    pub kind: Kind,
    pub on_queue: bool,
    /// The queue's due time while `on_queue`.
    pub due: f64,
}

/// A desc's own state: `play_count`, its STABLE (`InitSoundTable`), `stb_not_found`.
#[derive(Debug, Clone, Default)]
pub struct DescState {
    pub stb_id: u32,
    pub play_count: u32,
    pub table_loaded: bool,
    pub stb_not_found: bool,
}

/// What one `Play` did — for the caller's log.
#[derive(Debug, Clone)]
pub struct AmbientPlay {
    pub sound: usize,
    pub desc: usize,
    pub index: usize,
    pub sound_type: u32,
    pub continuous: bool,
    /// `None`: `CanHear` said no (the sound left the queue) or `PlayNow` said no.
    pub play: Option<Play>,
    pub can_hear: bool,
    pub play_now: bool,
    /// The re-queue interval, when re-queued.
    pub interval: Option<f64>,
    /// The chosen point's offset from the listener (Intermit).
    pub offset: Option<Vec3>,
}

/// `Ambient` (§3.6).
#[derive(Debug)]
pub struct Ambient {
    /// `player_pos` — the position `InitSounds` stored (the player's new position).
    pub player_pos: Position,
    pub total: f32,
    pub sounds: Vec<AmbientSound>,
    pub descs: Vec<DescState>,
    roll: Roll,
}

impl Ambient {
    pub fn new(seed: u32) -> Ambient {
        Ambient {
            player_pos: Position::new(ac_types::LandcellId(0), Frame::default()),
            total: 0.0,
            sounds: Vec::new(),
            descs: Vec::new(),
            roll: Roll::new(seed),
        }
    }

    /// `RollDice(lo, hi)` = `lo + rand()·(hi − lo)`, swapped when `hi < lo`, `lo` when equal.
    /// [DERIVED — `rand()` is `rng::Roll`, the CRT stand-in for Turbine's generator.]
    fn dice(&mut self, lo: f32, hi: f32) -> f32 {
        let (lo, hi) = if hi < lo { (hi, lo) } else { (lo, hi) };
        if lo == hi {
            return lo;
        }
        lo + self.roll.unit() * (hi - lo)
    }

    fn desc_mut(&mut self, desc: usize, stb_id: u32) -> &mut DescState {
        if self.descs.len() <= desc {
            self.descs.resize(desc + 1, DescState::default());
        }
        let d = &mut self.descs[desc];
        d.stb_id = stb_id;
        d
    }

    /// Step 1 — `Ambient::InitSounds(pos)`: `player_pos := pos`, `total := 0`, and
    /// `ResetCount` on every known sound (`sound_count := 0`, the desc's `play_count := 0`;
    /// an Intermit also `num_dir := 0`, `play_chance := 0`).
    pub fn init_sounds(&mut self, pos: Position) {
        self.player_pos = pos;
        self.total = 0.0;
        for s in &mut self.sounds {
            s.sound_count = 0.0;
            if let Kind::Intermit { play_chance, dirs } = &mut s.kind {
                *play_chance = 0.0;
                dirs.clear();
            }
        }
        for d in &mut self.descs {
            d.play_count = 0;
        }
    }

    /// `GetSTBDesc`'s load on first use (§3.6.2 step 2): `DBObj::Get(stb_id, 0x22)`; a
    /// failed load marks the desc `stb_not_found` for good.
    pub fn init_sound_table(
        &mut self,
        desc: usize,
        stb: &AmbientStb,
        sm: &mut SoundManager,
        records: &mut dyn Records,
    ) {
        let stb_id = stb.stb_id.raw();
        let d = self.desc_mut(desc, stb_id);
        if d.table_loaded || d.stb_not_found {
            return;
        }
        if sm.load_region_table(stb_id, records) {
            self.descs[desc].table_loaded = true;
        } else {
            self.descs[desc].stb_not_found = true;
        }
    }

    /// `Ambient::AddSound(desc, point)` (ambient enabled): `off = point − player_pos`
    /// (block offsets folded); beyond 120 m nothing; else the weight and the direction, and
    /// for every sound of the desc its `AmbientSound` found or made and `AddTo(w, off, dir)`.
    pub fn add_sound(&mut self, desc: usize, stb: &AmbientStb, point: &Position) {
        let off = self.player_pos.get_offset(point);
        if off.length_squared() > MAX_DIST_SQ {
            return;
        }
        let w = calc_weight(off);
        let dir = calc_dir(off);
        if w == 0.0 {
            return;
        }
        self.total += w;
        self.desc_mut(desc, stb.stb_id.raw());
        for (index, d) in stb.sounds.iter().enumerate() {
            let i = match self
                .sounds
                .iter()
                .position(|s| s.desc == desc && s.index == index)
            {
                Some(i) => i,
                None => {
                    self.sounds.push(AmbientSound {
                        desc,
                        index,
                        sound_count: 0.0,
                        kind: if d.is_continuous() {
                            Kind::Constant {
                                current_volume: 0.0,
                            }
                        } else {
                            Kind::Intermit {
                                play_chance: 0.0,
                                dirs: Vec::new(),
                            }
                        },
                        on_queue: false,
                        due: 0.0,
                    });
                    self.sounds.len() - 1
                }
            };
            let s = &mut self.sounds[i];
            s.sound_count += w;
            if let Kind::Intermit { dirs, .. } = &mut s.kind {
                if dir == Dir::InViewerBlock {
                    for c in Dir::COMPASS {
                        add_dir(dirs, c, IN_BLOCK_NEAR, IN_BLOCK_RADIUS);
                    }
                } else {
                    let r = off.length();
                    add_dir(dirs, dir, r - IN_BLOCK_RADIUS, r + IN_BLOCK_RADIUS);
                }
            }
        }
    }

    /// Step 3 — `Ambient::UpdatePlayQueue` (ambient enabled): `UpdateSound(total)` on every
    /// known sound, then `Play` every one not already on the queue.
    pub fn update_play_queue(
        &mut self,
        regions: &[AmbientStb],
        now: f64,
        sm: &mut SoundManager,
    ) -> Vec<AmbientPlay> {
        let total = self.total;
        for s in &mut self.sounds {
            let Some(d) = regions.get(s.desc).and_then(|r| r.sounds.get(s.index)) else {
                continue;
            };
            match &mut s.kind {
                Kind::Intermit { play_chance, .. } => {
                    if s.sound_count > 0.0 {
                        if let Some(ds) = self.descs.get_mut(s.desc) {
                            ds.play_count += 1;
                        }
                        *play_chance = d.base_chance * s.sound_count / total;
                    }
                }
                Kind::Constant { current_volume } => {
                    if s.sound_count == 0.0 {
                        *current_volume = 0.0;
                    } else {
                        if let Some(ds) = self.descs.get_mut(s.desc) {
                            ds.play_count += 1;
                        }
                        *current_volume = d.volume * s.sound_count / total;
                    }
                }
            }
        }
        let mut out = Vec::new();
        for i in 0..self.sounds.len() {
            if !self.sounds[i].on_queue {
                if let Some(p) = self.play(i, regions, now, sm) {
                    out.push(p);
                }
            }
        }
        out
    }

    /// Step 4 — `Ambient::ReleaseSoundTables`: every known sound whose desc has a table and
    /// `play_count == 0` releases it (the next rebuild reloads it).
    pub fn release_sound_tables(&mut self, sm: &mut SoundManager) -> Vec<u32> {
        let mut released = Vec::new();
        let descs: Vec<usize> = self.sounds.iter().map(|s| s.desc).collect();
        for d in descs {
            let Some(ds) = self.descs.get_mut(d) else {
                continue;
            };
            if ds.table_loaded && ds.play_count == 0 {
                ds.table_loaded = false;
                sm.release_region_table(ds.stb_id);
                released.push(ds.stb_id);
            }
        }
        released
    }

    /// `Ambient::UseTime` (§3.6.3, every frame, ambient enabled): while the queue's earliest
    /// time is before `now`, pop it and `Play` it.
    pub fn use_time(
        &mut self,
        regions: &[AmbientStb],
        now: f64,
        sm: &mut SoundManager,
    ) -> Vec<AmbientPlay> {
        let mut out = Vec::new();
        loop {
            let next = self
                .sounds
                .iter()
                .enumerate()
                .filter(|(_, s)| s.on_queue && s.due < now)
                .min_by(|a, b| a.1.due.total_cmp(&b.1.due))
                .map(|(i, _)| i);
            let Some(i) = next else {
                break;
            };
            self.sounds[i].on_queue = false;
            if let Some(p) = self.play(i, regions, now, sm) {
                out.push(p);
            }
        }
        out
    }

    /// `Ambient::Play(s)` (§3.6.3): `CanHear` (no → off the queue); `PlayNow`; an Intermit
    /// at `GetSoundPos(L)` through `PlayAmbientSound(stype, table, point, desc volume)`, a
    /// Constant `PlayAmbientSoundFromCenter(stype, table, current_volume)`; then re-queued at
    /// `now + GetPlayInterval()` (a `PlayNow` "no" still re-queues).
    fn play(
        &mut self,
        i: usize,
        regions: &[AmbientStb],
        now: f64,
        sm: &mut SoundManager,
    ) -> Option<AmbientPlay> {
        let (desc, index) = (self.sounds[i].desc, self.sounds[i].index);
        let stb = regions.get(desc)?;
        let d = stb.sounds.get(index)?.clone();
        let table_loaded = self.descs.get(desc).is_some_and(|x| x.table_loaded);
        let table = table_loaded.then_some(stb.stb_id.raw());
        let listener = sm.listener();
        let mut rec = AmbientPlay {
            sound: i,
            desc,
            index,
            sound_type: d.sound_type,
            continuous: d.is_continuous(),
            play: None,
            can_hear: false,
            play_now: false,
            interval: None,
            offset: None,
        };
        let can_hear = match &self.sounds[i].kind {
            Kind::Intermit { play_chance, .. } => *play_chance > 0.0,
            Kind::Constant { current_volume } => *current_volume >= MIN_VOL && table_loaded,
        };
        if !can_hear {
            self.sounds[i].on_queue = false;
            return Some(rec);
        }
        rec.can_hear = true;
        let kind = self.sounds[i].kind.clone();
        let play_now = match &kind {
            Kind::Intermit { play_chance, .. } => self.dice(0.0, 1.0) <= *play_chance,
            Kind::Constant { .. } => true,
        };
        rec.play_now = play_now;
        if play_now {
            match &kind {
                Kind::Intermit { dirs, .. } => {
                    // `GetSoundPos(L)`: a direction, a jittered heading, `r` favouring min.
                    let n = dirs.len();
                    if n > 0 {
                        let k = (self.dice(0.0, n as f32).floor() as usize).min(n - 1);
                        let sd = dirs[k];
                        let theta = sd.dir.heading() + self.dice(0.0, DIR_ANGLE) - DIR_ANGLE / 2.0;
                        let u = self.dice(0.0, 1.0);
                        let r = sd.min + (sd.max - sd.min) * u * u;
                        let off = Vec3::new(r * theta.sin(), r * theta.cos(), 0.0);
                        let mut frame = Frame::default();
                        frame.origin = listener.frame.origin + off;
                        let point = Position::new(listener.objcell, frame);
                        rec.offset = Some(off);
                        rec.play = Some(sm.play_ambient(d.sound_type, table, &point, d.volume));
                    }
                }
                Kind::Constant { current_volume } => {
                    rec.play =
                        Some(sm.play_ambient_from_center(d.sound_type, table, *current_volume));
                }
            }
        }
        // `GetPlayInterval`: Intermit `RollDice(min_rate, max_rate)`, Constant `min_rate`.
        let interval = match kind {
            Kind::Intermit { .. } => f64::from(self.dice(d.min_rate, d.max_rate)),
            Kind::Constant { .. } => f64::from(d.min_rate),
        };
        let s = &mut self.sounds[i];
        s.due = now + interval;
        s.on_queue = true;
        rec.interval = Some(interval);
        Some(rec)
    }
}

/// `IntermitSound::AddDir(dir, min, max)`: widen an existing direction's range (min of the
/// mins, max of the maxes) or append a new one.
fn add_dir(dirs: &mut Vec<SoundDir>, dir: Dir, min: f32, max: f32) {
    if let Some(d) = dirs.iter_mut().find(|d| d.dir == dir) {
        d.min = d.min.min(min);
        d.max = d.max.max(max);
    } else {
        dirs.push(SoundDir { dir, min, max });
    }
}

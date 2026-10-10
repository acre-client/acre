//! `SoundManager` — `audio/sound.md` §3.1–§3.5 and §3.7.1: the device, the master buffers,
//! the row pick, the eight play paths with their gates and prefs, the listener, the voice
//! pool. Every play answers a [`Play`] saying exactly what the law decided, for the log.

use std::collections::HashMap;
use std::sync::Arc;

use ac_dat::soundtable::{SoundData, SoundTable};
use ac_dat::wave::Wave;
use ac_types::{Frame, LandcellId, Position};

use crate::device::Device;
use crate::law::{self, Attenuation};
use crate::mixer::{Placement, Voice};
use crate::pcm::Pcm;
use crate::rng::{CrtRand, Roll};

/// Where the records come from — the portal, by DID.
pub trait Records {
    fn record(&mut self, did: u32) -> Option<Vec<u8>>;
}

/// The eight `Sound.*` globals (`ui/prefs.md` §3.3, `audio/sound.md` §3.1). The
/// `*_enabled` flags are the `*Disabled` keys stored UN-inverted: true = enabled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundPrefs {
    /// `Sound.SoundDisabled` — `effect_sounds_enabled`.
    pub effect_sounds_enabled: bool,
    /// `Sound.SoundVolume` — `effect_sound_volume`.
    pub effect_sound_volume: f32,
    /// `Sound.AmbientSoundDisabled` — `ambient_sounds_enabled`.
    pub ambient_sounds_enabled: bool,
    /// `Sound.AmbientSoundVolume` — `ambient_sound_volume`.
    pub ambient_sound_volume: f32,
    /// `Sound.InterfaceSoundDisabled` — `interface_sounds_enabled`.
    pub interface_sounds_enabled: bool,
    /// `Sound.InterfaceSoundVolume` — registered and **never read** (§3.5.1): the UI plays
    /// are scaled by the effects slider. Held so the store round-trips it; no law reads it.
    pub interface_sound_volume: f32,
    /// `Sound.PlaySoundOnlyWhenActive`.
    pub play_sound_only_when_active: bool,
    /// `Sound.SoundFeatures` — 0 Stereo, 1 Mono (only zeroes the pan, §3.5.3).
    pub sound_features: u32,
}

impl Default for SoundPrefs {
    /// The registration seeds (`ui/prefs.md` §3.3).
    fn default() -> Self {
        SoundPrefs {
            effect_sounds_enabled: true,
            effect_sound_volume: 1.0,
            ambient_sounds_enabled: true,
            ambient_sound_volume: 1.0,
            interface_sounds_enabled: true,
            interface_sound_volume: 1.0,
            play_sound_only_when_active: true,
            sound_features: 0,
        }
    }
}

/// `SoundBufRef` (§3.2): a Wave's ref count and its master samples. `pcm` is `None` when
/// the master could not be built (a missing record, or a non-PCM one — the MP3 is never
/// decoded, see [`Pcm::from_wave`]); a voice of it plays nothing.
#[derive(Debug, Clone)]
struct MasterRef {
    links: u32,
    pcm: Option<Arc<Pcm>>,
}

/// The play entry points of §3.5.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayPath {
    /// `PlaySoundA(type, obj, vol)` — `0xF750 SoundEvent`.
    SoundEvent,
    /// `PlaySoundA(type, obj)` — `SoundTableHook`.
    TableHook,
    /// `PlaySoundA(did, obj, prio, prob, vol)` — `SoundTweakedHook`.
    TweakedHook,
    /// `PlaySoundA(did, obj)` — `SoundHook`.
    Hook,
    /// `PlaySoundFromCenter(type, table)` — UI media op 9, the portal, Environs.
    CenterType,
    /// `PlaySoundFromCenter(did, vol)` — UI media with type 0 (none in retail).
    CenterWave,
    /// `PlayAmbientSound(type, table, pos, vol)`.
    Ambient,
    /// `PlayAmbientSoundFromCenter(type, table, vol)`.
    AmbientCenter,
}

/// Why a play made no voice.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    EffectsDisabled,
    InterfaceDisabled,
    AmbientDisabled,
    /// `PlaySoundOnlyWhenActive` and the window is not active — dropped, not muted.
    Inactive,
    /// The object has no STABLE / the table did not load.
    NoTable,
    /// `Lookup(type)` found no node, or the node has no rows.
    NoNode,
    /// The picked row index ≥ n.
    PickPastEnd,
    /// The row's Wave DID is 0.
    NoWave,
    /// No master ref for the DID (nothing ever created it).
    NoMaster(u32),
    /// The master has no samples: a missing record, or the never-decoded MP3.
    NoSamples(u32),
    /// `rand()/32767 < p` failed.
    Probability {
        p: f32,
        rand: u32,
    },
    /// `GetAttenuation` dropped it (g ≤ 0, or below −50 dB).
    Attenuation(Attenuation),
    /// No device: the voice's duplicate cannot be made (§3.1).
    NoDevice,
    /// All sixteen voices sounding and none lower in priority (§3.4).
    PoolFull,
}

/// A voice made.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Played {
    pub db: i32,
    pub gain: f32,
    pub raw_db: f64,
    pub placement: Placement,
    pub gains: (f32, f32),
    pub duration: f64,
}

/// What one play request decided, step by step.
#[derive(Debug, Clone, PartialEq)]
pub struct Play {
    pub path: PlayPath,
    pub sound_type: Option<u32>,
    pub table: Option<u32>,
    /// `(index, n, row)` of the pick.
    pub row: Option<(usize, usize, SoundData)>,
    pub wave: Option<u32>,
    /// The volume handed to `GetAttenuation` (before the pref).
    pub vol: f32,
    /// The pref `GetAttenuation` multiplied by.
    pub pref: f32,
    pub dist: f32,
    pub pan: i32,
    pub result: Result<Played, Refusal>,
}

impl Play {
    fn new(path: PlayPath) -> Play {
        Play {
            path,
            sound_type: None,
            table: None,
            row: None,
            wave: None,
            vol: 0.0,
            pref: 0.0,
            dist: 0.0,
            pan: 0,
            result: Err(Refusal::NoNode),
        }
    }

    fn refuse(mut self, r: Refusal) -> Play {
        self.result = Err(r);
        self
    }
}

impl std::fmt::Display for Play {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.path)?;
        if let Some(t) = self.sound_type {
            let name = ac_dat::soundtable::sound_type_name(t).unwrap_or("?");
            write!(f, " type {t:#04x} {name}")?;
        }
        if let Some(t) = self.table {
            write!(f, " table {t:#010x}")?;
        }
        if let (None, Some(w)) = (self.row, self.wave) {
            write!(f, " wave {w:#010x}")?;
        }
        if let Some((i, n, r)) = self.row {
            write!(
                f,
                " row {i}/{n} {{wave {:#010x}, prio {}, prob {}, vol {}}}",
                r.wave_did, r.priority, r.probability, r.volume
            )?;
        }
        match &self.result {
            Ok(p) => write!(
                f,
                " -> vol {} x pref {} at {:.2} m: g {:.5} = {:.2} dB raw -> {} dB, pan {}, gains L {:.4} R {:.4}, {:?}, {:.3} s",
                self.vol, self.pref, self.dist, p.gain, p.raw_db, p.db, self.pan, p.gains.0,
                p.gains.1, p.placement, p.duration
            ),
            Err(Refusal::Attenuation(a)) => write!(
                f,
                " -> vol {} x pref {} at {:.2} m: DROPPED by GetAttenuation {a:?}",
                self.vol, self.pref, self.dist
            ),
            Err(r) => write!(f, " -> DROPPED {r:?}"),
        }
    }
}

/// `world/memory.md` §3.2 S1: the STABLE cache's ideal / max, and `world/objects.md` §3.8.0's
/// dwell (item MM4).
const STABLE_IDEAL: usize = 2;
const STABLE_MAX: usize = 6;
const STABLE_DWELL_S: f64 = 30.0;

/// The engine.
pub struct SoundManager {
    pub prefs: SoundPrefs,
    /// `Device::m_bIsActiveApp`.
    pub active_app: bool,
    /// `Timer::cur_time`, written by the caller each frame (the slot's `start_time`).
    pub now: f64,
    /// `player_position_` — the listener, the CAMERA (§3.5.4).
    listener: Position,
    masters: HashMap<u32, MasterRef>,
    /// The STABLE records in memory — live (a holder loaded them) or parked (`parked`).
    tables: HashMap<u32, SoundTable>,
    /// **Item MM4** — the STABLE free list (`world/memory.md` §3.2 S1: 2 / 6, the 30 s dwell):
    /// `(did, released at)`, oldest first. A released table's sounds are destroyed
    /// (`SoundTableData::Destroy`, §3.3); the parsed record parks here and is re-promoted —
    /// its sounds re-created — by the next load that asks for it.
    parked: std::collections::VecDeque<(u32, f64)>,
    /// Tables held for the process (the UI table, objects' tables) — never released by
    /// the ambient layer's `ReleaseSoundTables`.
    pinned: std::collections::HashSet<u32>,
    device: Option<Device>,
    /// Why there is no device, when there is none.
    pub device_error: Option<String>,
    crt: CrtRand,
    roll: Roll,
}

impl std::fmt::Debug for SoundManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoundManager")
            .field("prefs", &self.prefs)
            .field("device", &self.device)
            .field("masters", &self.masters.len())
            .field("tables", &self.tables.len())
            .finish()
    }
}

impl SoundManager {
    /// `SoundManager::Init` (§3.1): the prefs (already registered — the caller's store),
    /// `SoundSetup` — here [`Device::open`], or none when `open` is false (the no-device
    /// arm on demand) — then `SoundOK()`: **no device → `effect_sounds_enabled := false`**
    /// and return (the CRT stream keeps its default seed 1); otherwise `srand(time)`.
    pub fn init(prefs: SoundPrefs, open: bool, time_seed: u32) -> SoundManager {
        let (device, device_error) = if open {
            match Device::open() {
                Ok(d) => (Some(d), None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, Some("no device requested".into()))
        };
        let mut m = SoundManager {
            prefs,
            active_app: true,
            now: 0.0,
            listener: Position::new(LandcellId(0), Frame::default()),
            masters: HashMap::new(),
            tables: HashMap::new(),
            parked: std::collections::VecDeque::new(),
            pinned: Default::default(),
            device,
            device_error,
            crt: CrtRand::new(1),
            roll: Roll::new(time_seed ^ 0x5EED_0001),
        };
        if m.device.is_none() {
            m.prefs.effect_sounds_enabled = false;
        } else {
            m.crt = CrtRand::new(time_seed);
        }
        m
    }

    /// The device, when one opened: `(name, rate, channels, format)`.
    pub fn device(&self) -> Option<(&str, u32, u16, &str)> {
        self.device
            .as_ref()
            .map(|d| (d.name.as_str(), d.rate, d.channels, d.format.as_str()))
    }

    /// Voices still sounding.
    pub fn sounding(&self) -> usize {
        self.device
            .as_ref()
            .and_then(|d| d.mixer.lock().ok().map(|m| m.sounding()))
            .unwrap_or(0)
    }

    /// `SoundManager::SetPlayerPosition` — the listener (the camera, §3.5.4), sampled once
    /// per play at trigger.
    pub fn set_player_position(&mut self, p: Position) {
        self.listener = p;
    }

    /// `SoundManager::CreateSound(did)` (§3.2): find or make the ref; the first reference
    /// builds the master at once.
    pub fn create_sound(&mut self, did: u32, records: &mut dyn Records) {
        if did == 0 {
            return;
        }
        if let Some(r) = self.masters.get_mut(&did) {
            r.links += 1;
            return;
        }
        let pcm = records
            .record(did)
            .and_then(|b| Wave::parse(&b).ok())
            .and_then(|w| Pcm::from_wave(&w))
            .map(Arc::new);
        self.masters.insert(did, MasterRef { links: 1, pcm });
    }

    /// `SoundHook::UnPack` / `SoundTweakedHook::UnPack` → `CreateSound(did)`
    /// (`dat/soundtable.md` §3.3): a hook's Wave is pinned when its record is read, so a
    /// master exists by the time the hook fires. Records here are cached for the process's
    /// life (never released), so the pin is taken once per DID.
    pub fn ensure_sound(&mut self, did: u32, records: &mut dyn Records) {
        if did != 0 && !self.masters.contains_key(&did) {
            self.create_sound(did, records);
        }
    }

    /// `SoundManager::DestroySound(did)` (§3.2): drop a link; free the ref and the master at 0.
    pub fn destroy_sound(&mut self, did: u32) {
        let gone = match self.masters.get_mut(&did) {
            Some(r) => {
                r.links = r.links.saturating_sub(1);
                r.links == 0
            }
            None => false,
        };
        if gone {
            self.masters.remove(&did);
        }
    }

    /// Load a SOUND TABLE once and pin every Wave it names (`dat/soundtable.md` §3.3:
    /// `SoundTableData::UnPack` → `CreateSound` per non-zero row). Answers whether it is
    /// loaded.
    pub fn load_table(&mut self, did: u32, records: &mut dyn Records) -> bool {
        let ok = self.load_table_unpinned(did, records);
        if ok {
            self.pinned.insert(did);
        }
        ok
    }

    /// `AmbientSTBDesc::InitSoundTable` (§3.6.2 step 2): a region STB loaded on first use
    /// and released again by `ReleaseSoundTables` when none of its sounds is playing.
    pub fn load_region_table(&mut self, did: u32, records: &mut dyn Records) -> bool {
        self.load_table_unpinned(did, records)
    }

    /// `Ambient::ReleaseSoundTables`' release (§3.6.2 step 4) — a table something else
    /// holds for the process stays.
    pub fn release_region_table(&mut self, did: u32) {
        if !self.pinned.contains(&did) {
            self.release_table(did);
        }
    }

    /// The listener (`player_position_`, the camera).
    pub fn listener(&self) -> Position {
        self.listener
    }

    fn load_table_unpinned(&mut self, did: u32, records: &mut dyn Records) -> bool {
        if self.tables.contains_key(&did) {
            // Item MM4: a parked record is re-promoted (`GetIfInMemory` → `FreelistRemove`);
            // its rows' sounds are made again, as the table's load makes them.
            if let Some(i) = self.parked.iter().position(|(d, _)| *d == did) {
                self.parked.remove(i);
                let waves: Vec<u32> = self.tables[&did].wave_dids();
                for w in waves {
                    self.create_sound(w, records);
                }
            }
            return true;
        }
        let Some(t) = records.record(did).and_then(|b| SoundTable::parse(&b).ok()) else {
            return false;
        };
        for w in t.wave_dids() {
            self.create_sound(w, records);
        }
        self.tables.insert(did, t);
        true
    }

    /// `SoundTableData::Destroy` (§3.3): `DestroySound` per row; the record parks on the
    /// STABLE free list (item MM4, S1 2 / 6) — past the maximum the oldest goes now.
    pub fn release_table(&mut self, did: u32) {
        if !self.tables.contains_key(&did) || self.parked.iter().any(|(d, _)| *d == did) {
            return;
        }
        let waves: Vec<u32> = self.tables[&did].wave_dids();
        for w in waves {
            self.destroy_sound(w);
        }
        self.parked.push_back((did, self.now));
        if self.parked.len() > STABLE_MAX {
            if let Some((old, _)) = self.parked.pop_front() {
                self.tables.remove(&old);
            }
        }
    }

    /// `DBOCache::UseTime` for the STABLE cache (`world/objects.md` §3.8.0; item MM4): once per
    /// frame, if the free list holds more than the ideal and its oldest was released more than
    /// 30.0 s ago, that one is destroyed. At most one per call.
    pub fn tables_use_time(&mut self, now: f64) {
        if self.parked.len() > STABLE_IDEAL {
            if let Some(&(old, at)) = self.parked.front() {
                if at + STABLE_DWELL_S < now {
                    self.parked.pop_front();
                    self.tables.remove(&old);
                }
            }
        }
    }

    fn inactive(&self) -> bool {
        self.prefs.play_sound_only_when_active && !self.active_app
    }

    /// `GetSound(type, table)` (§3.3) + the caller's `PlayProbability(row.probability)`
    /// (§3.5.1): fills the play's table / row / wave, or refuses.
    fn get_sound(&mut self, play: &mut Play, sound_type: u32, table: Option<u32>) -> bool {
        play.sound_type = Some(sound_type);
        play.table = table;
        let Some(t) = table.and_then(|d| self.tables.get(&d)) else {
            play.result = Err(Refusal::NoTable);
            return false;
        };
        let Some(node) = t.lookup(sound_type).filter(|n| !n.rows.is_empty()) else {
            play.result = Err(Refusal::NoNode);
            return false;
        };
        let n = node.rows.len();
        let u = self.roll.unit();
        let Some(i) = law::pick_row(u, n) else {
            play.result = Err(Refusal::PickPastEnd);
            return false;
        };
        let row = node.rows[i];
        play.row = Some((i, n, row));
        if row.wave_did == 0 {
            play.result = Err(Refusal::NoWave);
            return false;
        }
        play.wave = Some(row.wave_did);
        if !self.masters.contains_key(&row.wave_did) {
            play.result = Err(Refusal::NoMaster(row.wave_did));
            return false;
        }
        self.probability(play, row.probability)
    }

    fn probability(&mut self, play: &mut Play, p: f32) -> bool {
        let r = self.crt.rand();
        if !law::play_probability(r, p) {
            play.result = Err(Refusal::Probability { p, rand: r });
            return false;
        }
        true
    }

    /// `PlaySoundInternal(ref, pos, vol, amb)` (§3.5.2–§3.5.4): distance and bearing from
    /// the listener, the pan, `GetAttenuation`, then the pool. `source` `None` = from centre
    /// (`dist = 0`, pan 0).
    fn play_internal(
        &mut self,
        mut play: Play,
        source: Option<&Position>,
        vol: f32,
        ambient: bool,
    ) -> Play {
        let (dist, pan) = match source {
            Some(s) => {
                let d = s.distance(&self.listener);
                let bearing = s.heading(&self.listener);
                let heading = self.listener.frame.heading();
                (d, law::pan(self.prefs.sound_features, d, bearing, heading))
            }
            None => (0.0, 0),
        };
        let pref = if ambient {
            self.prefs.ambient_sound_volume
        } else {
            self.prefs.effect_sound_volume
        };
        play.vol = vol;
        play.pref = pref;
        play.dist = dist;
        play.pan = pan;
        let (db, gain, raw_db) = match law::attenuation(dist, vol, pref) {
            Attenuation::Play { db, gain, raw_db } => (db, gain, raw_db),
            a => return play.refuse(Refusal::Attenuation(a)),
        };
        // `PlaySoundInternal(ref, pan, dB)` step 1.
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        let Some(did) = play.wave else {
            return play.refuse(Refusal::NoWave);
        };
        let Some(pcm) = self.masters.get(&did).and_then(|r| r.pcm.clone()) else {
            return play.refuse(Refusal::NoSamples(did));
        };
        let Some(dev) = self.device.as_ref() else {
            return play.refuse(Refusal::NoDevice);
        };
        let gains = law::channel_gains(db, pan);
        let duration = pcm.frames() as f64 / f64::from(pcm.rate.max(1));
        let voice = Voice {
            pcm,
            out_frames: 0,
            gain_l: gains.0,
            gain_r: gains.1,
            finished: false,
        };
        // The priority stored and compared is the REF's `data_.priority_`, which only
        // `SoundData`'s constructor writes (0.0) — so the steal scan never fires (§3.4).
        let placement = match dev.mixer.lock() {
            Ok(mut m) => m.place(voice, 0.0, self.now),
            Err(_) => Placement::Dropped,
        };
        if placement == Placement::Dropped {
            return play.refuse(Refusal::PoolFull);
        }
        play.result = Ok(Played {
            db,
            gain,
            raw_db,
            placement,
            gains,
            duration,
        });
        play
    }

    /// `PlaySoundA(type, obj, vol)` — `0xF750`: the object's own table; **the wire's volume
    /// replaces the row's**; × effect.
    pub fn play_sound_event(
        &mut self,
        sound_type: u32,
        table: Option<u32>,
        source: &Position,
        vol: f32,
    ) -> Play {
        let mut play = Play::new(PlayPath::SoundEvent);
        play.sound_type = Some(sound_type);
        if !self.prefs.effect_sounds_enabled {
            return play.refuse(Refusal::EffectsDisabled);
        }
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        if !self.get_sound(&mut play, sound_type, table) {
            return play;
        }
        self.play_internal(play, Some(source), vol, false)
    }

    /// `PlaySoundA(type, obj)` — `SoundTableHook`: the row's volume; × effect.
    pub fn play_table_hook(
        &mut self,
        sound_type: u32,
        table: Option<u32>,
        source: &Position,
    ) -> Play {
        let mut play = Play::new(PlayPath::TableHook);
        play.sound_type = Some(sound_type);
        if !self.prefs.effect_sounds_enabled {
            return play.refuse(Refusal::EffectsDisabled);
        }
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        if !self.get_sound(&mut play, sound_type, table) {
            return play;
        }
        let vol = play.row.map_or(0.0, |r| r.2.volume);
        self.play_internal(play, Some(source), vol, false)
    }

    /// `PlaySoundA(did, obj, prio, prob, vol)` — `SoundTweakedHook`: the hook's probability
    /// and volume (`prio` unused); × effect.
    pub fn play_tweaked_hook(&mut self, did: u32, source: &Position, prob: f32, vol: f32) -> Play {
        let mut play = Play::new(PlayPath::TweakedHook);
        play.wave = Some(did);
        if !self.prefs.effect_sounds_enabled {
            return play.refuse(Refusal::EffectsDisabled);
        }
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        if !self.masters.contains_key(&did) {
            return play.refuse(Refusal::NoMaster(did));
        }
        if !self.probability(&mut play, prob) {
            return play;
        }
        self.play_internal(play, Some(source), vol, false)
    }

    /// `PlaySoundA(did, obj)` — `SoundHook`: no probability; the volume handed on IS
    /// `effect_sound_volume`, and `GetAttenuation` multiplies by it again — **the effects
    /// pref counts twice** (§3.5.1, §4).
    pub fn play_hook(&mut self, did: u32, source: &Position) -> Play {
        let mut play = Play::new(PlayPath::Hook);
        play.wave = Some(did);
        if !self.prefs.effect_sounds_enabled {
            return play.refuse(Refusal::EffectsDisabled);
        }
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        if !self.masters.contains_key(&did) {
            return play.refuse(Refusal::NoMaster(did));
        }
        let vol = self.prefs.effect_sound_volume;
        self.play_internal(play, Some(source), vol, false)
    }

    /// `PlaySoundFromCenter(type, table)` — UI media op 9, the portal, Environs: gated by
    /// **`interface_sounds_enabled`**, scaled by the **effects** slider (the interface volume
    /// is never read); the row's volume; centred.
    pub fn play_from_center_type(&mut self, sound_type: u32, table: Option<u32>) -> Play {
        let mut play = Play::new(PlayPath::CenterType);
        play.sound_type = Some(sound_type);
        if !self.prefs.interface_sounds_enabled {
            return play.refuse(Refusal::InterfaceDisabled);
        }
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        if !self.get_sound(&mut play, sound_type, table) {
            return play;
        }
        let vol = play.row.map_or(0.0, |r| r.2.volume);
        self.play_internal(play, None, vol, false)
    }

    /// `PlaySoundFromCenter(did, vol)` — UI media with type 0: interface-gated, no
    /// probability, × effect.
    pub fn play_from_center_wave(&mut self, did: u32, vol: f32) -> Play {
        let mut play = Play::new(PlayPath::CenterWave);
        play.wave = Some(did);
        if !self.prefs.interface_sounds_enabled {
            return play.refuse(Refusal::InterfaceDisabled);
        }
        if self.inactive() {
            return play.refuse(Refusal::Inactive);
        }
        if !self.masters.contains_key(&did) {
            return play.refuse(Refusal::NoMaster(did));
        }
        self.play_internal(play, None, vol, false)
    }

    /// `PlayAmbientSound(type, table, pos, vol)` (§3.6): ambient-gated; the volume handed on
    /// is `ambient_sound_volume × vol` and `GetAttenuation` multiplies by the ambient pref
    /// again — **the ambient pref counts twice**. The active gate is `PlaySoundInternal`'s.
    pub fn play_ambient(
        &mut self,
        sound_type: u32,
        table: Option<u32>,
        source: &Position,
        vol: f32,
    ) -> Play {
        let mut play = Play::new(PlayPath::Ambient);
        play.sound_type = Some(sound_type);
        if !self.prefs.ambient_sounds_enabled {
            return play.refuse(Refusal::AmbientDisabled);
        }
        if !self.get_sound(&mut play, sound_type, table) {
            return play;
        }
        let v = self.prefs.ambient_sound_volume * vol;
        self.play_internal(play, Some(source), v, true)
    }

    /// `PlayAmbientSoundFromCenter(type, table, vol)` (§3.6): as [`Self::play_ambient`],
    /// centred.
    pub fn play_ambient_from_center(
        &mut self,
        sound_type: u32,
        table: Option<u32>,
        vol: f32,
    ) -> Play {
        let mut play = Play::new(PlayPath::AmbientCenter);
        play.sound_type = Some(sound_type);
        if !self.prefs.ambient_sounds_enabled {
            return play.refuse(Refusal::AmbientDisabled);
        }
        if !self.get_sound(&mut play, sound_type, table) {
            return play;
        }
        let v = self.prefs.ambient_sound_volume * vol;
        self.play_internal(play, None, v, true)
    }
}

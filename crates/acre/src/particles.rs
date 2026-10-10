//! The particle system — `render/particles.md` §3.1–§3.6 (A·R109): a script
//! queue per object, the hooks that make and end emitters, the emitter as a
//! hidden child object with a part pool, and the per-tick emit / move / kill /
//! stop / cull over its particles. Item PS2.
//!
//! What this module does NOT do: draw. A live particle is a part with a frame,
//! a uniform scale and a translucency (§3.6); the App puts those on the
//! device's dynamics list as one hidden object per emitter (`play/world.rs`
//! `tick_particles`). The records come from `ac_dat::particles`.
//!
//! Two clocks, as §3.4 states them: the emission gate and `CallPES` run on
//! `Timer::cur_time` (`now`); particle ages, `creation_time`, `last_emit_time`
//! and the stop test run on `PhysicsTimer::curr_time` (`phys_now`) — the frozen
//! physics quantum, so motion steps at the physics rate.

use ac_dat::animation::{AnimHook, HookPayload};
use ac_dat::particles::{
    ParticleEmitterInfo, ParticleType, PhysicsScript, PhysicsScriptTable, EMITTER_PER_METER,
    EMITTER_PER_SEC,
};
use ac_dat::setup::Frame;
use ac_types::frame::Frame as AcFrame;
use ac_world::assembly::combine;
use ac_world::sky::PartTerms;
use glam::{Quat, Vec3};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

/// `MINIMUM_SCALE` / `MAXIMUM_SCALE` (§3.4, read from both images).
pub const MINIMUM_SCALE: f32 = 0.1;
pub const MAXIMUM_SCALE: f32 = 10.0;
/// `ParticleManager::next_emitter_id`'s seed (§3.3, [A22]).
pub const NEXT_EMITTER_ID_SEED: u32 = 0xFFFF_0000;
/// `GetMaxDegradeDistance` for a sprite with no degrade record (§3.3).
pub const DEFAULT_DEGRADE_DISTANCE: f32 = 100.0;
/// `F_EPSILON` — `CallPES` plays at once below it (§3.2).
pub const F_EPSILON: f32 = 0.0002;

/// `Random::RollDice(lo, hi)` (§3.4): `lo + rand()·(hi − lo)`, the bounds
/// swapped when `hi < lo`, `lo` when equal.
///
/// [DERIVED: `rand()` is the C runtime's; the spec names the call and its
/// normalisation, not the generator. This is MSVC's `rand` — the LCG
/// `seed·214013 + 2531011`, `(seed >> 16) & 0x7FFF`, over `RAND_MAX` 32767 —
/// which is what a 1999 MSVC build links. Wrong → a different mote layout;
/// §5 says nothing looks different.]
#[derive(Debug, Clone)]
pub struct Dice {
    seed: u32,
}

impl Dice {
    pub fn new(seed: u32) -> Dice {
        Dice { seed }
    }
    fn rand(&mut self) -> u32 {
        self.seed = self.seed.wrapping_mul(214013).wrapping_add(2531011);
        (self.seed >> 16) & 0x7FFF
    }
    pub fn roll(&mut self, lo: f32, hi: f32) -> f32 {
        let (lo, hi) = if hi < lo { (hi, lo) } else { (lo, hi) };
        if lo == hi {
            return lo;
        }
        lo + (self.rand() as f32 / 32767.0) * (hi - lo)
    }
}

/// Where the records come from — the portal file, by DID. Implemented for the
/// DAT container in `scene.rs`.
pub trait RecordReader {
    fn read_record(&mut self, did: u32) -> Option<Vec<u8>>;
}

// Item HH12b: over `DatSource` — the container AND the per-read locked handle
// (`datfiles::DatSlot`, `DatGuard`), so an emitter's reads take the lock per read.
impl<S: ac_dat::DatSource> RecordReader for S {
    /// `DBObj::Get` for a `0x32`/`0x33` record: the portal's bytes by DID.
    fn read_record(&mut self, did: u32) -> Option<Vec<u8>> {
        let e = self.lookup(ac_types::DataId::new(did)).ok()??;
        self.read(&e).ok()
    }
}

/// The `0x32`, `0x33` and `0x34` record stores — PARTICLE_EMITTER, PHYSICS_SCRIPT and
/// PHYSICS_SCRIPT_TABLE, each under `world/memory.md` §3.2 S1's law (3 / 15, the 30 s dwell;
/// item MM4): a record is live while an emitter / a script queue / an object holds its `Arc`,
/// parked when the last holder drops it, destroyed by the FIFO. Before MM4 these were
/// unbounded maps that also cached a miss; a miss caches nothing now (retail's `Get` returns
/// NULL and the next ask reads again).
pub struct ParticleRecords {
    emitters: crate::records::ArcCache<Arc<ParticleEmitterInfo>>,
    scripts: crate::records::ArcCache<Arc<PhysicsScript>>,
    tables: crate::records::ArcCache<Arc<PhysicsScriptTable>>,
}

impl Default for ParticleRecords {
    fn default() -> Self {
        ParticleRecords {
            emitters: crate::records::ArcCache::new(crate::records::PARTICLE_EMITTER),
            scripts: crate::records::ArcCache::new(crate::records::PHYSICS_SCRIPT),
            tables: crate::records::ArcCache::new(crate::records::PHYSICS_SCRIPT_TABLE),
        }
    }
}

impl ParticleRecords {
    pub fn emitter(
        &mut self,
        reader: &mut dyn RecordReader,
        did: u32,
    ) -> Option<Arc<ParticleEmitterInfo>> {
        self.emitters
            .get_or_load(did, || -> Result<Option<Arc<ParticleEmitterInfo>>, ()> {
                Ok(reader
                    .read_record(did)
                    .and_then(|b| ParticleEmitterInfo::parse(&b).ok())
                    .map(Arc::new))
            })
            .ok()
            .flatten()
            .map(Arc::clone)
    }
    pub fn script(
        &mut self,
        reader: &mut dyn RecordReader,
        did: u32,
    ) -> Option<Arc<PhysicsScript>> {
        self.scripts
            .get_or_load(did, || -> Result<Option<Arc<PhysicsScript>>, ()> {
                Ok(reader
                    .read_record(did)
                    .and_then(|b| PhysicsScript::parse(&b).ok())
                    .map(Arc::new))
            })
            .ok()
            .flatten()
            .map(Arc::clone)
    }

    /// An object's `PhysicsScriptTable` (`0x34…`, `PhysicsDesc.phstable_id`), the
    /// third record kind through the same cache — `set_hidden` asks it for
    /// `PS_Hidden` / `PS_UnHide` (`world/portalspace.md` §8.1.2 step 2).
    pub fn table(
        &mut self,
        reader: &mut dyn RecordReader,
        did: u32,
    ) -> Option<Arc<PhysicsScriptTable>> {
        self.tables
            .get_or_load(did, || -> Result<Option<Arc<PhysicsScriptTable>>, ()> {
                Ok(reader
                    .read_record(did)
                    .and_then(|b| PhysicsScriptTable::parse(&b).ok())
                    .map(Arc::new))
            })
            .ok()
            .flatten()
            .map(Arc::clone)
    }

    /// The frame's cache tick for the three stores (item MM4): the end-of-frame release scan
    /// (`park_released`), then `DBOCache::UseTime` — one eviction per type at most. Answers
    /// how many records were destroyed.
    pub fn records_use_time(&mut self, now: f64) -> usize {
        let mut n = 0;
        n += self.emitters.park_released(now).1.len();
        n += usize::from(self.emitters.use_time(now).is_some());
        n += self.scripts.park_released(now).1.len();
        n += usize::from(self.scripts.use_time(now).is_some());
        n += self.tables.park_released(now).1.len();
        n += usize::from(self.tables.use_time(now).is_some());
        n
    }

    /// `(in memory, parked)` per store, for the census line.
    pub fn census(&self) -> [(usize, usize); 3] {
        [
            (self.emitters.len(), self.emitters.parked().len()),
            (self.scripts.len(), self.scripts.parked().len()),
            (self.tables.len(), self.tables.parked().len()),
        ]
    }
}

/// `ScriptData {start_time, script}` (§3.2).
#[derive(Debug, Clone)]
pub struct ScriptData {
    pub start_time: f64,
    pub script: Arc<PhysicsScript>,
}

/// `ScriptManager` (§3.2): the object's queue of scripts, played back to back,
/// never concurrently; hooks fire once at `script.start_time + hook.start_time`.
#[derive(Debug, Clone, Default)]
pub struct ScriptManager {
    queue: VecDeque<ScriptData>,
    /// `hook_index`: −1 before the first `NextHook` of the current script.
    hook_index: i64,
    /// `next_hook_time`: the current script's next hook's absolute time, or
    /// −1.0 with an empty queue.
    next_hook_time: f64,
}

impl ScriptManager {
    pub fn new() -> ScriptManager {
        ScriptManager {
            queue: VecDeque::new(),
            hook_index: -1,
            next_hook_time: -1.0,
        }
    }

    /// `ScriptManager::AddScript` (§3.2): appended — `start_time = cur_time` if
    /// the queue is empty, else `last.start_time + last.script.length`.
    pub fn add_script(&mut self, now: f64, script: Arc<PhysicsScript>) {
        let start_time = match self.queue.back() {
            None => now,
            Some(last) => last.start_time + last.script.length(),
        };
        let first = script.hooks.first().map(|h| h.start_time);
        self.queue.push_back(ScriptData { start_time, script });
        if self.queue.len() == 1 {
            self.hook_index = -1;
            self.next_hook_time = start_time + first.unwrap_or(0.0);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// `ScriptManager::NextHook`: `index++`, `next_hook_time` = the following
    /// hook's time (or this one's when there is none — so the next pass pops).
    fn next_hook(&mut self) -> Option<AnimHook> {
        let cur = self.queue.front()?;
        self.hook_index += 1;
        let i = self.hook_index as usize;
        let h = cur.script.hooks.get(i)?;
        let hook = h.hook.clone();
        self.next_hook_time = cur.start_time
            + cur
                .script
                .hooks
                .get(i + 1)
                .map_or(h.start_time, |n| n.start_time);
        Some(hook)
    }

    /// `ScriptManager::UpdateScripts` (§3.2): every hook whose time has come,
    /// in list order; a finished script is popped and the next one's first
    /// hook time becomes `next_hook_time`.
    pub fn update(&mut self, now: f64) -> Vec<AnimHook> {
        let mut out = Vec::new();
        while !self.queue.is_empty() && now >= self.next_hook_time {
            match self.next_hook() {
                Some(h) => out.push(h),
                None => {
                    self.queue.pop_front();
                    self.hook_index = -1;
                    self.next_hook_time = match self.queue.front() {
                        Some(next) => {
                            next.start_time
                                + next.script.hooks.first().map_or(0.0, |h| h.start_time)
                        }
                        None => -1.0,
                    };
                }
            }
        }
        out
    }
}

/// `PhysicsObjHook::HookType` — the switch in `CPhysicsObj::process_fp_hook`, and
/// the only thing `userdata` means (`physics/animation.md` §3.4.4's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    /// 0 — `SetScaleInternal(v)`.
    Scale,
    /// 1 — `SetTranslucencyInternal(v)`: the `translucencyOriginal` floor, then
    /// `CPartArray::SetTranslucencyInternal` down every part.
    Translucency,
    /// 2 — `SetPartTranslucencyInternal(userdata, v)`; `userdata` is the part index.
    PartTranslucency,
    /// 3 — `SetLuminosityInternal(v)`.
    Luminosity,
    /// 4 — `SetDiffusionInternal(v)`.
    Diffusion,
    /// 5 — `SetPartLuminosityInternal(userdata, v)`.
    PartLuminosity,
    /// 6 — `SetPartDiffusionInternal(userdata, v)`.
    PartDiffusion,
    /// 7 — `CallPESInternal(userdata, v)`; `userdata` is the script DID.
    CallPes,
}

/// One `FPHook` on an object's hook list (`physics/animation.md` §3.4.4).
///
/// Seven `CPhysicsObj` setters take a `double time` and all seven have the same
/// two-armed shape: `time >= F_EPSILON` allocates one of these, anything below it
/// writes the END value at once and `start` is never read. `CallPES` is the eighth
/// member of the family (`render/particles.md` §3.2) and the one that is not a ramp
/// — it plays its script once, `RollDice(0, pause)` seconds out, which is why
/// [`FpHook::execute`] answers with "done" rather than a value for it.
#[derive(Debug, Clone, Copy)]
pub struct FpHook {
    pub kind: HookKind,
    /// `PhysicsTimer::curr_time` when the hook was allocated.
    pub start_time: f64,
    pub duration: f64,
    pub start: f32,
    pub end: f32,
    /// The part index (types 2/5/6) or the script DID (type 7); `NULL` otherwise.
    pub userdata: u32,
}

impl FpHook {
    /// `FPHook::Execute` — a clamped linear ramp and nothing else (§3.4.4):
    ///
    /// ```text
    /// e = PhysicsTimer::curr_time − start_time
    /// t = 0.0 if e <= 0; 1.0 if e >= duration; else e / duration
    /// value = start + (end − start)·t
    /// return (t == 1.0)          # TRUE means "unlink and delete me"
    /// ```
    ///
    /// So the value is **not** frame-rate dependent, the ramp is linear in wall
    /// time, and the hook survives exactly until the frame on which `t` first
    /// reaches 1.0 — at which point the END value has already been written.
    pub fn execute(&self, phys_now: f64) -> (f32, bool) {
        let e = phys_now - self.start_time;
        let t = if e <= 0.0 {
            0.0
        } else if e >= self.duration {
            1.0
        } else {
            e / self.duration
        };
        let v = self.start + (self.end - self.start) * t as f32;
        (v, t == 1.0)
    }
}

/// One object's animated appearance — `CPhysicsObj::translucency` (`+0xB4`) with its
/// `translucencyOriginal` floor (`+0xB8`) and the per-part terms `CPartArray`'s
/// `*Internal` walks write. **`m_scale` (`+0x114`) is NOT held here** (item SCALE1): the
/// object's one scale is the directory's (`KnownObject::scale` — the create's
/// `set_description` and a `ScaleHook`'s `SetScaleStatic` write the same field); a
/// `ScaleHook` reads its ramp's start off [`OwnerTerms::scale`] and writes through
/// [`Change::Scale`], never a copy here.
///
/// The part terms are [`PartTerms`], which is `CPhysicsPart`'s own body
/// (`render/sky.md` §3.6.1): the three animated fields, the `v == 1.0` ⇒ NoDraw gate
/// and the private-material rule. There is no second copy of that law here.
#[derive(Debug, Clone, PartialEq)]
pub struct Appearance {
    pub translucency: f32,
    /// The owner's floor and state as the directory last had them — refreshed by
    /// the App ([`EffectsWorld::set_owner`]) before any translucency write reads it.
    pub owner: OwnerTerms,
    pub parts: Vec<PartTerms>,
}

impl Default for Appearance {
    fn default() -> Appearance {
        Appearance {
            translucency: 0.0,
            owner: OwnerTerms::default(),
            parts: Vec::new(),
        }
    }
}

/// Item OD1 — the two words of the OWNING `CPhysicsObj` every translucency write
/// reads (`render/camera.md` §3.7.1 item 2): `translucencyOriginal` (`+0xB8`, U72),
/// the floor `SetTranslucencyInternal` applies, written only by the ObjDesc appliers
/// and the constructor; and whether its `PhysicsState` carries `CLOAKED_PS` (U73),
/// which makes every `CPhysicsPart::SetTranslucency` a no-op. The directory owns
/// both ([`crate::Session::owner_terms`]); the default is the constructor's.
///
/// **Item SCALE1** — and the owner's `m_scale` (`+0x114`): `SetScale(end, time)` carries no
/// start, so a `ScaleHook`'s ramp starts from the object's CURRENT `m_scale`
/// (`physics/animation.md` §3.4.4) — the directory's, as the same refresh handed it on.
/// The constructor seeds `m_scale = 1.0f` (`physics/collision.md` A·R418).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OwnerTerms {
    pub translucency_original: f32,
    pub cloaked: bool,
    pub scale: f32,
}

impl Default for OwnerTerms {
    fn default() -> OwnerTerms {
        OwnerTerms {
            translucency_original: 0.0,
            cloaked: false,
            scale: 1.0,
        }
    }
}

impl OwnerTerms {
    /// `CPhysicsPart::SetTranslucency(v)` on one of this owner's parts: gate (a) —
    /// a `CLOAKED_PS` owner's part is skipped (`render/sky.md` §3.6.1,
    /// `render/particles.md` §3.6) — then [`PartTerms::set_translucency`], the part's
    /// own body (gates (b)–(c)). Every part write of an object goes through here: the
    /// object walk, the per-part hook and a part array that grows.
    pub fn set_part_translucency(self, p: &mut PartTerms, v: f32) {
        if !self.cloaked {
            p.set_translucency(v, 0.0);
        }
    }
}

impl Appearance {
    /// Match the part array's length, keeping every existing part's state — the
    /// caller knows the count (the device's), this crate does not.
    ///
    /// **A part that appears LATER comes up at the object's state, not at the
    /// default** (`physics/animation.md` §3.4.3 row 20, §3.4.4 type 1):
    /// `CPhysicsObj::translucency` (`+0xB4`) is the object's own persistent field and
    /// `CPartArray::SetTranslucencyInternal` is what pushes it down the parts, so a
    /// part array that did not exist when the value was written must be brought up to
    /// it rather than seeded blank.
    ///
    /// This is item PS5c's defect, and it is worth stating plainly because it cost
    /// two live rounds: `PS_Hidden`'s immediate `TransparentHook` ran at the create
    /// arm, ~6.7 s before the first world frame, when the player had no device slots
    /// and so no part terms — the object's translucency went to 1.0 and the `for p in
    /// &mut self.parts` loop wrote nothing. The slots appeared later, this resize
    /// filled them with `DEFAULT`, and the push then wrote translucency 0.0 / NoDraw
    /// false: **the body drew solid under its own motes** until the clearing word's
    /// ramp finally found a non-empty part array (one NoDraw frame — the blink — then
    /// the fade). Seeding here fixes slot creation, re-upload and every whole-list
    /// rebuild at once, because all three arrive through this one call.
    pub fn resize(&mut self, parts: usize) {
        let grew = parts > self.parts.len();
        self.parts.resize(parts, PartTerms::DEFAULT);
        if grew {
            // The object's own terms, down every part — the same walk the setters do.
            let (t, owner) = (self.translucency, self.owner);
            for p in &mut self.parts {
                owner.set_part_translucency(p, t.max(owner.translucency_original));
            }
        }
    }

    /// Is anything here different from a freshly built object's? The caller pushes
    /// to the device only while this is true (or while it has just become false).
    pub fn is_default(&self) -> bool {
        self.translucency == 0.0 && self.parts.iter().all(|p| *p == PartTerms::DEFAULT)
    }

    /// Item OD2 — a freshly built object's two words, and `CPhysicsObj::
    /// set_description`'s translucency run (`render/camera.md` §3.7.1 item 2 (b), (c),
    /// (g), (h)): the constructor seeds the record 0.0 and every part is new (its
    /// material default); the floor is `owner`'s, set from the `PhysicsDesc` field;
    /// then ONLY when that value `!= 0.0` the record is SET to it (no `max` — the floor
    /// is being set, not applied) and every part takes it — so the object is drawn
    /// translucent from its create, before any setter runs. A `CLOAKED_PS` owner's
    /// parts skip the push (gate (a)) and stay at their default.
    pub fn describe(&mut self, owner: OwnerTerms) {
        self.owner = owner;
        self.translucency = 0.0;
        self.parts.fill(PartTerms::DEFAULT);
        let v = owner.translucency_original;
        if v != 0.0 {
            self.translucency = v;
            for p in &mut self.parts {
                owner.set_part_translucency(p, v);
            }
        }
    }

    /// Item CLONE1 (U81) — `CPhysicsObj::MorphToExistingObject(src)`'s translucency run
    /// (`render/camera.md` §3.7.1 item 2 (e)), on the examination / paper-doll copy that
    /// `makeObject(src)` has just constructed (item 2 (b): both words 0.0, every part new):
    /// the record AND the floor are both set from the SOURCE's floor — the source's record
    /// is never read, so a copy of a faded player draws at the player's floor, not at its
    /// fade — then the `!= 0.0 → max → push` tail, every part through gate (a). The copy's
    /// state is the constructor's (item 2 (b)'s `0x400C08`), so it is never `CLOAKED_PS`.
    pub fn morph_to_existing_object(&mut self, src_floor: f32, src_scale: f32) {
        self.owner = OwnerTerms {
            translucency_original: src_floor,
            cloaked: false,
            // Item SCALE1 — `ui/widgets.md` §4.7.2 step 2: the morph copies the source's
            // scale; the copy's own `ScaleHook` then starts from it.
            scale: src_scale,
        };
        self.translucency = src_floor;
        self.parts.fill(PartTerms::DEFAULT);
        if self.translucency != 0.0 {
            let owner = self.owner;
            let v = self.translucency.max(owner.translucency_original);
            self.translucency = v;
            for p in &mut self.parts {
                owner.set_part_translucency(p, v);
            }
        }
    }

    /// `CPhysicsObj::SetTranslucencyInternal(v)` — the floor, then
    /// `CPartArray::SetTranslucencyInternal` down every part (§3.4.4 type 1,
    /// §3.4.3 row 20). A part at exactly `1.0` takes the NoDraw arm.
    ///
    /// ONE record, two writers (`render/camera.md` §3.7.1 item 3): the hook's
    /// `process_fp_hook` and the camera's `SetTranslucencyHierarchical` both land
    /// here, and whoever wrote last is what the draw reads.
    ///
    /// Item OD1: the floor is the owner's ObjDesc value (U72), and the record is
    /// written even for a `CLOAKED_PS` owner — only its parts skip (U73).
    pub fn set_translucency_internal(&mut self, v: f32) {
        let owner = self.owner;
        let v = v.max(owner.translucency_original);
        self.translucency = v;
        for p in &mut self.parts {
            owner.set_part_translucency(p, v);
        }
    }
}

/// Item SC1: the next [`Particle::serial`].
static PARTICLE_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// One live particle (`Particle`, §3.5): what `Init` fixed and what `Update`
/// writes each tick.
#[derive(Debug, Clone)]
pub struct Particle {
    /// **Item SC1** — this particle's emission, numbered once when `Init` makes it and never
    /// rewritten. `birthtime` is not an emission marker: an UNLIMITED emitter's `Update`
    /// resets it every tick (§3.5).
    pub serial: u64,
    pub birthtime: f64,
    pub lifetime: f64,
    /// The parent's frame at emission (the object's, or the part's), block-local.
    pub start_frame: Frame,
    /// `start_frame.rotate(parent_offset.origin + offset)` — a world (block-local) vector.
    pub offset: Vec3,
    pub ptype: ParticleType,
    pub a: Vec3,
    pub b: Vec3,
    pub c: Vec3,
    pub start_scale: f32,
    pub final_scale: f32,
    pub start_trans: f32,
    pub final_trans: f32,
    pub lifespan: f64,
    /// The part's frame this tick (block-local to the owner's cell).
    pub frame: Frame,
    /// `part.gfxobj_scale` (uniform).
    pub scale: f32,
    /// `part.SetTranslucency(t)`: 1.0 is NoDraw.
    pub trans: f32,
}

fn quat_of(f: &Frame) -> Quat {
    Quat::from_xyzw(f.quat[1], f.quat[2], f.quat[3], f.quat[0])
}

/// `Frame::localtoglobalvec`: the frame's rotation applied to `v`.
fn rotate_vec(f: &Frame, v: Vec3) -> Vec3 {
    quat_of(f) * v
}

fn lerp(a: f32, b: f32, u: f32) -> f32 {
    a + (b - a) * u
}

impl Particle {
    /// `Particle::Update(type, unlimited, part, frame)` (§3.5).
    fn update(&mut self, phys_now: f64, unlimited: bool, frame: &Frame) {
        if unlimited {
            self.lifetime += phys_now - self.birthtime;
            self.birthtime = phys_now;
        } else {
            self.lifetime = phys_now - self.birthtime;
        }
        let t = self.lifetime as f32;
        let f = Vec3::from_array(frame.origin);
        let o = self.offset;
        let (a, b, c) = (self.a, self.b, self.c);
        // A non-rotating mote's part keeps the identity rotation its
        // constructor seeded (§3.5 A·R522): only the 4/9/11 arm writes the
        // whole frame; every other arm writes the origin alone.
        let mut out = Frame {
            origin: frame.origin,
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let origin = match self.ptype {
            ParticleType::Still => f + o,
            ParticleType::LocalVelocity | ParticleType::GlobalVelocity => f + o + a * t,
            ParticleType::ParabolicLVGA
            | ParticleType::ParabolicLVLA
            | ParticleType::ParabolicGVGA => f + o + a * t + b * (0.5 * t * t),
            ParticleType::ParabolicLVGAGR
            | ParticleType::ParabolicLVLALR
            | ParticleType::ParabolicGVGAGR => {
                // The whole frame: copied, origin advanced, then
                // `Frame::rotate(C·t)` — the sprite spins about C.
                let p = f + o + a * t + b * (0.5 * t * t);
                let q = ac_types::frame::Quat::new(
                    frame.quat[0],
                    frame.quat[1],
                    frame.quat[2],
                    frame.quat[3],
                );
                if let Some(mut af) = AcFrame::new(p, q) {
                    af.rotate(c * t);
                    let q = af.quat();
                    out.quat = [q.w, q.x, q.y, q.z];
                }
                p
            }
            ParticleType::Swarm => {
                f + o
                    + a * t
                    + Vec3::new(
                        c.x * (b.x * t).cos(),
                        c.y * (b.y * t).sin(),
                        c.z * (b.z * t).cos(),
                    )
            }
            ParticleType::Explode => f + o + (c * a.x + b * t) * t,
            ParticleType::Implode => f + o * (a.x * t).cos() + b * (t * t),
        };
        out.origin = origin.to_array();
        self.frame = out;
        let u = if self.lifetime < self.lifespan {
            (self.lifetime / self.lifespan) as f32
        } else {
            1.0
        };
        self.scale = lerp(self.start_scale, self.final_scale, u);
        self.trans = lerp(self.start_trans, self.final_trans, u);
    }
}

/// What the owner looks like this tick — the App's view of the emitting
/// object: its frame and posed part frames (block-local to `cell`), its
/// viewer distance (`CYpt`) and whether its cell is in view (§3.4.1).
#[derive(Debug, Clone)]
pub struct OwnerPose {
    pub cell: u32,
    pub frame: Frame,
    pub parts: Vec<Frame>,
    /// The camera distance an emitter with no device object reads in place of its
    /// object's `CYpt` (a sky emitter).
    pub viewer_distance: f32,
    /// `cell->IsInView()` as the pose's builder answered it this sweep (a session or sky
    /// object's, rebuilt each sweep). **Item SW3** — `None` for a STATIC's kept pose: its
    /// cell never changes (§3.3 / §3.14), so the test reads the cell's own `in_view` word
    /// at the tick ([`SweepReads::in_view`]) instead of a copy made per sweep.
    pub cell_in_view: Option<bool>,
}

/// **Item SW3 / SW4** — what a sweep's `ShouldDrawParticles` reads, each read in place
/// (`render/particles.md` §3.4.1 / §3.4.3 (4)): the emitter OBJECT's `CYpt` — the word the
/// degrade pass wrote on its device object (`UpdateViewerDistance`, `render/pipeline.md`
/// §3.10.9 W8) — and a cell's `IsInView`. **Item SW4:** both are FIELDS read where they
/// live — the dynamics list's per-object words, the land view's per-cell word — two loads,
/// no closure. The owner's pose is on its own record ([`ObjectEffects::pose`]).
pub struct SweepReads<'a> {
    /// The dynamics list's per-object `CYpt` words (`StaticsRenderer::object_measures`:
    /// `(pass, CYpt, far arm)`, pass 0 = never measured); empty with no list.
    pub cypts: &'a [ac_render::statics::ObjMeasure],
    /// The land cells' `in_view` words; `None` = every cell in view (a viewport scene, a
    /// check: no landscape).
    pub land_view: Option<Option<&'a ac_world::inview::LandView>>,
}

impl SweepReads<'_> {
    /// Every cell in view, no device object (a viewport scene, a check).
    pub const ALL_IN_VIEW: SweepReads<'static> = SweepReads {
        cypts: &[],
        land_view: None,
    };

    /// `physobj->CYpt` of device object `o`, when a pass has measured it.
    fn cypt(&self, o: usize) -> Option<f32> {
        self.cypts.get(o).filter(|m| m.0 != 0).map(|m| m.1)
    }

    /// `CObjCell::IsInView` of `cell` (`world/cells.md` §3.8.2).
    fn in_view(&self, cell: u32) -> bool {
        match self.land_view {
            None => true,
            Some(v) => crate::play::effects::cell_in_view_of(v, cell),
        }
    }
}

impl OwnerPose {
    /// The parent frame an emitter on `part_index` reads: the part's posed
    /// frame, or the object's when `part_index` is −1 (or out of range).
    fn parent_frame(&self, part_index: i32) -> Frame {
        usize::try_from(part_index)
            .ok()
            .and_then(|i| self.parts.get(i))
            .copied()
            .unwrap_or(self.frame)
    }
}

/// `ParticleEmitter` (§3.3–§3.5): a hidden child object with a pool of
/// `max_particles` parts.
#[derive(Debug, Clone)]
pub struct ParticleEmitter {
    pub id: u32,
    pub info: Arc<ParticleEmitterInfo>,
    pub part_index: i32,
    /// The hook's offset frame — the child's frame relative to the parent part.
    pub offset: Frame,
    parts: Vec<Option<Particle>>,
    /// **Item RW1** — the slots this emitter's own events moved into or out of the cell's
    /// shadow-part list since the App last drained them: `(slot, true)` on `EmitParticle`'s
    /// `AddPartToShadowCells`, `(slot, false)` on `KillParticle`'s `RemovePartFromShadowCells`
    /// (§3.4, §3.6). A free slot is in no list (`render/pipeline.md` §3.10.9 (f) 4).
    shadow_events: Vec<(usize, bool)>,
    creation_time: f64,
    last_emit_time: f64,
    last_emit_offset: Vec3,
    total_emitted: u32,
    num_particles: u32,
    stopped: bool,
    pub degraded_out: bool,
    /// **Item SW3** — the emitter's own object (`ParticleEmitter::physobj`): its device
    /// object in the dynamics list, bound when the App builds it and unbound when it is
    /// dropped or parked. `ShouldDrawParticles` reads that object's `CYpt` in place
    /// (`particles.md` §3.4.2 arm 3, EM2); `None` for an emitter with no device object
    /// (a sky emitter, one parked with its cell), which reads the owner's camera
    /// distance as before.
    pub object: Option<usize>,
    /// **Item MM1 (0)** — the emitter object's `CYpt` as its last device object held it
    /// when that object was dropped (a park, a family rebuild, a whole-list rebuild). The
    /// record's field PERSISTS in retail — the last value the degrade pass wrote, never
    /// re-derived (`particles.md` §3.4.2 step 3, *"keeps a stale `CYpt`"*; §3.4.3) — and a
    /// device object built again carries it until a pass measures the new one.
    pub cypt_kept: Option<f32>,
    /// Item EM2: this tick's test failed for the first time — `SetNoDraw(1)`
    /// was raised (arm 4); the one device write a frozen emitter still owes.
    pub just_frozen: bool,
    /// **Item EM3 — an instrument (class D)**: the last tick's §3.4.1 test
    /// inputs as [`Self::update`] read them — the distance compared, whether it
    /// was the object's `CYpt` (else the owner's camera distance), and the
    /// owner cell's `IsInView`. Decides nothing.
    pub em3_test: (f32, bool, bool),
    /// `part_storage[0]->GetMaxDegradeDistance()`: the sprite's second-to-last
    /// degrade level's `max_dist`, or 100.0 without a record.
    pub degrade_distance: f32,
    /// The emitter object's own frame this tick (`owner part ⊕ offset`).
    pub frame: Frame,
    /// `SetNoDraw(1)` on the emitter object: every part NoDraw (§3.4).
    pub no_draw: bool,
    /// `m_bExaminationObject` (`CPhysicsObj+0x2C`) on the emitter's hidden object, copied from
    /// its parent by `set_parent` when the emitter is built (`ui/widgets.md` §4.7.2): §3.4.1's
    /// first test, so the emitter is never culled.
    pub examination: bool,
}

impl ParticleEmitter {
    fn new(
        id: u32,
        info: Arc<ParticleEmitterInfo>,
        part_index: i32,
        offset: Frame,
    ) -> ParticleEmitter {
        let n = info.max_particles.max(1) as usize;
        ParticleEmitter {
            id,
            info,
            part_index,
            offset,
            parts: vec![None; n],
            shadow_events: Vec::new(),
            creation_time: 0.0,
            last_emit_time: 0.0,
            last_emit_offset: Vec3::ZERO,
            total_emitted: 0,
            num_particles: 0,
            stopped: false,
            degraded_out: false,
            object: None,
            cypt_kept: None,
            just_frozen: false,
            em3_test: (f32::MAX, false, false),
            degrade_distance: DEFAULT_DEGRADE_DISTANCE,
            frame: offset,
            no_draw: false,
            examination: false,
        }
    }

    pub fn max_particles(&self) -> usize {
        self.parts.len()
    }
    pub fn num_particles(&self) -> u32 {
        self.num_particles
    }
    pub fn total_emitted(&self) -> u32 {
        self.total_emitted
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }
    pub fn sprite(&self) -> u32 {
        self.info.hw_gfxobj_id
    }
    /// Item EM3 (instrument): `(creation_time, last_emit_time)` — the clocks
    /// `StopEmitter` and `ShouldEmitParticle` compare.
    pub fn em3_clock(&self) -> (f64, f64) {
        (self.creation_time, self.last_emit_time)
    }
    /// The pool, slot by slot: `None` is a free slot (`parts[i]` null).
    pub fn slots(&self) -> &[Option<Particle>] {
        &self.parts
    }

    /// **Item RW1** — the emit / kill shadow events since the last call ([`Self::shadow_events`]).
    pub fn take_shadow_events(&mut self) -> Vec<(usize, bool)> {
        std::mem::take(&mut self.shadow_events)
    }

    /// **Item EM2** — whether this tick left the emitter's parts in a state
    /// the device does not hold yet: every tick that passed the test (the parts
    /// moved, were born or died — §3.4.2 arm 8's re-arm included), or the tick
    /// that froze it (arm 4's `SetNoDraw(1)`). A frozen emitter's parts stay
    /// where they are (arms 5–7): nothing to write.
    pub fn pose_dirty(&self) -> bool {
        !self.degraded_out || self.just_frozen
    }

    /// `render/camera.md` §3.7.1 item 4 — the emitter OBJECT as a child walked by
    /// `SetTranslucencyHierarchical`: its floor (`+0xB8`) is the constructor's 0.0
    /// (no ObjDesc applier ever runs on it — `render/sky.md` §3.6.1's "0.0 on a sky
    /// object", the same constructor), and its part array's non-null slots are its
    /// LIVE particles (§3.3), each through `CPhysicsPart::SetTranslucency`. The
    /// next particle update rewrites `trans` with its own lerp (§3.6).
    pub fn set_translucency_internal(&mut self, v: f32) {
        let v = v.max(0.0);
        for p in self.parts.iter_mut().flatten() {
            p.trans = v;
        }
    }

    fn unlimited(&self) -> bool {
        self.info.is_unlimited()
    }

    /// `ParticleEmitterInfo::ShouldEmitParticle` (§3.4).
    fn should_emit(&self, now: f64) -> bool {
        let info = &self.info;
        if info.total_particles > 0 && self.total_emitted >= info.total_particles {
            return false;
        }
        if self.num_particles >= info.max_particles {
            return false;
        }
        if info.emitter_type & EMITTER_PER_SEC != 0 {
            return now - self.last_emit_time > info.birthrate;
        }
        if info.emitter_type & EMITTER_PER_METER != 0 {
            let d = Vec3::from_array(self.frame.origin) - self.last_emit_offset;
            return f64::from(d.length_squared()) > info.birthrate * info.birthrate;
        }
        false
    }

    /// `ParticleEmitter::StopEmitter` (§3.4).
    fn stop_emitter(&mut self, phys_now: f64) {
        let info = &self.info;
        if (info.total_seconds > 0.0 && self.creation_time + info.total_seconds < phys_now)
            || (info.total_particles != 0 && self.total_emitted >= info.total_particles)
        {
            self.stopped = true;
        }
    }

    /// `ParticleEmitter::EmitParticle` (§3.4): the first free slot, the draws in
    /// the stated order, `Particle::Init`, one `Update`.
    fn emit(&mut self, dice: &mut Dice, now: f64, phys_now: f64, owner: &OwnerPose) {
        let Some(slot) = self.parts.iter().position(|p| p.is_none()) else {
            return;
        };
        let info = self.info.clone();
        let lifespan =
            (info.lifespan + f64::from(dice.roll(-1.0, 1.0)) * info.lifespan_rand).max(0.0);
        let final_trans =
            (info.final_trans + dice.roll(-1.0, 1.0) * info.trans_rand).clamp(0.0, 1.0);
        let start_trans =
            (info.start_trans + dice.roll(-1.0, 1.0) * info.trans_rand).clamp(0.0, 1.0);
        let final_scale = (info.final_scale + dice.roll(-1.0, 1.0) * info.scale_rand)
            .clamp(MINIMUM_SCALE, MAXIMUM_SCALE);
        let start_scale = (info.start_scale + dice.roll(-1.0, 1.0) * info.scale_rand)
            .clamp(MINIMUM_SCALE, MAXIMUM_SCALE);
        let c = Vec3::from_array(info.c)
            * (info.min_c + dice.roll(0.0, 1.0) * (info.max_c - info.min_c));
        let b = Vec3::from_array(info.b)
            * (info.min_b + dice.roll(0.0, 1.0) * (info.max_b - info.min_b));
        let a = Vec3::from_array(info.a)
            * (info.min_a + dice.roll(0.0, 1.0) * (info.max_a - info.min_a));
        // `GetRandomOffset` (§3.4, A·R178): three `RollDice(−1, 1)` make a
        // cube-uniform vector; its component along `offset_dir` is removed,
        // what is left normalised (a degenerate projection → the zero offset),
        // and scaled by a RADIUS uniform in `[min_offset, max_offset]`. The
        // only direction the system draws besides `Explode`'s two angles:
        // `A`/`B`/`C` above are the authored vectors × one scalar each — an
        // emitter has no cone.
        let dir = Vec3::from_array(info.offset_dir);
        let r = Vec3::new(
            dice.roll(-1.0, 1.0),
            dice.roll(-1.0, 1.0),
            dice.roll(-1.0, 1.0),
        );
        let mag = info.min_offset + dice.roll(0.0, 1.0) * (info.max_offset - info.min_offset);
        let offset = {
            let r = r.normalize_or_zero();
            let d = dir.normalize_or_zero();
            let p = r - d * r.dot(d);
            let n = p.normalize_or_zero();
            if n.length_squared() < 1e-12 {
                Vec3::ZERO
            } else {
                n * mag
            }
        };
        // `Particle::Init` (§3.5).
        let start_frame = owner.parent_frame(self.part_index);
        let ptype = info.particle_type().unwrap_or(ParticleType::Still);
        let world_offset = rotate_vec(&start_frame, Vec3::from_array(self.offset.origin) + offset);
        let local = |v: Vec3| rotate_vec(&start_frame, v);
        let (a, b, c, world_offset) = match ptype {
            ParticleType::Still | ParticleType::GlobalVelocity | ParticleType::ParabolicGVGA => {
                (a, b, c, world_offset)
            }
            ParticleType::LocalVelocity => (local(a), b, c, world_offset),
            ParticleType::ParabolicLVGA => (local(a), b, c, world_offset),
            ParticleType::ParabolicLVGAGR => (local(a), b, c, world_offset),
            ParticleType::ParabolicLVLA => (local(a), local(b), c, world_offset),
            ParticleType::ParabolicLVLALR => (local(a), local(b), local(c), world_offset),
            ParticleType::ParabolicGVGAGR => (a, b, c, world_offset),
            ParticleType::Swarm => (local(a), b, c, world_offset),
            ParticleType::Explode => {
                // §3.5 (A·R524): θ (azimuth) then φ (elevation), each
                // `RollDice(−π, π)`, after every EmitParticle draw; C's axes
                // weight the direction before `normalize_check_small` (zero at
                // or below F_EPSILON). Not mapped through start_frame; the
                // burst speed is Aₓ alone.
                let pi = std::f32::consts::PI;
                let theta = dice.roll(-pi, pi);
                let phi = dice.roll(-pi, pi);
                let d = Vec3::new(
                    c.x * theta.cos() * phi.cos(),
                    c.y * theta.sin() * phi.cos(),
                    c.z * phi.sin(),
                );
                let len = d.length();
                let d = if len <= F_EPSILON {
                    Vec3::ZERO
                } else {
                    d / len
                };
                (a, b, d, world_offset)
            }
            ParticleType::Implode => {
                // §3.5 (A·R524): the offset times C componentwise, and the
                // product copied into C; no draw.
                let o = world_offset * c;
                (a, b, o, o)
            }
        };
        let mut p = Particle {
            serial: PARTICLE_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            birthtime: phys_now,
            lifetime: 0.0,
            start_frame,
            offset: world_offset,
            ptype,
            a,
            b,
            c,
            start_scale,
            final_scale,
            start_trans,
            final_trans,
            lifespan,
            frame: start_frame,
            scale: start_scale,
            trans: start_trans,
        };
        p.update(phys_now, self.unlimited(), &start_frame);
        self.parts[slot] = Some(p);
        // `AddPartToShadowCells` (§3.6): the slot enters the cell's shadow-part list.
        self.shadow_events.push((slot, true));
        self.num_particles += 1;
        self.total_emitted += 1;
        self.last_emit_offset = Vec3::from_array(self.frame.origin);
        self.last_emit_time = now;
    }

    /// The child's own frame (§3.3, §3.14): the parent part (or object) ⊕ the hook offset.
    /// Answers the parent frame.
    fn follow_parent(&mut self, owner: &OwnerPose) -> Frame {
        let parent = owner.parent_frame(self.part_index);
        self.frame = combine(&parent, &self.offset, [1.0; 3]);
        parent
    }

    /// `ParticleEmitter::UpdateParticles` (§3.4). Returns whether the emitter
    /// stays alive.
    fn update(
        &mut self,
        dice: &mut Dice,
        now: f64,
        phys_now: f64,
        owner: &OwnerPose,
        reads: &SweepReads<'_>,
    ) -> bool {
        let unlimited = self.unlimited();
        self.just_frozen = false;
        // §3.4.1 `ShouldDrawParticles`: an examination-viewport object first, then the
        // distance and the cell's `IsInView`. Item EM2 (§3.4.2 arms 2–3): the distance
        // is the emitter OBJECT's `CYpt` as the last first pass wrote it — the camera's
        // 3-D distance to the emitter's origin inside 50 m, the land cell centre's 2-D
        // distance beyond — `FLT_MAX` until a draw of an in-view cell wrote it. Item SW3:
        // both words are read in place — the object's `CYpt` off its device object, a
        // static owner's cell's `in_view` off the cell. Item MM1 (0): an object no pass has
        // measured since it was (re)built reads the field as its last object left it, and
        // `FLT_MAX` (the constructor's) if none ever wrote it; an emitter with no device
        // object reads the persisted field too — the owner's distance only when it never had one.
        let cypt = match self.object {
            Some(o) => Some(reads.cypt(o).or(self.cypt_kept).unwrap_or(f32::MAX)),
            None => self.cypt_kept,
        };
        let distance = cypt.unwrap_or(owner.viewer_distance);
        let in_view = owner
            .cell_in_view
            .unwrap_or_else(|| reads.in_view(owner.cell));
        let visible = self.examination || (distance <= self.degrade_distance && in_view);
        self.em3_test = (distance, cypt.is_some(), in_view);
        if !visible {
            if !self.degraded_out {
                self.no_draw = true;
                self.degraded_out = true;
                self.just_frozen = true;
            }
            if unlimited {
                for p in self.parts.iter_mut().flatten() {
                    p.birthtime = phys_now;
                }
                // Item FT3 — §3.4.3 (4): a frozen unlimited emitter's tick is the test and
                // these stores. The sweep that froze it writes its device object once, at
                // the child's frame (§3.3: the parent ⊕ the hook offset).
                if self.just_frozen {
                    self.follow_parent(owner);
                }
                return true;
            }
            self.follow_parent(owner);
            for (i, slot) in self.parts.iter_mut().enumerate() {
                if let Some(p) = slot {
                    p.lifetime = phys_now - p.birthtime;
                    if p.lifetime >= p.lifespan {
                        // `KillParticle`: `RemovePartFromShadowCells`, the slot nulled.
                        *slot = None;
                        self.shadow_events.push((i, false));
                        self.num_particles -= 1;
                    }
                }
            }
            if !self.stopped {
                if self.should_emit(now) {
                    // `RecordParticleEmission`: counted, not created.
                    self.total_emitted += 1;
                    self.last_emit_offset = Vec3::from_array(self.frame.origin);
                    self.last_emit_time = now;
                }
                self.stop_emitter(phys_now);
            }
            return !self.stopped || self.num_particles != 0;
        }
        if self.degraded_out {
            self.degraded_out = false;
            self.no_draw = false;
        }
        let parent = self.follow_parent(owner);
        let frame = if self.info.is_parent_local == 0 {
            None
        } else {
            Some(parent)
        };
        for (i, slot) in self.parts.iter_mut().enumerate() {
            if let Some(p) = slot {
                let f = frame.unwrap_or(p.start_frame);
                p.update(phys_now, unlimited, &f);
                if p.lifetime >= p.lifespan {
                    // `KillParticle`: `RemovePartFromShadowCells`, the slot nulled.
                    *slot = None;
                    self.shadow_events.push((i, false));
                    self.num_particles -= 1;
                }
            }
        }
        if self.stopped {
            self.num_particles != 0
        } else {
            if self.should_emit(now) {
                self.emit(dice, now, phys_now, owner);
            }
            self.stop_emitter(phys_now);
            true
        }
    }
}

/// One object's `ScriptManager` + `ParticleManager` (§3.2, §3.3), its `FPHook` list
/// (`+0x104`, `physics/animation.md` §3.4.4) and the appearance those hooks write.
#[derive(Debug, Clone, Default)]
pub struct ObjectEffects {
    pub scripts: ScriptManager,
    pub fp_hooks: Vec<FpHook>,
    /// The queued `CAnimHook` array at `+0x108` (`physics/animation.md`
    /// §3.4.2 step 2): the hooks of the frames the object's own sequence left
    /// this step, `direction`-filtered by the caller, run on the tick's pass 2
    /// and emptied. Item C1: the player's walk, run and Ready cycles fill it.
    pub anim_hooks: Vec<AnimHook>,
    pub appearance: Appearance,
    pub emitters: BTreeMap<u32, ParticleEmitter>,
    next_emitter_id: u32,
    /// `m_bExaminationObject` (`CPhysicsObj+0x2C`, `ui/widgets.md` §4.7.2): set on a
    /// `CreatureMode` viewport's model; each emitter built afterwards inherits it.
    pub examination: bool,
    /// **Item SW4** — the owner's frames as the emitters read them (§3.3 / §3.14), on the
    /// owner's own record: a static's built once and kept (FT3 / SW3), a mover's written each
    /// sweep. `None`: no pose this tick — the scripts run, the emitters do not move.
    pub pose: Option<OwnerPose>,
}

/// **Item SW4 — the effects records, each at a fixed slot** (`physics/animation.md` §3.18,
/// `render/particles.md` §3.4.2 step 1): the record is the object's own (`CPhysicsObj`'s
/// script and particle managers, its hook lists, its pose), addressed by gid for the events
/// that name one (a wire message, a hook) and by slot by the lists that walk them — the
/// static-animating list (the App's, which holds each static's slot) and the movers' list
/// here (every record not on it, joined at its create, left at its removal). A walk reads the
/// record at its slot; no key is collected and no map is probed per sweep.
#[derive(Debug, Clone, Default)]
pub struct EffectsTable {
    slab: Vec<Option<(u32, ObjectEffects)>>,
    index: HashMap<u32, usize>,
    free: Vec<usize>,
    /// The records not on the static-animating list, in join order; `mover_at` is each
    /// slot's position in it (`usize::MAX` = not listed).
    movers: Vec<usize>,
    mover_at: Vec<usize>,
}

/// [`EffectsTable::entry`]'s answer: `or_default` makes the record when it is absent.
pub struct TableEntry<'a> {
    table: &'a mut EffectsTable,
    gid: u32,
}

impl<'a> TableEntry<'a> {
    pub fn or_default(self) -> &'a mut ObjectEffects {
        let slot = match self.table.index.get(&self.gid) {
            Some(&s) => s,
            None => self.table.insert_new(self.gid),
        };
        &mut self.table.slab[slot].as_mut().expect("indexed").1
    }
}

impl EffectsTable {
    fn insert_new(&mut self, gid: u32) -> usize {
        let slot = match self.free.pop() {
            Some(s) => {
                self.slab[s] = Some((gid, ObjectEffects::default()));
                s
            }
            None => {
                self.slab.push(Some((gid, ObjectEffects::default())));
                self.mover_at.push(usize::MAX);
                self.slab.len() - 1
            }
        };
        self.index.insert(gid, slot);
        self.mover_at[slot] = self.movers.len();
        self.movers.push(slot);
        slot
    }

    fn unlist_mover(&mut self, slot: usize) {
        let at = std::mem::replace(&mut self.mover_at[slot], usize::MAX);
        if at == usize::MAX {
            return;
        }
        self.movers.swap_remove(at);
        if let Some(&moved) = self.movers.get(at) {
            self.mover_at[moved] = at;
        }
    }

    pub fn entry(&mut self, gid: u32) -> TableEntry<'_> {
        TableEntry { table: self, gid }
    }
    pub fn get(&self, gid: &u32) -> Option<&ObjectEffects> {
        self.index
            .get(gid)
            .and_then(|&s| self.slab[s].as_ref())
            .map(|(_, o)| o)
    }
    pub fn get_mut(&mut self, gid: &u32) -> Option<&mut ObjectEffects> {
        let s = *self.index.get(gid)?;
        self.slab[s].as_mut().map(|(_, o)| o)
    }
    pub fn contains_key(&self, gid: &u32) -> bool {
        self.index.contains_key(gid)
    }
    pub fn insert(&mut self, gid: u32, o: ObjectEffects) {
        *self.entry(gid).or_default() = o;
    }
    pub fn remove(&mut self, gid: &u32) -> Option<ObjectEffects> {
        let s = self.index.remove(gid)?;
        self.unlist_mover(s);
        self.free.push(s);
        self.slab[s].take().map(|(_, o)| o)
    }
    pub fn len(&self) -> usize {
        self.index.len()
    }
    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }
    pub fn keys(&self) -> impl Iterator<Item = &u32> + '_ {
        self.slab.iter().flatten().map(|(g, _)| g)
    }
    pub fn values(&self) -> impl Iterator<Item = &ObjectEffects> + '_ {
        self.slab.iter().flatten().map(|(_, o)| o)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&u32, &ObjectEffects)> + '_ {
        self.slab.iter().flatten().map(|(g, o)| (g, o))
    }
    /// The slot `gid`'s record sits at (fixed for the record's life).
    pub fn slot_of(&self, gid: u32) -> Option<usize> {
        self.index.get(&gid).copied()
    }
    /// The record at `slot` and its gid.
    pub fn at_mut(&mut self, slot: usize) -> Option<(u32, &mut ObjectEffects)> {
        self.slab
            .get_mut(slot)
            .and_then(|e| e.as_mut())
            .map(|(g, o)| (*g, o))
    }
    /// **Item SW4** — `CPhysics::AddStaticAnimatingObject`: the record at `slot` is walked
    /// by the static-animating list (the App's) from now on, not by the movers' list.
    pub fn list_static(&mut self, slot: usize) {
        if slot < self.mover_at.len() {
            self.unlist_mover(slot);
        }
    }
}

impl std::ops::Index<&u32> for EffectsTable {
    type Output = ObjectEffects;
    fn index(&self, gid: &u32) -> &ObjectEffects {
        self.get(gid).expect("no such effects record")
    }
}

/// What a tick changed on the draw side.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// An emitter was built: the App makes its hidden `max_particles`-part
    /// sprite object.
    EmitterCreated {
        gid: u32,
        id: u32,
        sprite: u32,
        max_particles: u32,
    },
    /// The emitter is gone (destroyed, or empty after a stop): its object leaves.
    EmitterDestroyed { gid: u32, id: u32 },
    /// **Item RW1** — one particle slot entered (`entered`, its emit) or left (its kill) the
    /// emitter object's shadow cells (§3.4 / §3.6): the App files or unfiles that one part.
    PartShadow {
        gid: u32,
        id: u32,
        slot: usize,
        entered: bool,
    },
    /// A sound hook fired on `gid` (`physics/animation.md` §3.4.4 types 1 / 2 / 21 →
    /// `SoundManager::PlaySoundA`, `audio/sound.md` §3.5.1): the App plays it at the
    /// owner's position (item SN2).
    Sound { gid: u32, sound: HookSound },
    /// **Item TEXV1** — hook 23 `TextureVelocityHook` (`part` none) or 24
    /// `TextureVelocityPartHook` (`part` the one part) fired on `gid` (`physics/animation.md`
    /// §3.4.3 rows 23 / 24, §3.4.5): `CPhysicsObj::SetTextureVelocity` /
    /// `SetPartTextureVelocity` write no part — they walk the part array into
    /// `CPhysics::AddGfxVelocity(part→gfxobj→id, u, v)`, the ONE process-wide registry keyed
    /// by GfxObj DataId. The App holds that registry (`AtmosphereClock::gfx_velocities`,
    /// `render/sky.md` §3.6.2) and the owner's part array, so it makes the writes.
    TextureVelocity {
        gid: u32,
        part: Option<u32>,
        u: f32,
        v: f32,
    },
    /// **Item SCALE1** — hook type 0 (`ScaleHook`, `physics/animation.md` §3.4.3 row 12 /
    /// §3.4.4 type 0) wrote `gid`'s scale: `CPhysicsObj::SetScaleInternal(v)` — `m_scale`
    /// (`+0x114`) := v, then `CPartArray::SetScaleInternal(Vector3(v, v, v))`: the array's
    /// `scale` and every part's `gfxobj_scale = default_scale[i] ⊙ v`; the part origins at the
    /// next `UpdateParts` (`physics/collision.md` A·R418). The App holds the object's
    /// `m_scale` (the directory), its part array (the record) and its collision body, so it
    /// makes the writes (`App::set_object_scale`). The immediate arm (`time < F_EPSILON`,
    /// every shipped site, §3.4.6) and each tick of a ramp arrive the same way.
    Scale { gid: u32, scale: f32 },
}

/// A hook payload's sound, when it is one of the three sound hooks (types 1 / 2 / 21) —
/// the one conversion every hook path uses (the effects tick, the portal tunnel).
pub fn hook_sound(payload: &HookPayload) -> Option<HookSound> {
    match payload {
        HookPayload::Sound { sound_did } => Some(HookSound::Wave { did: *sound_did }),
        HookPayload::SoundTable { sound_type } => Some(HookSound::Table {
            sound_type: *sound_type,
        }),
        HookPayload::SoundTweaked {
            sound_did,
            probability,
            volume,
            ..
        } => Some(HookSound::Tweaked {
            did: *sound_did,
            probability: *probability,
            volume: *volume,
        }),
        _ => None,
    }
}

/// The three sound hooks' payloads, as `Execute` hands them to `PlaySoundA`
/// (`physics/animation.md` §3.4.3–§3.4.4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HookSound {
    /// 1 `SoundHook` — a Wave DID, at `effect_sound_volume`.
    Wave { did: u32 },
    /// 2 `SoundTableHook` — a `SoundType` in the object's own table.
    Table { sound_type: u32 },
    /// 21 `SoundTweakedHook` — record `{DID, probability, (dead), volume}`: the middle
    /// float is never read (§3.4.3's field-order trap).
    Tweaked {
        did: u32,
        probability: f32,
        volume: f32,
    },
}

/// Every object's effects, and the one dice.
pub struct EffectsWorld {
    pub objects: EffectsTable,
    pub records: ParticleRecords,
    pub dice: Dice,
    /// Item LE1 — `SetLightHook::Execute` → `CPhysicsObj::set_lights(on, 0)`
    /// (`physics/animation.md` §3.4.3 row 25, `render/lighting.md` §3.2.1(b)): the
    /// object's `LIGHTING_ON_PS`, set or cleared by the hook itself, in the order the
    /// hooks ran; the App drains it into the same lighting edge a `set_state` takes.
    pub light_hooks: Vec<(u32, bool)>,
    /// **Item EM2 — the last sweep's census**: emitters ticked, of them the
    /// ones past `ShouldDrawParticles` (moved / emitted) and the frozen ones
    /// (`degraded_out`, the §3.4.2 arm).
    pub last_tick: (usize, usize, usize),
    /// **Item FT3** — the emitters whose parts this sweep moved (`pose_dirty`: past
    /// `ShouldDrawParticles`, or frozen by it this sweep), in tick order: the only ones the
    /// App writes to the device. A frozen emitter is not listed (`render/particles.md`
    /// §3.4.3 (4): its tick is the test and the `birthtime` stores, nothing else).
    pub dirty: Vec<(u32, u32)>,
    /// Item SW4: this sweep's census as it accumulates ([`Self::begin_sweep`] →
    /// [`Self::end_sweep`]).
    census: (usize, usize, usize),
}

impl Default for EffectsWorld {
    fn default() -> Self {
        EffectsWorld::new()
    }
}

impl EffectsWorld {
    pub fn new() -> EffectsWorld {
        EffectsWorld {
            objects: EffectsTable::default(),
            records: ParticleRecords::default(),
            dice: Dice::new(1),
            light_hooks: Vec::new(),
            last_tick: (0, 0, 0),
            dirty: Vec::new(),
            census: (0, 0, 0),
        }
    }

    /// `CPhysicsObj::InitDefaults(CSetup*)` step 1 (§3.1): a Setup with a
    /// `default_script_id` plays it the moment the object is created, before
    /// the wire description is applied.
    pub fn object_created(
        &mut self,
        reader: &mut dyn RecordReader,
        gid: u32,
        default_script: Option<u32>,
        now: f64,
    ) {
        if let Some(did) = default_script.filter(|d| *d != 0) {
            self.play_script(reader, gid, did, now);
        }
    }

    /// `CPhysicsObj::play_script_internal(DID)` (§3.2): the manager on demand,
    /// then `AddScript`.
    pub fn play_script(&mut self, reader: &mut dyn RecordReader, gid: u32, did: u32, now: f64) {
        let Some(script) = self.records.script(reader, did) else {
            return;
        };
        self.objects
            .entry(gid)
            .or_default()
            .scripts
            .add_script(now, script);
    }

    /// The object left the world: its emitters' child objects go with it.
    pub fn object_left(&mut self, gid: u32) -> Vec<Change> {
        match self.objects.remove(&gid) {
            Some(o) => o
                .emitters
                .keys()
                .map(|id| Change::EmitterDestroyed { gid, id: *id })
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn has(&self, gid: u32) -> bool {
        self.objects.contains_key(&gid)
    }

    /// The object's `ParticleManager` destroyed, its script manager kept (`ui/barber.md` §5.1
    /// step 4, item BARBER1): every emitter goes (its particle objects with it), and the next
    /// emitter made is a new manager's — `next_emitter_id` re-seeded (§3.3).
    pub fn destroy_particle_manager(&mut self, gid: u32) -> Vec<Change> {
        let Some(o) = self.objects.get_mut(&gid) else {
            return Vec::new();
        };
        let gone = std::mem::take(&mut o.emitters);
        o.next_emitter_id = 0;
        gone.keys()
            .map(|id| Change::EmitterDestroyed { gid, id: *id })
            .collect()
    }

    /// `m_bExaminationObject = 1` on `gid` (`ui/widgets.md` §4.7.2: `MorphToExistingObject`
    /// for a viewport's copy, `gmCG3DView::Update` step 5 for the creator's model).
    pub fn set_examination(&mut self, gid: u32) {
        self.objects.entry(gid).or_default().examination = true;
    }

    /// `CPhysicsObj::add_anim_hook` (§3.4.2 step 2) for `gid`: queue, do not
    /// execute — the tick's pass 2 runs them.
    pub fn queue_anim_hooks(&mut self, gid: u32, hooks: impl IntoIterator<Item = AnimHook>) {
        self.objects
            .entry(gid)
            .or_default()
            .anim_hooks
            .extend(hooks);
    }

    /// The physics tick for every object with effects, for a caller with no static-animating
    /// list (a viewport scene, a check): each record's pose is `poses`' (none = the scripts
    /// run, the emitters do not move), every cell in view, no device object; every record is
    /// a mover ([`Self::tick_movers`]).
    pub fn tick(
        &mut self,
        reader: &mut dyn RecordReader,
        now: f64,
        phys_now: f64,
        poses: &HashMap<u32, OwnerPose>,
    ) -> Vec<Change> {
        for (gid, o) in self.objects.slab.iter_mut().flatten() {
            o.pose = poses.get(gid).cloned();
        }
        let mut changes = Vec::new();
        self.begin_sweep();
        self.tick_movers(
            reader,
            now,
            phys_now,
            &SweepReads::ALL_IN_VIEW,
            &mut changes,
        );
        self.end_sweep();
        changes
    }

    /// Item SW4: every mover's pose cleared — the sweep writes the ones it builds.
    pub fn clear_mover_poses(&mut self) {
        for k in 0..self.objects.movers.len() {
            let slot = self.objects.movers[k];
            if let Some((_, o)) = self.objects.at_mut(slot) {
                o.pose = None;
            }
        }
    }

    /// Item SW4: a sweep starts — no emitter has moved yet, the census is empty.
    pub fn begin_sweep(&mut self) {
        self.dirty.clear();
        self.census = (0, 0, 0);
    }

    /// Item SW4: the sweep's census becomes [`Self::last_tick`].
    pub fn end_sweep(&mut self) {
        self.last_tick = self.census;
    }

    /// **Item SW4 — one static-animating owner's effects step** (`physics/animation.md` §3.18
    /// item 3, `render/particles.md` §3.4.2 step 1), on the record at `slot`, in retail's order:
    /// `ScriptManager::UpdateScripts`, then `ParticleManager::UpdateParticles`, then
    /// `process_hooks` (its `PhysicsObjHook` list, then the queued `CAnimHook`s). The App runs
    /// the owner's `CPartArray::Update` / `grotate` / `UpdatePartsInternal` first.
    ///
    /// **Item SW5:** the record is reached ONCE (`at_mut`), and the three calls read it in
    /// hand. `process_hooks` on a record whose two lists are empty is their two null-head
    /// tests (`physics/animation.md` §3.4.4: pass 1 walks the `+0x104` list from its head,
    /// pass 2 the `+0x108` array up to its count) — nothing taken, swapped or allocated. Only
    /// a hook that ran (a script hook here, or a listed hook) re-reads the record: a hook may
    /// create or destroy an emitter on it, which is that hook's event. `reader` is read only
    /// by a hook that loads a record (a per-read handle: no lock on the walk).
    pub fn tick_static(
        &mut self,
        reader: &mut dyn RecordReader,
        slot: usize,
        now: f64,
        phys_now: f64,
        reads: &SweepReads<'_>,
        changes: &mut Vec<Change>,
    ) {
        let EffectsWorld {
            objects,
            dice,
            dirty,
            census,
            ..
        } = self;
        let Some((gid, o)) = objects.at_mut(slot) else {
            return;
        };
        let scripted = o.scripts.update(now);
        if scripted.is_empty() {
            Self::record_particles(dice, dirty, census, gid, o, now, phys_now, reads, changes);
            if o.fp_hooks.is_empty() && o.anim_hooks.is_empty() {
                return;
            }
        } else {
            self.run_hooks(reader, slot, gid, scripted, now, phys_now, changes);
            self.update_particles(slot, now, phys_now, reads, changes);
        }
        self.process_hooks(reader, slot, gid, now, phys_now, changes);
    }

    /// `CPhysicsObj::process_hooks` on the record at `slot` (`physics/animation.md` §3.4.4):
    /// pass 1 its `PhysicsObjHook` list, then pass 2 its queued `CAnimHook`s, run and emptied.
    fn process_hooks(
        &mut self,
        reader: &mut dyn RecordReader,
        slot: usize,
        gid: u32,
        now: f64,
        phys_now: f64,
        changes: &mut Vec<Change>,
    ) {
        self.process_fp_hooks(reader, slot, gid, now, phys_now, changes);
        let queued = match self.objects.at_mut(slot) {
            Some((_, o)) if !o.anim_hooks.is_empty() => std::mem::take(&mut o.anim_hooks),
            _ => return,
        };
        self.run_hooks(reader, slot, gid, queued, now, phys_now, changes);
    }

    /// **Item SW4 — every record not on the static-animating list** (the session's objects,
    /// the sky's, a viewport's), walked in place in the movers' list: its `PhysicsObjHook`s,
    /// then its queued `CAnimHook`s with its script queue's hooks, then its emitters — the
    /// order these records have always ticked in. A record a hook makes here is walked from
    /// the next sweep.
    pub fn tick_movers(
        &mut self,
        reader: &mut dyn RecordReader,
        now: f64,
        phys_now: f64,
        reads: &SweepReads<'_>,
        changes: &mut Vec<Change>,
    ) {
        let n = self.objects.movers.len();
        let mut k = 0;
        while k < n.min(self.objects.movers.len()) {
            let slot = self.objects.movers[k];
            k += 1;
            let Some((gid, _)) = self.objects.at_mut(slot) else {
                continue;
            };
            // `CPhysicsObj::process_hooks` PASS 1 (`physics/animation.md` §3.4.4): the
            // `PhysicsObjHook` list at `+0x104` — BEFORE this frame's animation hooks, which
            // is why a `TransparentHook` queued this frame overwrites a ramp still running.
            self.process_fp_hooks(reader, slot, gid, now, phys_now, changes);
            // PASS 2: the queued `CAnimHook`s at `+0x108` (§3.4.2 step 2), then the script
            // queue's own hooks: `ScriptManager::UpdateScripts`, each hook's `Execute`.
            let hooks = self
                .objects
                .at_mut(slot)
                .map(|(_, o)| {
                    let mut h = std::mem::take(&mut o.anim_hooks);
                    h.extend(o.scripts.update(now));
                    h
                })
                .unwrap_or_default();
            self.run_hooks(reader, slot, gid, hooks, now, phys_now, changes);
            self.update_particles(slot, now, phys_now, reads, changes);
        }
    }

    /// `CPhysicsObj::process_hooks` pass 1 on the record at `slot`: each `FPHook` through
    /// `Execute`; a done one leaves the list (in place — item SW4: the list is the record's,
    /// changed only by what runs).
    fn process_fp_hooks(
        &mut self,
        reader: &mut dyn RecordReader,
        slot: usize,
        gid: u32,
        now: f64,
        phys_now: f64,
        changes: &mut Vec<Change>,
    ) {
        let Some((_, o)) = self.objects.at_mut(slot) else {
            return;
        };
        if o.fp_hooks.is_empty() {
            return;
        }
        let mut fire: Vec<u32> = Vec::new();
        let ObjectEffects {
            fp_hooks,
            appearance,
            ..
        } = o;
        fp_hooks.retain(|h| {
            // The ramps run on `PhysicsTimer::curr_time` (§3.4.4); the eighth member,
            // `CallPES`, is timed on `Timer::cur_time` like the rest of the script queue
            // (`render/particles.md` §3.2).
            let clock = if h.kind == HookKind::CallPes {
                now
            } else {
                phys_now
            };
            let (v, done) = h.execute(clock);
            if h.kind == HookKind::CallPes {
                // `CallPESInternal`: the script plays once, when the rolled pause is up —
                // it is not a per-tick value.
                if done {
                    fire.push(h.userdata);
                }
                return !done;
            }
            Self::process_fp_hook(gid, appearance, h.kind, v, h.userdata, changes);
            !done
        });
        for pes in fire {
            self.play_script(reader, gid, pes, now);
        }
    }

    /// Each hook's `Execute` on the record at `slot`, with its owner's pose.
    #[allow(clippy::too_many_arguments)]
    fn run_hooks(
        &mut self,
        reader: &mut dyn RecordReader,
        slot: usize,
        gid: u32,
        hooks: Vec<AnimHook>,
        now: f64,
        phys_now: f64,
        changes: &mut Vec<Change>,
    ) {
        if hooks.is_empty() {
            return;
        }
        let pose = self.objects.at_mut(slot).and_then(|(_, o)| o.pose.clone());
        for h in hooks {
            self.execute_hook(reader, gid, &h, now, phys_now, pose.as_ref(), changes);
        }
    }

    /// `ParticleManager::UpdateParticles` on the record at `slot`: every emitter's
    /// `UpdateParticles` against the owner's pose (none: they do not move).
    fn update_particles(
        &mut self,
        slot: usize,
        now: f64,
        phys_now: f64,
        reads: &SweepReads<'_>,
        changes: &mut Vec<Change>,
    ) {
        let EffectsWorld {
            objects,
            dice,
            dirty,
            census,
            ..
        } = self;
        let Some((gid, o)) = objects.at_mut(slot) else {
            return;
        };
        Self::record_particles(dice, dirty, census, gid, o, now, phys_now, reads, changes);
    }

    /// `ParticleManager::UpdateParticles` on a record already in hand (item SW5: the
    /// static walk's one lookup).
    #[allow(clippy::too_many_arguments)]
    fn record_particles(
        dice: &mut Dice,
        dirty: &mut Vec<(u32, u32)>,
        census: &mut (usize, usize, usize),
        gid: u32,
        o: &mut ObjectEffects,
        now: f64,
        phys_now: f64,
        reads: &SweepReads<'_>,
        changes: &mut Vec<Change>,
    ) {
        let ObjectEffects { emitters, pose, .. } = o;
        let Some(owner) = pose.as_ref() else {
            return;
        };
        let mut dead = Vec::new();
        for (id, e) in emitters.iter_mut() {
            if !e.update(dice, now, phys_now, owner, reads) {
                dead.push(*id);
            } else if e.pose_dirty() {
                dirty.push((gid, *id));
            }
            // Item RW1: the emitter's own emit / kill events, in this sweep.
            for (slot, entered) in e.take_shadow_events() {
                changes.push(Change::PartShadow {
                    gid,
                    id: *id,
                    slot,
                    entered,
                });
            }
            census.0 += 1;
            if e.degraded_out {
                census.2 += 1;
            } else {
                census.1 += 1;
            }
        }
        for id in dead {
            emitters.remove(&id);
            changes.push(Change::EmitterDestroyed { gid, id });
        }
    }

    /// `CreateParticleHook::Execute` → `CPhysicsObj::create_particle_emitter`
    /// → `ParticleManager::CreateParticleEmitter` (§3.3); `Stop`/`Destroy`
    /// (§3.4); `CallPESHook` (§3.2). Every other hook is S3's and is ignored.
    #[allow(clippy::too_many_arguments)]
    fn execute_hook(
        &mut self,
        reader: &mut dyn RecordReader,
        gid: u32,
        hook: &AnimHook,
        now: f64,
        phys_now: f64,
        owner: Option<&OwnerPose>,
        changes: &mut Vec<Change>,
    ) {
        match &hook.payload {
            HookPayload::CreateParticle {
                hook_type,
                emitter_info,
                part_index,
                offset,
                emitter_id,
            } => {
                let blocking = *hook_type == 26;
                let o = self.objects.entry(gid).or_default();
                if *emitter_id != 0 && o.emitters.contains_key(emitter_id) {
                    if blocking {
                        // `CreateBlockingParticleHook`: refuses when an
                        // emitter of that id is live.
                        return;
                    }
                    // Step 1: an emitter of that id is destroyed first.
                    o.emitters.remove(emitter_id);
                    changes.push(Change::EmitterDestroyed {
                        gid,
                        id: *emitter_id,
                    });
                }
                // Step 2: `SetInfo` returns 0 when `hw_gfxobj_id` is 0 — no emitter.
                let Some(info) = self.records.emitter(reader, *emitter_info) else {
                    return;
                };
                if info.hw_gfxobj_id == 0 {
                    return;
                }
                let o = self.objects.entry(gid).or_default();
                if o.next_emitter_id == 0 {
                    o.next_emitter_id = NEXT_EMITTER_ID_SEED;
                }
                // Step 5: the id — the hook's, or the next allocated.
                let id = if *emitter_id != 0 {
                    *emitter_id
                } else {
                    let id = o.next_emitter_id;
                    o.next_emitter_id = o.next_emitter_id.wrapping_add(1);
                    id
                };
                let part_index = *part_index as i32;
                let mut e = ParticleEmitter::new(id, info.clone(), part_index, *offset);
                // `ParticleEmitter::SetParenting` → `set_parent`: the child takes the parent's
                // `m_bExaminationObject` (`ui/widgets.md` §4.7.2).
                e.examination = o.examination;
                // Step 3/4: parented; `InitEnd` — creation_time, initial_particles.
                e.creation_time = phys_now;
                e.last_emit_time = now;
                if let Some(owner) = owner {
                    let parent = owner.parent_frame(part_index);
                    e.frame = combine(&parent, offset, [1.0; 3]);
                    e.last_emit_offset = Vec3::from_array(e.frame.origin);
                    for _ in 0..info.initial_particles {
                        e.emit(&mut self.dice, now, phys_now, owner);
                    }
                }
                let sprite = info.hw_gfxobj_id;
                let max_particles = info.max_particles;
                o.emitters.insert(id, e);
                changes.push(Change::EmitterCreated {
                    gid,
                    id,
                    sprite,
                    max_particles,
                });
            }
            HookPayload::Particle {
                hook_type,
                emitter_id,
            } => {
                let o = self.objects.entry(gid).or_default();
                match hook_type {
                    // 15 `StopParticleHook`: a fade-out — no more emission,
                    // deleted when the last particle dies.
                    15 => {
                        if let Some(e) = o.emitters.get_mut(emitter_id) {
                            e.stopped = true;
                        }
                    }
                    // 14 `DestroyParticleHook`: the kill.
                    _ => {
                        if o.emitters.remove(emitter_id).is_some() {
                            changes.push(Change::EmitterDestroyed {
                                gid,
                                id: *emitter_id,
                            });
                        }
                    }
                }
            }
            // Types 1 / 2 / 21 (§3.4.4): immediate, on the object — handed to the App,
            // which owns the sound engine and the owner's position (item SN2; U33).
            HookPayload::Sound { .. }
            | HookPayload::SoundTable { .. }
            | HookPayload::SoundTweaked { .. } => {
                if let Some(sound) = hook_sound(&hook.payload) {
                    changes.push(Change::Sound { gid, sound });
                }
            }
            HookPayload::CallPes { pes_did, pause } => {
                if *pause < F_EPSILON {
                    self.play_script(reader, gid, *pes_did, now);
                } else {
                    let delay = self.dice.roll(0.0, *pause);
                    self.objects.entry(gid).or_default().fp_hooks.push(FpHook {
                        kind: HookKind::CallPes,
                        start_time: now,
                        duration: f64::from(delay),
                        start: 0.0,
                        end: 0.0,
                        userdata: *pes_did,
                    });
                }
            }
            // The appearance hooks (`physics/animation.md` §3.4.3 rows 7–12 and 20,
            // §3.4.4): each is one of the seven duration setters, and they all share
            // the two-armed shape in [`EffectsWorld::arm`]. Only `TransparentHook`
            // (20) ships in retail's own scripts — the arrival bubble's two — but the
            // dispatch is built as the table states it, one body.
            HookPayload::Ramp {
                hook_type,
                start,
                end,
                time,
            } => {
                let kind = match hook_type {
                    8 => HookKind::Luminosity,
                    10 => HookKind::Diffusion,
                    20 => HookKind::Translucency,
                    _ => return,
                };
                self.arm(
                    gid,
                    kind,
                    *start,
                    *end,
                    f64::from(*time),
                    0,
                    phys_now,
                    changes,
                );
            }
            HookPayload::RampPart {
                hook_type,
                part,
                start,
                end,
                time,
            } => {
                let kind = match hook_type {
                    9 => HookKind::PartLuminosity,
                    11 => HookKind::PartDiffusion,
                    _ => return,
                };
                self.arm(
                    gid,
                    kind,
                    *start,
                    *end,
                    f64::from(*time),
                    *part,
                    phys_now,
                    changes,
                );
            }
            HookPayload::TransparentPart {
                part,
                start,
                end,
                time,
            } => self.arm(
                gid,
                HookKind::PartTranslucency,
                *start,
                *end,
                f64::from(*time),
                *part,
                phys_now,
                changes,
            ),
            // 25 `SetLightHook`: `set_lights(on, 0)` — immediate, on the object
            // (§3.4.3 row 25); the second int is not read.
            HookPayload::SetLight { on } => self.light_hooks.push((gid, *on != 0)),
            // 23 `TextureVelocityHook` → `SetTextureVelocity(u, v)`, every part's GfxObj; 24
            // `TextureVelocityPartHook` → `SetPartTextureVelocity(part, u, v)`, one part's
            // (§3.4.3 rows 23 / 24). Immediate registration into the global registry (§3.4.5);
            // the scroll itself runs per physics frame, off `UpdateTexVelocity` — item TEXV1.
            HookPayload::TextureVelocity { u, v } => changes.push(Change::TextureVelocity {
                gid,
                part: None,
                u: *u,
                v: *v,
            }),
            HookPayload::TextureVelocityPart { part, u, v } => {
                changes.push(Change::TextureVelocity {
                    gid,
                    part: Some(*part),
                    u: *u,
                    v: *v,
                })
            }
            // 12 `ScaleHook` → `SetScale(end, time)` (§3.4.3 row 12): the record carries no
            // start — the interpolation's start value is the object's CURRENT `m_scale`
            // (§3.4.4), the owner's as the directory last handed it on (item SCALE1,
            // `OwnerTerms::scale`). The write itself is `Change::Scale` (both arms).
            HookPayload::Scale { end, time } => {
                let start = self
                    .objects
                    .get(&gid)
                    .map_or(1.0, |o| o.appearance.owner.scale);
                self.arm(
                    gid,
                    HookKind::Scale,
                    start,
                    *end,
                    f64::from(*time),
                    0,
                    phys_now,
                    changes,
                );
            }
            _ => {}
        }
    }

    /// The seven duration setters' shared body (`physics/animation.md` §3.4.4):
    ///
    /// ```text
    /// if time >= F_EPSILON:  push FPHook{type, curr_time, time, start, end, userdata}
    /// else:                  write the END value at once   # `start` is not read
    /// ```
    ///
    /// A duration of `0.0` never reaches the hook list because the gate sends it to
    /// the immediate arm, and so does a duration below `F_EPSILON` but above zero —
    /// which is exactly how `PS_Hidden`'s `TransparentHook{1.0, 1.0, 0.0}` makes the
    /// body vanish in ONE frame instead of fading.
    #[allow(clippy::too_many_arguments)]
    fn arm(
        &mut self,
        gid: u32,
        kind: HookKind,
        start: f32,
        end: f32,
        time: f64,
        userdata: u32,
        phys_now: f64,
        changes: &mut Vec<Change>,
    ) {
        let o = self.objects.entry(gid).or_default();
        if time >= f64::from(F_EPSILON) {
            o.fp_hooks.push(FpHook {
                kind,
                start_time: phys_now,
                duration: time,
                start,
                end,
                userdata,
            });
        } else {
            Self::process_fp_hook(gid, &mut o.appearance, kind, end, userdata, changes);
        }
    }

    /// `CPhysicsObj::process_fp_hook(type, value, userdata)` — §3.4.4's table, the
    /// per-tick write of each hook type. `CallPes` never arrives here: it plays a
    /// script rather than writing a value, and the tick handles it where the reader is.
    /// Type 0 (`SetScaleInternal(v)`) writes the OWNER's `m_scale` and part array, which
    /// the App holds — it leaves as [`Change::Scale`] (item SCALE1).
    fn process_fp_hook(
        gid: u32,
        a: &mut Appearance,
        kind: HookKind,
        v: f32,
        userdata: u32,
        changes: &mut Vec<Change>,
    ) {
        let part = userdata as usize;
        match kind {
            HookKind::Scale => changes.push(Change::Scale { gid, scale: v }),
            HookKind::Translucency => a.set_translucency_internal(v),
            HookKind::PartTranslucency => {
                let owner = a.owner;
                if let Some(p) = a.parts.get_mut(part) {
                    owner.set_part_translucency(p, v);
                }
            }
            HookKind::Luminosity => {
                for p in &mut a.parts {
                    p.set_luminosity(v);
                }
            }
            HookKind::Diffusion => {
                for p in &mut a.parts {
                    p.set_diffusion(v);
                }
            }
            HookKind::PartLuminosity => {
                if let Some(p) = a.parts.get_mut(part) {
                    p.set_luminosity(v);
                }
            }
            HookKind::PartDiffusion => {
                if let Some(p) = a.parts.get_mut(part) {
                    p.set_diffusion(v);
                }
            }
            HookKind::CallPes => {}
        }
    }

    /// Size an object's part terms to its part array — the caller knows the count
    /// (the device's), this crate does not. Keeps every existing part's state.
    pub fn resize_parts(&mut self, gid: u32, parts: usize) {
        let o = self.objects.entry(gid).or_default();
        if o.appearance.parts.len() != parts {
            o.appearance.resize(parts);
        }
    }

    /// Item OD2 — `set_description`'s translucency run on `gid`'s record
    /// ([`Appearance::describe`]), for an object this client has just (re)built: one
    /// body for the create and the `0xF7DB` rebuild. An object with no record and a
    /// 0.0 floor IS the constructor's state, so no record is made for it.
    pub fn set_description(&mut self, gid: u32, owner: OwnerTerms) {
        if owner.translucency_original == 0.0 && !self.objects.contains_key(&gid) {
            return;
        }
        self.objects
            .entry(gid)
            .or_default()
            .appearance
            .describe(owner);
    }

    /// Item CLONE1 — `MorphToExistingObject(src)`'s translucency run on `gid`'s record
    /// ([`Appearance::morph_to_existing_object`]), for a `CreatureMode` viewport's copy. A
    /// 0.0 source floor with no record IS the constructor's state, so no record is made.
    pub fn morph_to_existing_object(&mut self, gid: u32, src_floor: f32, src_scale: f32) {
        if src_floor == 0.0 && !self.objects.contains_key(&gid) {
            return;
        }
        self.objects
            .entry(gid)
            .or_default()
            .appearance
            .morph_to_existing_object(src_floor, src_scale);
    }

    /// Item OD1: `gid`'s owner terms — the ObjDesc floor and the `CLOAKED_PS` bit —
    /// as the directory holds them, onto its record. The App calls it for every
    /// object with effects before the tick, and for each object the camera's
    /// `SetTranslucencyHierarchical` walks, so no write reads a stale owner.
    pub fn set_owner(&mut self, gid: u32, owner: OwnerTerms) {
        if let Some(o) = self.objects.get_mut(&gid) {
            o.appearance.owner = owner;
        }
    }

    /// One object's animated appearance, for the caller that pushes it to the device.
    pub fn appearance(&self, gid: u32) -> Option<&Appearance> {
        self.objects.get(&gid).map(|o| &o.appearance)
    }

    /// Whether this object has an `FPHook` still running — the ramp is live.
    pub fn has_fp_hooks(&self, gid: u32) -> bool {
        self.objects
            .get(&gid)
            .is_some_and(|o| !o.fp_hooks.is_empty())
    }

    /// **Item SW3** — bind the emitter's own device object ([`ParticleEmitter::object`]):
    /// at the event that builds it, never per sweep.
    pub fn bind_object(&mut self, gid: u32, id: u32, object: usize) {
        if let Some(e) = self
            .objects
            .get_mut(&gid)
            .and_then(|o| o.emitters.get_mut(&id))
        {
            e.object = Some(object);
        }
    }

    /// **Item SW3 / MM1 (0)** — unbind it, at the event that drops or parks it. `last` is
    /// the `CYpt` the dropped object held (`None`: no pass wrote it, the kept value
    /// stands) — the field persists across the drop ([`ParticleEmitter::cypt_kept`]).
    pub fn unbind_object(&mut self, gid: u32, id: u32, last: Option<f32>) {
        if let Some(e) = self
            .objects
            .get_mut(&gid)
            .and_then(|o| o.emitters.get_mut(&id))
        {
            e.object = None;
            if last.is_some() {
                e.cypt_kept = last;
            }
        }
    }

    /// `degrade_distance` for an emitter, once the App has the sprite's degrade
    /// record (§3.3): the second-to-last level's `max_dist`, or 100.0.
    pub fn set_degrade_distance(&mut self, gid: u32, id: u32, distance: f32) {
        if let Some(e) = self
            .objects
            .get_mut(&gid)
            .and_then(|o| o.emitters.get_mut(&id))
        {
            e.degrade_distance = distance;
        }
    }

    /// Every live emitter, `(gid, emitter)`.
    pub fn emitters(&self) -> impl Iterator<Item = (u32, &ParticleEmitter)> {
        self.objects
            .iter()
            .flat_map(|(gid, o)| o.emitters.values().map(move |e| (*gid, e)))
    }
}

/// `GetMaxDegradeDistance` (§3.3): the second-to-last level's `max_dist`, or
/// [`DEFAULT_DEGRADE_DISTANCE`] without a record.
pub fn max_degrade_distance(degrade: Option<&ac_dat::DegradeInfo>) -> f32 {
    match degrade {
        Some(d) if d.levels.len() >= 2 => d.levels[d.levels.len() - 2].max_dist,
        Some(d) if d.levels.len() == 1 => d.levels[0].max_dist,
        _ => DEFAULT_DEGRADE_DISTANCE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::particles::{ScriptHook, EMITTER_PER_SEC};
    use ac_types::DataId;

    struct Recs(HashMap<u32, Vec<u8>>);
    impl RecordReader for Recs {
        fn read_record(&mut self, did: u32) -> Option<Vec<u8>> {
            self.0.get(&did).cloned()
        }
    }

    fn portal_emitter() -> ParticleEmitterInfo {
        ParticleEmitterInfo {
            did: DataId::new(0x3200_02CD),
            reserved: 0,
            emitter_type: EMITTER_PER_SEC,
            particle_type: 9,
            gfxobj_id: 0,
            hw_gfxobj_id: 0x0100_16C8,
            birthrate: 1.0 / 6.0,
            max_particles: 12,
            initial_particles: 0,
            total_particles: 0,
            total_seconds: 0.0,
            lifespan: 2.0,
            lifespan_rand: 0.0,
            offset_dir: [0.0, -0.9988, 0.0499],
            min_offset: 0.0,
            max_offset: 0.1,
            a: [0.0, 0.2, 0.0],
            min_a: 0.7,
            max_a: 1.5,
            b: [0.0; 3],
            min_b: 0.0,
            max_b: 0.0,
            c: [0.0, -0.5, 0.0],
            min_c: 0.5,
            max_c: 1.5,
            start_scale: 5.0,
            final_scale: 0.1,
            scale_rand: 0.2,
            start_trans: 1.0,
            final_trans: 0.4,
            trans_rand: 0.0,
            is_parent_local: 0,
        }
    }

    fn hook(payload: HookPayload) -> AnimHook {
        AnimHook {
            direction: 0,
            payload,
        }
    }

    /// §3.4 (A·R178): `A`/`B`/`C` are the authored vectors × one scalar — no
    /// cone — and the spawn offset lies in the plane ⟂ `offset_dir` at a
    /// radius in `[min_offset, max_offset]`; §3.5: a `*LR` mote's roll axis
    /// is `R·R·c` (`c` mapped by `Init`, mapped again by `Frame::rotate`).
    #[test]
    fn the_spread_has_no_cone_and_the_roll_axis_is_mapped_twice() {
        let mut recs = recs();
        let mut w = EffectsWorld::new();
        w.object_created(&mut recs, 7, Some(0x3300_067A), 0.0);
        let yaw = 37.0f32.to_radians();
        let rq = Quat::from_rotation_z(yaw);
        let f = Frame {
            origin: [10.0, 20.0, 3.0],
            quat: [rq.w, rq.x, rq.y, rq.z],
        };
        let mut poses = HashMap::new();
        poses.insert(
            7,
            OwnerPose {
                cell: 0xA9B4_0021,
                frame: f,
                parts: vec![f],
                viewer_distance: 5.0,
                cell_in_view: Some(true),
            },
        );
        let mut now = 0.0;
        while now < 1.5 {
            w.tick(&mut recs, now, now, &poses);
            now += 1.0 / 30.0;
        }
        let e = w.emitters().next().expect("emitter").1;
        let info = portal_emitter();
        let a_dir = (rq * Vec3::from_array(info.a)).normalize();
        let dir = rq * Vec3::from_array(info.offset_dir).normalize();
        let centre = rq * Vec3::new(0.0, 0.0, 0.15);
        let mut n = 0;
        for p in e.slots().iter().flatten() {
            n += 1;
            // A is the authored vector × a scalar in [min_a, max_a].
            let la = p.a.length();
            assert!(
                p.a.cross(a_dir).length() < 1e-5,
                "a not on the authored line: {:?}",
                p.a
            );
            assert!((0.7 * 0.2 - 1e-4..=1.5 * 0.2 + 1e-4).contains(&la), "{la}");
            // The offset: in the plane ⟂ offset_dir, radius ≤ max_offset.
            let off = p.offset - centre;
            assert!(off.dot(dir).abs() < 1e-5, "off-plane: {off:?}");
            assert!(off.length() <= 0.1 + 1e-5, "{}", off.length());
            // The roll: quat(t) = axis-angle(R·c_mapped · t) ⊗ quat(start),
            // c_mapped = R·c — one map more than the name (§3.5).
            let t = p.lifetime as f32;
            let axis = rq * p.c * t;
            if axis.length() < 1e-6 {
                continue;
            }
            let start = quat_of(&p.start_frame);
            let want = Quat::from_axis_angle(axis.normalize(), axis.length()) * start;
            let got = quat_of(&p.frame);
            assert!(
                (want - got).length() < 1e-4 || (want + got).length() < 1e-4,
                "roll: want {want:?} got {got:?} at t {t}"
            );
        }
        assert!(n >= 8, "{n} motes");
    }

    fn portal_script() -> PhysicsScript {
        PhysicsScript {
            did: DataId::new(0x3300_067A),
            hooks: vec![
                ScriptHook {
                    start_time: 0.0,
                    hook: hook(HookPayload::CreateParticle {
                        hook_type: 13,
                        emitter_info: 0x3200_02CD,
                        part_index: 0,
                        offset: Frame {
                            origin: [0.0, 0.0, 0.15],
                            quat: [1.0, 0.0, 0.0, 0.0],
                        },
                        emitter_id: 0,
                    }),
                },
                ScriptHook {
                    start_time: 0.0,
                    hook: hook(HookPayload::CreateParticle {
                        hook_type: 13,
                        emitter_info: 0x3200_02D6,
                        part_index: 0,
                        offset: Frame {
                            origin: [0.0, 0.0, 0.15],
                            quat: [1.0, 0.0, 0.0, 0.0],
                        },
                        emitter_id: 0,
                    }),
                },
                ScriptHook {
                    start_time: 2.7,
                    hook: hook(HookPayload::CallPes {
                        pes_did: 0x3300_06DA,
                        pause: 0.0,
                    }),
                },
            ],
        }
    }

    fn recs() -> Recs {
        let mut m = HashMap::new();
        m.insert(0x3200_02CD, portal_emitter().encode());
        let mut dead = portal_emitter();
        dead.did = DataId::new(0x3200_02D6);
        dead.hw_gfxobj_id = 0;
        m.insert(0x3200_02D6, dead.encode());
        m.insert(0x3300_067A, portal_script().encode().unwrap());
        let hum = PhysicsScript {
            did: DataId::new(0x3300_06DA),
            hooks: vec![ScriptHook {
                start_time: 2.7,
                hook: hook(HookPayload::CallPes {
                    pes_did: 0x3300_06DA,
                    pause: 0.0,
                }),
            }],
        };
        m.insert(0x3300_06DA, hum.encode().unwrap());
        Recs(m)
    }

    fn pose() -> OwnerPose {
        OwnerPose {
            cell: 0xA9B4_0021,
            frame: Frame {
                origin: [10.0, 20.0, 30.0],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            parts: vec![Frame {
                origin: [10.0, 20.0, 30.0],
                quat: [1.0, 0.0, 0.0, 0.0],
            }],
            viewer_distance: 5.0,
            cell_in_view: Some(true),
        }
    }

    /// §3.2: the queue plays back to back; a script's hooks fire at
    /// `start + hook.start_time` in list order; the self-calling CallPES at
    /// the end is the loop idiom.
    #[test]
    fn the_script_queue_fires_hooks_in_order_and_chains() {
        let mut m = ScriptManager::new();
        let s = Arc::new(portal_script());
        m.add_script(100.0, s.clone());
        assert!(m.update(99.9).is_empty(), "nothing before the start");
        let at0 = m.update(100.0);
        assert_eq!(at0.len(), 2, "both t = 0 creates on the first tick");
        assert!(m.update(102.69).is_empty());
        let end = m.update(102.7);
        assert_eq!(end.len(), 1, "the CallPES at 2.7");
        assert!(m.is_empty(), "the finished script is popped");
        // Two scripts queued together start back to back.
        m.add_script(200.0, s.clone());
        m.add_script(200.0, s.clone());
        assert_eq!(m.queued(), 2);
        let _ = m.update(200.0);
        // One pass: the first script's CallPES at 202.7, then — the queue
        // popped and the next script's first hook already due — its two
        // t = 0 creates, in the SAME `UpdateScripts` (§3.2's `while`).
        assert_eq!(m.update(202.7).len(), 3);
        assert_eq!(m.queued(), 1, "the second started at 202.7");
        assert!(m.update(202.7).is_empty(), "nothing fires twice");
    }

    /// The portal, end to end through the production bodies: the create plays
    /// the Setup's script; the first hook builds ONE emitter (the second is
    /// dead, `hw_gfxobj_id` 0); at 30 Hz the pool fills to twelve motes that
    /// are born in the plane ⟂ `offset_dir`, shrink from 5 toward 0.1 and go
    /// from invisible toward 0.4, each living 2.0 s; the hum re-arms every
    /// 2.7 s forever; nothing ever stops.
    #[test]
    fn the_portal_swirl_from_the_create_to_the_motes() {
        let mut w = EffectsWorld::new();
        let mut r = recs();
        w.object_created(&mut r, 0x7A9B_4080, Some(0x3300_067A), 0.0);
        let mut poses = HashMap::new();
        poses.insert(0x7A9B_4080, pose());
        let mut created = 0;
        let mut destroyed = 0;
        let mut now = 0.0;
        let mut max_live = 0;
        while now < 12.0 {
            for c in w.tick(&mut r, now, now, &poses) {
                match c {
                    Change::EmitterCreated {
                        sprite,
                        max_particles,
                        ..
                    } => {
                        created += 1;
                        assert_eq!(sprite, 0x0100_16C8);
                        assert_eq!(max_particles, 12);
                    }
                    Change::EmitterDestroyed { .. } => destroyed += 1,
                    Change::Sound { .. }
                    | Change::PartShadow { .. }
                    | Change::TextureVelocity { .. }
                    | Change::Scale { .. } => {}
                }
            }
            for (_, e) in w.emitters() {
                max_live = max_live.max(e.num_particles());
                for p in e.slots().iter().flatten() {
                    assert!(
                        (MINIMUM_SCALE - 1e-5..=5.2).contains(&p.scale),
                        "scale {}",
                        p.scale
                    );
                    assert!((0.4 - 1e-4..=1.0).contains(&p.trans), "trans {}", p.trans);
                    assert!(p.lifetime < 2.0 + 1e-9);
                    // Born in the plane ⟂ offset_dir, within 0.1 of the
                    // spawn point (the hook offset rotated by the part frame).
                    let dir = Vec3::from_array(portal_emitter().offset_dir).normalize();
                    let spawn = p.offset - Vec3::new(0.0, 0.0, 0.15);
                    assert!(
                        spawn.dot(dir).abs() < 1e-4,
                        "off the plane by {}",
                        spawn.dot(dir)
                    );
                    assert!(spawn.length() <= 0.1 + 1e-5);
                }
            }
            now += 1.0 / 30.0;
        }
        assert_eq!(
            created, 1,
            "one emitter; the dead second create built nothing"
        );
        assert_eq!(destroyed, 0, "unlimited: never stops, never re-arms");
        // The gate is STRICT (`now − last > birthrate`), so at any finite tick
        // rate the spacing is a hair over 1/6 s and the pool sits at 10–11 of
        // its 12; the cap is never exceeded.
        assert!((10..=12).contains(&max_live), "live {max_live}");
        let e = w.emitters().next().unwrap().1;
        assert!(!e.is_stopped());
        assert!(
            e.total_emitted() >= 58,
            "one every 1/6 s over 12 s: {}",
            e.total_emitted()
        );
        assert_eq!(e.id, NEXT_EMITTER_ID_SEED, "the first allocated id");
        // The hum chained to itself every 2.7 s: the queue never emptied.
        assert!(!w.objects[&0x7A9B_4080].scripts.is_empty());
        // The object leaves: its emitter goes with it.
        let gone = w.object_left(0x7A9B_4080);
        assert_eq!(gone.len(), 1);
    }

    /// §3.4's cull: past `degrade_distance` (or out of view) an UNLIMITED
    /// emitter freezes — every mote's birthtime is reset, nothing ages,
    /// nothing emits — and comes back when the object is in view again.
    #[test]
    fn a_culled_unlimited_emitter_freezes_and_resumes() {
        let mut w = EffectsWorld::new();
        let mut r = recs();
        w.object_created(&mut r, 1, Some(0x3300_067A), 0.0);
        let mut poses = HashMap::new();
        poses.insert(1, pose());
        let mut now = 0.0;
        while now < 3.0 {
            w.tick(&mut r, now, now, &poses);
            now += 1.0 / 30.0;
        }
        let before = w.emitters().next().unwrap().1.num_particles();
        assert!((10..=12).contains(&before), "live {before}");
        poses.get_mut(&1).unwrap().viewer_distance = 500.0;
        while now < 6.0 {
            w.tick(&mut r, now, now, &poses);
            now += 1.0 / 30.0;
        }
        let e = w.emitters().next().unwrap().1;
        assert!(e.no_draw, "SetNoDraw(1) while culled");
        assert_eq!(e.num_particles(), before, "frozen, kept alive");
        poses.get_mut(&1).unwrap().viewer_distance = 5.0;
        w.tick(&mut r, now, now, &poses);
        assert!(!w.emitters().next().unwrap().1.no_draw);
    }

    /// `StopParticleHook` is a fade-out (deleted when empty), `Destroy` the kill,
    /// and a `CreateBlockingParticleHook` refuses while its id is live.
    #[test]
    fn stop_destroy_and_blocking_by_id() {
        let mut w = EffectsWorld::new();
        let mut r = recs();
        let mut poses = HashMap::new();
        poses.insert(1, pose());
        let create = |id: u32, ht: u32| {
            hook(HookPayload::CreateParticle {
                hook_type: ht,
                emitter_info: 0x3200_02CD,
                part_index: 0,
                offset: Frame {
                    origin: [0.0; 3],
                    quat: [1.0, 0.0, 0.0, 0.0],
                },
                emitter_id: id,
            })
        };
        let mut ch = Vec::new();
        w.objects.entry(1).or_default();
        w.execute_hook(
            &mut r,
            1,
            &create(1000, 13),
            0.0,
            0.0,
            poses.get(&1),
            &mut ch,
        );
        assert!(matches!(ch[0], Change::EmitterCreated { id: 1000, .. }));
        w.execute_hook(
            &mut r,
            1,
            &create(1000, 26),
            0.0,
            0.0,
            poses.get(&1),
            &mut ch,
        );
        assert_eq!(ch.len(), 1, "blocking refused: the id is live");
        w.execute_hook(
            &mut r,
            1,
            &create(1000, 13),
            0.0,
            0.0,
            poses.get(&1),
            &mut ch,
        );
        assert!(matches!(ch[1], Change::EmitterDestroyed { id: 1000, .. }));
        assert!(matches!(ch[2], Change::EmitterCreated { id: 1000, .. }));
        // Fill it, then stop: it lives until its last mote dies (2.0 s), then goes.
        let mut now = 0.0;
        while now < 2.5 {
            w.tick(&mut r, now, now, &poses);
            now += 1.0 / 30.0;
        }
        let mut ch = Vec::new();
        w.execute_hook(
            &mut r,
            1,
            &hook(HookPayload::Particle {
                hook_type: 15,
                emitter_id: 1000,
            }),
            now,
            now,
            poses.get(&1),
            &mut ch,
        );
        assert!(ch.is_empty());
        let mut gone_at = None;
        while now < 6.0 {
            if w.tick(&mut r, now, now, &poses)
                .iter()
                .any(|c| matches!(c, Change::EmitterDestroyed { id: 1000, .. }))
            {
                gone_at = Some(now);
                break;
            }
            now += 1.0 / 30.0;
        }
        let t = gone_at.expect("the stopped emitter dies when empty");
        assert!(t > 2.5 && t < 4.7, "at {t}");
        // Destroy is immediate.
        w.execute_hook(&mut r, 1, &create(7, 13), now, now, poses.get(&1), &mut ch);
        let mut ch = Vec::new();
        w.execute_hook(
            &mut r,
            1,
            &hook(HookPayload::Particle {
                hook_type: 14,
                emitter_id: 7,
            }),
            now,
            now,
            poses.get(&1),
            &mut ch,
        );
        assert!(matches!(ch[0], Change::EmitterDestroyed { id: 7, .. }));
    }

    /// `CallPES` with a pause queues an `FPHook` for `RollDice(0, pause)` seconds.
    #[test]
    fn call_pes_with_a_pause_is_delayed() {
        let mut w = EffectsWorld::new();
        let mut r = recs();
        w.objects.entry(1).or_default();
        let mut ch = Vec::new();
        w.execute_hook(
            &mut r,
            1,
            &hook(HookPayload::CallPes {
                pes_did: 0x3300_067A,
                pause: 3.0,
            }),
            10.0,
            10.0,
            None,
            &mut ch,
        );
        assert!(w.objects[&1].scripts.is_empty());
        // The eighth member of the `FPHook` family (§3.4.4): it plays its script
        // once, at `start_time + duration`, rather than ramping a value.
        let h = w.objects[&1].fp_hooks[0];
        assert_eq!(h.kind, HookKind::CallPes);
        let at = h.start_time + h.duration;
        assert!((10.0..=13.0).contains(&at));
        let poses = HashMap::new();
        w.tick(&mut r, at - 0.01, at - 0.01, &poses);
        assert!(w.objects[&1].scripts.is_empty());
        w.tick(&mut r, at, at, &poses);
        assert!(!w.objects[&1].scripts.is_empty(), "played at its time");
    }

    #[test]
    fn the_dice_are_msvc_rand() {
        let mut d = Dice::new(1);
        // srand(1); rand() → 41, 18467, 6334 — the well-known MSVC sequence.
        assert_eq!(d.rand(), 41);
        assert_eq!(d.rand(), 18467);
        assert_eq!(d.rand(), 6334);
        assert_eq!(d.roll(2.0, 2.0), 2.0);
        let v = d.roll(5.0, 1.0);
        assert!((1.0..=5.0).contains(&v), "swapped bounds");
    }
}

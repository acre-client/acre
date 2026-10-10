//! **Item HH13c — `world/objects.md` §3.8.0's `DBOCache`, per record type: a
//! record a live object uses is a HASH HIT, never a DAT read.**
//!
//! Retail keeps one `DBOCache` per DB type (`DBCache::s_ObjCache`, keyed by
//! type id). A record asked for through `DBObj::Get` is found in the cache's
//! table — an in-memory hit for a record any live object already holds — and
//! read from the DAT only when no copy is in memory. When the last holder lets
//! go the record is not destroyed: it is parked on the type's FREE LIST, whole,
//! and destroyed only by `DBOCache::UseTime` — once per frame, the OLDEST
//! free record, and only while the list holds more than the type's IDEAL size
//! and that record was released more than 30.0 s ago — or at once by
//! `FreelistAdd` when the list passes the type's MAXIMUM. The sizes are fixed
//! at startup per type (§3.8.0's table) and nothing changes them at runtime.
//!
//! Before this item the draw thread had no such cache for the records its
//! per-frame bodies ask for: the collision shadow list re-read every
//! creature's Setup from `client_portal.dat` EVERY FRAME
//! (`scene::shadow_cells`, a few hundred lookups a frame in a town), the
//! dynamics tick re-read every object's Setup and every part's palette every
//! 250 ms (`register_dynamics`, `dress_instance`). Retail's `CPhysicsObj`
//! holds its part array with the `CSetup` in it, and `calc_cross_cells`
//! reads no DAT (`crossing.md` §4: the caches are the only bound retail has
//! on its I/O). The consequence was measured in the recorded log
//! (`acre-ce86415-20260922-210908.log`): 38,907–333,972 Setup lookups between
//! two crossing lines, and — because HH13b's frame-scoped draw-first flag
//! makes the worker yield for as long as the draw thread is contending — a
//! compose worker starved to 1.2 + 0.9–3.1 SECONDS per candidate, missing the
//! line at `0xAAB3` three times (`StillComposing`).
//!
//! # What is built
//!
//! [`RecordCache<T>`] — one per record type, held on `Dats` for the DRAW
//! thread (the worker's staging `Dats` gets its own, empty): the table
//! (`HashMap<did, Entry>`), the link count per record, the FIFO free list
//! (oldest first, one stamp per release), and the four operations §3.8.0
//! states:
//!
//! * [`RecordCache::get`] — `DBObj::Get` followed by `DBObj::Release` inside
//!   one call (retail's `CEnvCell::PreFetchCells` shape): a hit hands back
//!   the record; a record on the free list is unlinked and, on the release,
//!   re-parked at the YOUNG end with a fresh stamp (§3.8.0 *Re-promotion*:
//!   "a second release restamps the record and puts it at the young end
//!   again"); a miss reads the DAT once, then parks the new record.
//! * [`RecordCache::acquire`] / [`RecordCache::release`] — a holder's link
//!   (`CPartArray::CreateSetup`'s `DBObj::Get`; the part array's destructor's
//!   `Release`): a linked record never reaches the free list.
//! * [`RecordCache::use_time`] — `DBOCache::UseTime`: after the frame's clock
//!   latch and before the crossing, at most ONE eviction, the oldest, under
//!   the ideal-size AND 30 s conditions.
//! * `FreelistAdd`'s maximum arm: past `max`, the oldest goes now.
//!
//! The sizes are §3.8.0's table (`SETUP` 25 / 100, `PALETTE` 60 / 100,
//! `GFXOBJ` 100 / 200, `SURFACE` 50 / 200 …). The CELL cache is
//! `scene::CellCache` (item HH7b), the same rule over whole expanded cells.
//!
//! **Item PF8 — every record type the world holds, under §3.8.0 (2026-09-29).**
//! This module moved here from `acre::records` so the world crate's own
//! stores can use it: the GFXOBJ records ([`crate::block::MeshCache`]), the
//! CELL and ENVIRONMENT records ([`crate::envcell::CellManager`]) and, in
//! `acre`, the SURFACE records (`Dats::material`). Two link disciplines:
//!
//! * [`RecordCache<T>`] — EXPLICIT links (`acquire` / `release`), for a
//!   holder that is a table the client edits (the visible cell set, the
//!   resident dynamics' Setups).
//! * [`ArcCache<T>`] — links COUNTED BY THE `Arc`: every holder of the record
//!   holds the record's `Arc` (a `DrawablePart`'s mesh, a scene's material),
//!   so `Arc::strong_count` IS `m_numLinks` — one per holder plus the cache's
//!   own. The release is the holder's drop; [`ArcCache::park_released`], run
//!   once per frame after the frame's work with the frame's latched time,
//!   parks every record whose last holder dropped this frame — the same stamp
//!   retail's `FreelistAdd` writes for a release made in pass N. The order
//!   among the records one frame parks is by DID (retail's is the holders'
//!   destruction order, which this client's structure does not carry — a
//!   difference in which of two same-stamp records goes first, nothing drawn).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// `FreelistDef` (§3.8.0): the type's ideal and maximum free-list sizes.
/// `m_bRecycle = false`, `m_bShrink = true` for every type the cell path
/// touches; neither is read by anything this client models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreelistDef {
    pub ideal: usize,
    pub max: usize,
}

/// §3.8.0's table — *The numbers, for every type the cell path touches —
/// identical in both builds* (A·R155, row F1). `(ideal, max)` per DB type.
pub const CELL: FreelistDef = FreelistDef {
    ideal: 20,
    max: 144,
};
pub const LAND_BLOCK: FreelistDef = FreelistDef {
    ideal: 21,
    max: 144,
};
pub const LBI: FreelistDef = FreelistDef {
    ideal: 21,
    max: 144,
};
pub const ENVIRONMENT: FreelistDef = FreelistDef { ideal: 3, max: 15 };
pub const GFXOBJ: FreelistDef = FreelistDef {
    ideal: 100,
    max: 200,
};
pub const SETUP: FreelistDef = FreelistDef {
    ideal: 25,
    max: 100,
};
pub const DEGRADEINFO: FreelistDef = FreelistDef {
    ideal: 80,
    max: 200,
};
pub const SURFACE: FreelistDef = FreelistDef {
    ideal: 50,
    max: 200,
};
pub const SURFACETEXTURE: FreelistDef = FreelistDef {
    ideal: 100,
    max: 400,
};
pub const RENDERSURFACE: FreelistDef = FreelistDef {
    ideal: 100,
    max: 400,
};
pub const PALETTE: FreelistDef = FreelistDef {
    ideal: 60,
    max: 100,
};

/// `world/memory.md` §3.2 S1 (A·R442, item MM4) — the types beyond the cell path, read
/// from both images' registration windows.
pub const ANIM: FreelistDef = FreelistDef { ideal: 20, max: 80 };
pub const MTABLE: FreelistDef = FreelistDef { ideal: 3, max: 15 };
pub const SCENE: FreelistDef = FreelistDef {
    ideal: 25,
    max: 100,
};
pub const PARTICLE_EMITTER: FreelistDef = FreelistDef { ideal: 3, max: 15 };
pub const PHYSICS_SCRIPT: FreelistDef = FreelistDef { ideal: 3, max: 15 };
pub const PHYSICS_SCRIPT_TABLE: FreelistDef = FreelistDef { ideal: 3, max: 15 };
pub const STABLE: FreelistDef = FreelistDef { ideal: 2, max: 6 };
pub const WAVE: FreelistDef = FreelistDef { ideal: 3, max: 15 };
pub const CLOTHING: FreelistDef = FreelistDef { ideal: 20, max: 40 };
pub const PAL_SET: FreelistDef = FreelistDef { ideal: 10, max: 40 };
pub const REGION: FreelistDef = FreelistDef { ideal: 3, max: 15 };
/// `world/memory.md` S12.1 (A·R453, item UM3) — the FONT records (DB type 0x2E), S1's 3 / 15.
pub const FONT: FreelistDef = FreelistDef { ideal: 3, max: 15 };

/// §3.8.0: `DBOCache::UseTime`'s dwell, an `.rdata` double — the same 30.0
/// `scene::FREELIST_DWELL_S` carries for the CELL cache.
pub const DWELL_S: f64 = 30.0;

/// **The sabotage arm** (`parity crossing-frame` [h]): every `get` reads the
/// DAT, as the client did before HH13c — the record cache answers nothing.
/// Production never sets it.
pub static PRE_HH13C_UNCACHED_RECORDS: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
struct Entry<T> {
    rec: Arc<T>,
    /// Holders' links (`m_numLinks` less the cache's own one): 0 = parked on
    /// the free list.
    links: u32,
    /// `m_timeStamp`: the frame time of the last release (valid while parked).
    stamp: f64,
}

/// One record type's `DBOCache`. See the module doc.
#[derive(Clone)]
pub struct RecordCache<T> {
    def: FreelistDef,
    table: HashMap<u32, Entry<T>>,
    /// `m_pOldestFree` → `m_pYoungestFree`: the parked records, oldest first.
    free: VecDeque<u32>,
    /// `Timer::cur_time` as this frame latched it.
    now: f64,
    /// Counting only — the gate's and the census line's numbers.
    pub hits: u64,
    pub misses: u64,
    pub destroyed: u64,
}

impl<T> RecordCache<T> {
    pub fn new(def: FreelistDef) -> Self {
        RecordCache {
            def,
            table: HashMap::new(),
            free: VecDeque::new(),
            now: 0.0,
            hits: 0,
            misses: 0,
            destroyed: 0,
        }
    }

    pub fn def(&self) -> FreelistDef {
        self.def
    }

    /// Records in memory (linked + parked), and how many are parked.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    pub fn free_len(&self) -> usize {
        self.free.len()
    }

    /// Whether `did` is in memory (linked or parked).
    pub fn holds(&self, did: u32) -> bool {
        self.table.contains_key(&did)
    }

    /// How many links `did` carries (0 when parked or absent).
    pub fn links(&self, did: u32) -> u32 {
        self.table.get(&did).map_or(0, |e| e.links)
    }

    /// A record in memory, without touching its lifetime (a reader within the frame that
    /// fetched or holds it — item UM1's UI raster).
    pub fn peek(&self, did: u32) -> Option<&Arc<T>> {
        self.table.get(&did).map(|e| &e.rec)
    }

    /// `DBOCache::UseTime` (§3.8.0 *Eviction*): once per frame after the
    /// clock latch — if the free list holds more than the ideal AND its
    /// oldest was released strictly more than 30.0 s ago, destroy that one.
    /// At most one per call. Answers the record destroyed.
    pub fn use_time(&mut self, now: f64) -> Option<u32> {
        self.use_time_record(now).map(|(d, _)| d)
    }

    /// [`Self::use_time`] answering the destroyed record itself (item SC4: a parked
    /// `CLandBlock`'s `Destroy` takes its statics with it).
    pub fn use_time_record(&mut self, now: f64) -> Option<(u32, Arc<T>)> {
        self.now = now;
        let due = self.free.len() > self.def.ideal
            && self
                .free
                .front()
                .and_then(|d| self.table.get(d))
                .is_some_and(|e| e.stamp + DWELL_S < now);
        if !due {
            return None;
        }
        let did = self.free.pop_front()?;
        let e = self.table.remove(&did)?;
        self.destroyed += 1;
        Some((did, e.rec))
    }

    /// `FreelistAdd`: stamp with the frame's time, link at the young end, and
    /// past the maximum destroy the oldest NOW — no clock test on that arm.
    fn freelist_add(&mut self, did: u32) -> Option<(u32, Arc<T>)> {
        if let Some(e) = self.table.get_mut(&did) {
            e.stamp = self.now;
        }
        self.free.push_back(did);
        if self.free.len() > self.def.max {
            if let Some(old) = self.free.pop_front() {
                self.destroyed += 1;
                return self.table.remove(&old).map(|e| (old, e.rec));
            }
        }
        None
    }

    /// `FreelistRemove`: unlink `did` from the free list — a no-op when it is
    /// not on it.
    fn freelist_remove(&mut self, did: u32) {
        if let Some(i) = self.free.iter().position(|d| *d == did) {
            self.free.remove(i);
        }
    }

    /// `DBObj::Get` + `DBObj::Release` inside one call — a TRANSIENT read
    /// (retail's `PreFetchCells` shape): the record if it is in memory or the
    /// DAT has it. A hit on a parked record re-parks it at the young end with
    /// this frame's stamp; a hit on a linked record touches nothing; a miss
    /// loads through `load` (one DAT read), then parks the record. `load`
    /// answering `None` (the DAT has no such record) caches nothing — retail's
    /// `Get` returns NULL and the next ask reads again.
    pub fn get<E>(
        &mut self,
        did: u32,
        load: impl FnOnce() -> Result<Option<T>, E>,
    ) -> Result<Option<Arc<T>>, E> {
        if PRE_HH13C_UNCACHED_RECORDS.load(std::sync::atomic::Ordering::Relaxed) {
            self.misses += 1;
            return Ok(load()?.map(Arc::new));
        }
        if let Some(e) = self.table.get(&did) {
            self.hits += 1;
            let rec = Arc::clone(&e.rec);
            if e.links == 0 {
                // GetIfInMemory unlinks; the Release re-parks, restamped.
                self.freelist_remove(did);
                self.freelist_add(did);
            }
            return Ok(Some(rec));
        }
        self.misses += 1;
        let Some(rec) = load()? else {
            return Ok(None);
        };
        let rec = Arc::new(rec);
        self.table.insert(
            did,
            Entry {
                rec: Arc::clone(&rec),
                links: 0,
                stamp: self.now,
            },
        );
        self.freelist_add(did);
        Ok(Some(rec))
    }

    /// A holder's `DBObj::Get`: the record, linked — a parked record is
    /// unlinked from the free list first (`GetIfInMemory`); a miss loads.
    /// The holder owes a [`Self::release`].
    pub fn acquire<E>(
        &mut self,
        did: u32,
        load: impl FnOnce() -> Result<Option<T>, E>,
    ) -> Result<Option<Arc<T>>, E> {
        if let Some(e) = self.table.get_mut(&did) {
            self.hits += 1;
            let rec = Arc::clone(&e.rec);
            let was_parked = e.links == 0;
            e.links += 1;
            if was_parked {
                self.freelist_remove(did);
            }
            return Ok(Some(rec));
        }
        self.misses += 1;
        let Some(rec) = load()? else {
            return Ok(None);
        };
        let rec = Arc::new(rec);
        self.table.insert(
            did,
            Entry {
                rec: Arc::clone(&rec),
                links: 1,
                stamp: self.now,
            },
        );
        Ok(Some(rec))
    }

    /// A holder's `DBObj::Release`: one link fewer; at zero the record is
    /// parked (`FreeObject` → `FreelistAdd`). A `did` not in memory is
    /// ignored (the holder's `Get` had answered nothing).
    pub fn release(&mut self, did: u32) {
        let Some(e) = self.table.get_mut(&did) else {
            return;
        };
        if e.links == 0 {
            return;
        }
        e.links -= 1;
        if e.links == 0 {
            self.freelist_add(did);
        }
    }

    /// **Item TC1** — `FreeObject` for a record its holder kept OUTSIDE the table (a
    /// `CLandBlock` that `LScape` held while resident, `world/cells.md` §3.5.2.1):
    /// `FreelistAdd` at this frame's stamp — and past the maximum the oldest goes now.
    /// A `did` already here is replaced.
    /// Answers the record past the maximum destroyed at once, if any (item SC4).
    pub fn park_record(&mut self, did: u32, rec: Arc<T>) -> Option<(u32, Arc<T>)> {
        self.freelist_remove(did);
        self.table.insert(
            did,
            Entry {
                rec,
                links: 0,
                stamp: self.now,
            },
        );
        self.freelist_add(did)
    }

    /// **Item TC1** — `GetIfInMemory` for a holder that keeps the record outside the
    /// table: a parked record leaves the free list and the table (a hit); `None` when
    /// it is not in memory (the caller reads the DAT).
    pub fn take(&mut self, did: u32) -> Option<Arc<T>> {
        let e = self.table.remove(&did)?;
        self.freelist_remove(did);
        self.hits += 1;
        Some(e.rec)
    }

    /// The parked records, oldest first, with their release stamps.
    pub fn parked_records(&self) -> impl Iterator<Item = (u32, &Arc<T>, f64)> {
        self.free
            .iter()
            .filter_map(|d| self.table.get(d).map(|e| (*d, &e.rec, e.stamp)))
    }

    /// `Timer::cur_time` as the last [`Self::use_time`] latched it.
    pub fn now(&self) -> f64 {
        self.now
    }

    /// The dids parked on the free list, oldest first (a gate's witness).
    pub fn parked(&self) -> Vec<u32> {
        self.free.iter().copied().collect()
    }
}

/// **The holders' links, as a set the caller REPLACES.** Retail's holder is
/// the `CPartArray` of every live `CPhysicsObj` (one `Get` at `CreateSetup`,
/// one `Release` in the destructor); this client's resident dynamics are a
/// list the tick replaces wholesale (`App::dyn_entries`), so the links are
/// kept as a multiset of dids and brought to the new list's in one pass:
/// an object that entered acquires, one that left releases.
#[derive(Default)]
pub struct Links {
    held: HashMap<u32, u32>,
}

impl Links {
    /// Bring the held links to `wanted` (one per holder, duplicates counted):
    /// `acquire` for every link gained, `release` for every one dropped.
    pub fn retarget<T, E>(
        &mut self,
        cache: &mut RecordCache<T>,
        wanted: impl IntoIterator<Item = u32>,
        mut load: impl FnMut(u32) -> Result<Option<T>, E>,
    ) -> Result<(usize, usize), E> {
        let mut want: HashMap<u32, u32> = HashMap::new();
        for d in wanted {
            *want.entry(d).or_insert(0) += 1;
        }
        let (mut gained, mut dropped) = (0usize, 0usize);
        // Releases first, so a record that moved between holders never
        // touches the free list.
        let dids: Vec<u32> = self.held.keys().copied().collect();
        for d in dids {
            let have = self.held[&d];
            let need = want.get(&d).copied().unwrap_or(0);
            for _ in need..have {
                cache.release(d);
                dropped += 1;
            }
            if need == 0 {
                self.held.remove(&d);
            } else {
                self.held.insert(d, need.min(have));
            }
        }
        for (d, need) in want {
            let have = self.held.get(&d).copied().unwrap_or(0);
            for _ in have..need {
                if cache.acquire(d, || load(d))?.is_some() {
                    gained += 1;
                    *self.held.entry(d).or_insert(0) += 1;
                }
            }
        }
        Ok((gained, dropped))
    }

    /// Distinct records held.
    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }
}

/// A record whose holders are counted by an `Arc` (item PF8): `held` answers
/// whether anything besides the cache holds it — `m_numLinks > 1`.
pub trait Held {
    fn held(&self) -> bool;
}

impl<T> Held for Arc<T> {
    fn held(&self) -> bool {
        Arc::strong_count(self) > 1
    }
}

struct ArcEntry<T> {
    rec: T,
    /// On the free list (no holder at the last scan).
    parked: bool,
    /// `m_timeStamp`: the frame time of the last release (valid while parked).
    stamp: f64,
}

/// **Item PF8 — one record type's `DBOCache` whose links are the record's
/// `Arc`s** (see the module doc). The table, the FIFO free list and
/// `DBOCache::UseTime` are [`RecordCache`]'s; the release is found by
/// [`ArcCache::park_released`]'s once-per-frame scan instead of an explicit
/// `Release` call.
pub struct ArcCache<T: Held> {
    def: FreelistDef,
    table: HashMap<u32, ArcEntry<T>>,
    /// `m_pOldestFree` → `m_pYoungestFree`: the parked records, oldest first.
    free: VecDeque<u32>,
    /// `Timer::cur_time` as this frame latched it.
    now: f64,
    pub hits: u64,
    pub misses: u64,
    pub destroyed: u64,
}

impl<T: Held> ArcCache<T> {
    pub fn new(def: FreelistDef) -> Self {
        ArcCache {
            def,
            table: HashMap::new(),
            free: VecDeque::new(),
            now: 0.0,
            hits: 0,
            misses: 0,
            destroyed: 0,
        }
    }

    pub fn def(&self) -> FreelistDef {
        self.def
    }

    /// Records in memory (held + parked).
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Records on the free list.
    pub fn free_len(&self) -> usize {
        self.free.len()
    }

    /// Records some holder holds (in memory and not parked).
    pub fn held_len(&self) -> usize {
        self.table.len() - self.free.len()
    }

    pub fn holds(&self, did: u32) -> bool {
        self.table.contains_key(&did)
    }

    /// A record in memory, without touching its lifetime (a reader that
    /// already holds it, or a census).
    pub fn peek(&self, did: u32) -> Option<&T> {
        self.table.get(&did).map(|e| &e.rec)
    }

    /// Every record in memory, `(did, record)`, in no order.
    pub fn iter(&self) -> impl Iterator<Item = (u32, &T)> {
        self.table.iter().map(|(d, e)| (*d, &e.rec))
    }

    /// The dids parked on the free list, oldest first.
    pub fn parked(&self) -> Vec<u32> {
        self.free.iter().copied().collect()
    }

    /// A holder's `DBObj::Get`: the record if it is in memory or `load` has it
    /// (one DAT read on a miss). The holder takes the record's `Arc`, which IS
    /// its link; a parked record is unlinked from the free list
    /// (`GetIfInMemory` → `FreelistRemove`). `load` answering `None` caches
    /// nothing — retail's `Get` returns NULL and the next ask reads again.
    pub fn get_or_load<E>(
        &mut self,
        did: u32,
        load: impl FnOnce() -> Result<Option<T>, E>,
    ) -> Result<Option<&T>, E> {
        if self.table.contains_key(&did) {
            self.hits += 1;
            self.freelist_remove(did);
            let e = self.table.get_mut(&did).expect("present");
            e.parked = false;
            return Ok(Some(&e.rec));
        }
        self.misses += 1;
        let Some(rec) = load()? else {
            return Ok(None);
        };
        self.table.insert(
            did,
            ArcEntry {
                rec,
                parked: false,
                stamp: self.now,
            },
        );
        Ok(self.table.get(&did).map(|e| &e.rec))
    }

    /// The end-of-frame release scan (the module doc): every record no holder
    /// holds any more and that is not yet parked goes to the free list at
    /// `now`, by DID; `FreelistAdd`'s maximum arm applies to each. Answers
    /// `(parked now, destroyed by the maximum arm)`.
    pub fn park_released(&mut self, now: f64) -> (usize, Vec<u32>) {
        self.now = now;
        let mut released: Vec<u32> = self
            .table
            .iter()
            .filter(|(_, e)| !e.parked && !e.rec.held())
            .map(|(d, _)| *d)
            .collect();
        released.sort_unstable();
        let mut destroyed = Vec::new();
        let n = released.len();
        for did in released {
            if let Some(v) = self.freelist_add(did) {
                destroyed.push(v);
            }
        }
        (n, destroyed)
    }

    /// `DBOCache::UseTime` (§3.8.0 *Eviction*): once per frame after the
    /// clock latch — if the free list holds more than the ideal AND its
    /// oldest was released strictly more than 30.0 s ago, destroy that one.
    /// At most one per call. A record at the head that some holder took
    /// through its `Arc` without asking the cache (a clone of a holder's
    /// handle) is not free at all — retail's list never held it — so it is
    /// unlinked and the next head is examined in the same call.
    pub fn use_time(&mut self, now: f64) -> Option<u32> {
        self.now = now;
        loop {
            if self.free.len() <= self.def.ideal {
                return None;
            }
            let head = *self.free.front()?;
            let e = self.table.get_mut(&head)?;
            if e.rec.held() {
                e.parked = false;
                self.free.pop_front();
                continue;
            }
            let due = e.stamp + DWELL_S < now;
            if !due {
                return None;
            }
            self.free.pop_front();
            self.table.remove(&head);
            self.destroyed += 1;
            return Some(head);
        }
    }

    /// `FreelistAdd`: stamp with the frame's time, link at the young end, and
    /// past the maximum destroy the oldest NOW — no clock test on that arm.
    /// Answers the record the maximum arm destroyed.
    fn freelist_add(&mut self, did: u32) -> Option<u32> {
        if let Some(e) = self.table.get_mut(&did) {
            e.stamp = self.now;
            e.parked = true;
        }
        self.free.push_back(did);
        while self.free.len() > self.def.max {
            let old = self.free.pop_front()?;
            match self.table.get_mut(&old) {
                // A head some holder re-took through its handle: unlinked, not
                // destroyed (as `use_time`).
                Some(e) if e.rec.held() => {
                    e.parked = false;
                    continue;
                }
                _ => {}
            }
            self.table.remove(&old);
            self.destroyed += 1;
            return Some(old);
        }
        None
    }

    /// `FreelistRemove`: a no-op when `did` is not on the list.
    fn freelist_remove(&mut self, did: u32) {
        if let Some(i) = self.free.iter().position(|d| *d == did) {
            self.free.remove(i);
        }
    }

    /// Everything in memory dropped — `DBCache::FlushFreeObjects` over the
    /// free list AND the held records forgotten (their holders keep their
    /// handles; the next ask re-reads). `Render::FlushGraphicsResources`'
    /// purge-and-restore shape (item OP3).
    pub fn clear(&mut self) {
        self.table.clear();
        self.free.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(ideal: usize, max: usize) -> RecordCache<u32> {
        RecordCache::new(FreelistDef { ideal, max })
    }

    fn ok(v: u32) -> impl FnOnce() -> Result<Option<u32>, ()> {
        move || Ok(Some(v))
    }

    fn never() -> impl FnOnce() -> Result<Option<u32>, ()> {
        || panic!("a hit must not load")
    }

    /// A transient get reads once and is a hit thereafter — the dynamics
    /// tick's Setup is 0 DAT reads on a warm set.
    #[test]
    fn a_second_get_is_a_hash_hit() {
        let mut c = cache(25, 100);
        assert_eq!(*c.get(1, ok(10)).unwrap().unwrap(), 10);
        assert_eq!(*c.get(1, never()).unwrap().unwrap(), 10);
        assert_eq!((c.hits, c.misses), (1, 1));
        assert_eq!(c.free_len(), 1, "a transient get leaves the record parked");
    }

    /// §3.8.0 *Eviction*: over the ideal AND older than 30 s, the oldest,
    /// one per call; a get restamps and moves a record to the young end.
    #[test]
    fn use_time_evicts_the_oldest_past_ideal_and_30s() {
        let mut c = cache(2, 100);
        c.use_time(0.0);
        for d in 1..=3 {
            c.get(d, ok(d)).unwrap();
        }
        assert_eq!(c.parked(), vec![1, 2, 3]);
        assert_eq!(c.use_time(30.0), None, "strict: stamp + 30.0 < now");
        // A get on 1 re-parks it young, so 2 is the oldest now.
        c.use_time(20.0);
        c.get(1, never()).unwrap();
        assert_eq!(c.parked(), vec![2, 3, 1]);
        assert_eq!(c.use_time(30.001), Some(2));
        assert_eq!(c.parked(), vec![3, 1]);
        // At the ideal (2 parked) nothing more goes, however old.
        assert_eq!(c.use_time(1000.0), None);
    }

    /// `FreelistAdd` past the maximum destroys the oldest at once.
    #[test]
    fn past_the_maximum_the_oldest_goes_now() {
        let mut c = cache(1, 3);
        for d in 1..=4 {
            c.get(d, ok(d)).unwrap();
        }
        assert_eq!(c.parked(), vec![2, 3, 4]);
        assert!(!c.holds(1));
        assert_eq!(c.destroyed, 1);
    }

    /// A linked record never reaches the free list; the last release parks it.
    #[test]
    fn a_link_keeps_a_record_off_the_free_list() {
        let mut c = cache(0, 100);
        c.acquire(7, ok(70)).unwrap();
        c.acquire(7, ok(70)).unwrap();
        assert_eq!(c.links(7), 2);
        assert_eq!(c.free_len(), 0);
        c.use_time(1000.0);
        assert!(c.holds(7), "ideal 0 and 1000 s later: still held");
        c.release(7);
        assert_eq!(c.free_len(), 0);
        c.release(7);
        assert_eq!(c.parked(), vec![7]);
        assert_eq!(c.use_time(2000.0), Some(7));
        // A get on a linked record touches the list not at all.
        c.acquire(8, ok(80)).unwrap();
        c.get(8, never()).unwrap();
        assert_eq!(c.free_len(), 0);
    }

    /// `Links::retarget` acquires the gained and releases the dropped, with
    /// duplicates counted per holder.
    #[test]
    fn retarget_brings_the_links_to_the_new_list() {
        let mut c = cache(0, 100);
        let mut l = Links::default();
        let load = |d: u32| -> Result<Option<u32>, ()> { Ok(Some(d)) };
        let (g, d) = l.retarget(&mut c, [1, 1, 2], load).unwrap();
        assert_eq!((g, d), (3, 0));
        assert_eq!((c.links(1), c.links(2)), (2, 1));
        let (g, d) = l.retarget(&mut c, [1, 3], load).unwrap();
        assert_eq!((g, d), (1, 2));
        assert_eq!((c.links(1), c.links(2), c.links(3)), (1, 0, 1));
        assert_eq!(c.parked(), vec![2]);
        let (g, d) = l.retarget(&mut c, std::iter::empty(), load).unwrap();
        assert_eq!((g, d), (0, 2));
        assert_eq!(c.free_len(), 3);
    }

    /// A record the DAT does not have is not cached: the next ask reads again.
    #[test]
    fn an_absent_record_is_not_cached() {
        let mut c = cache(25, 100);
        assert!(c.get(9, || Ok::<_, ()>(None)).unwrap().is_none());
        assert!(!c.holds(9));
        assert_eq!(c.misses, 1);
        assert!(c.get(9, || Ok::<_, ()>(None)).unwrap().is_none());
        assert_eq!(c.misses, 2);
    }
}

//! **Item HH12b — ADR 0010 stage 2: the three DAT containers, shared under a
//! lock held per DAT read.**
//!
//! `docs/adr/0010-off-frame-landscape-compose.md` decided one `Dats`, shared
//! with a worker thread *"under a lock held per DAT read, never across a whole
//! compose"*. HH12a (`a6e354b`) put every DAT touch behind `Dats`' accessor
//! surface; this module is what those accessors now reach.
//!
//! # What is shared, and what is not
//!
//! Only what two threads will SHARE is locked, and that is the three DAT
//! **containers** — the file handles a `Container::read_object` seeks. Every
//! other field of `Dats` (`region`, the mesh / pick / cell / surface caches) is
//! the draw thread's and stays unlocked: HH12c's worker composes into its own
//! staging and the crossing frame swaps the parked result in (the ADR's
//! park/swap). So a [`DatFiles`] holds exactly `cell`, `portal` and the
//! `highres` slot, each behind its own `std::sync::Mutex`, in an `Arc` so
//! `Dats` and, later, the worker hold the same one.
//!
//! # The two ways a lock is taken — both inside this module, never by a caller
//!
//! 1. **A guard for one statement.** `Dats::cell()` / `portal()` / `highres()`
//!    return a [`DatGuard`] (a [`HighresGuard`]) instead of `&mut Container`.
//!    The lock is held exactly as long as the caller's borrow — and because
//!    those accessors take `&mut Dats`, the borrow checker keeps it to ONE
//!    guard per `Dats` at a time on the draw thread, so the draw side can
//!    never hold two of these and deadlock against itself.
//! 2. **A handle that locks per read.** A [`DatSlot`] names one container and
//!    holds no lock; it implements [`ac_dat::DatSource`] by taking the lock
//!    around each `lookup` / `read` and releasing it before it returns. The
//!    `ac_world` traits (`CellSource`, `PortalSource`) and the particle
//!    `RecordReader` are implemented over `DatSource`, so `LScape::update_loadpoint`,
//!    `CellManager::ensure`, `MeshCache::instantiate`, `PortalPool` and every
//!    other compose-side body takes a `DatSlot` and acquires **per read** by
//!    construction. `Dats::parts_mut` hands out slots, not guards: that is how
//!    the 37 multi-handle blocks HH12a listed stopped holding a container across
//!    a whole compose without a line of theirs changing.
//!
//! # The acquisition order — `cell` → `portal` → `highres`
//!
//! The struct's field order. A guard for a later file may be taken while an
//! earlier one is held; never the reverse, and never the same file twice on one
//! thread. Debug builds assert it with a thread-local held set
//! ([`DatFile::acquire`]); a [`DatSlot`] can never nest because each of its
//! calls releases before returning.
//!
//! # What this stage does NOT do
//!
//! No worker, no park, no swap, no caching-policy change, no reordering of any
//! read. Every drawn frame is byte-identical to `a6e354b`'s and the seam's DAT
//! read counts are the same numbers — the map
//! `docs/audits/2026-09-22-item-hh12b-consumption-map.md` carries the diff.

use ac_dat::did::dat_file_id;
use ac_dat::{Container, DatError, DatSource, Entry};
use ac_types::DataId;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// One of the three shared containers, in ACQUISITION ORDER (the discriminant
/// is the bit in the debug held set).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DatFile {
    Cell = 0,
    Portal = 1,
    Highres = 2,
}

/// The three DAT containers, each behind its own mutex — the ONE thing a worker
/// thread and the draw thread will share (ADR 0010).
pub struct DatFiles {
    cell: Mutex<Container<ac_dat::container::DatFile>>,
    portal: Mutex<Container<ac_dat::container::DatFile>>,
    /// `CLCache::m_DatFiles[3]` (`dat/dataid.md` §3.3): the slot always exists;
    /// a FILE is opened into it by [`DatFiles::open_highres`] on the server's
    /// DDD say-so.
    highres: Mutex<Option<Container<ac_dat::container::DatFile>>>,
    /// The high-res file's `GetDatFileID` (0 = nothing opened), readable without
    /// the lock — `CLCache::IsDatFileLoaded`'s answer and the routing's
    /// "is there a slot 3" question, asked before every pool read.
    highres_id: AtomicU64,
}

// ADR 0010's whole point: this type crosses a thread boundary. Asserted here so
// a future field that is not `Send` fails to compile rather than at the worker.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DatFiles>();
};

impl DatFiles {
    pub fn new(
        cell: Container<ac_dat::container::DatFile>,
        portal: Container<ac_dat::container::DatFile>,
    ) -> Arc<Self> {
        Arc::new(DatFiles {
            cell: Mutex::new(cell),
            portal: Mutex::new(portal),
            highres: Mutex::new(None),
            highres_id: AtomicU64::new(0),
        })
    }

    /// The CELL DAT, locked for the guard's life.
    pub fn cell(&self) -> DatGuard<'_> {
        DatFile::Cell.acquire();
        DatGuard {
            g: lock_counted(&self.cell),
            which: DatFile::Cell,
            hold: Hold::start(),
        }
    }

    /// The PORTAL DAT, locked for the guard's life.
    pub fn portal(&self) -> DatGuard<'_> {
        DatFile::Portal.acquire();
        DatGuard {
            g: lock_counted(&self.portal),
            which: DatFile::Portal,
            hold: Hold::start(),
        }
    }

    /// The high-res DAT, locked for the guard's life — `None` (and nothing
    /// held) while no file is open in the slot.
    pub fn highres(&self) -> Option<HighresGuard<'_>> {
        if !self.highres_open() {
            return None;
        }
        DatFile::Highres.acquire();
        let g = lock_counted(&self.highres);
        if g.is_none() {
            // Opened between the flag read and the lock: impossible today (one
            // opener, the draw thread), but the guard must not deref a None.
            drop(g);
            DatFile::Highres.release();
            return None;
        }
        Some(HighresGuard {
            g,
            hold: Hold::start(),
        })
    }

    /// `CLCache::IsDatFileLoaded`'s slot-3 answer without a lock.
    pub fn highres_open(&self) -> bool {
        self.highres_id.load(Ordering::Acquire) != 0
    }

    /// The high-res file's id (`dat/dataid.md` §3.1) — `None` while none is open.
    pub fn highres_file_id(&self) -> Option<u64> {
        match self.highres_id.load(Ordering::Acquire) {
            0 => None,
            id => Some(id),
        }
    }

    /// `CLCache::LoadHighResDat`'s registration: the file into slot 3, its id
    /// published after the file is in place.
    pub fn open_highres(&self, c: Container<ac_dat::container::DatFile>) {
        let i = c.header();
        let id = dat_file_id(i.data_set, i.data_subset);
        DatFile::Highres.acquire();
        *self.highres.lock().unwrap_or_else(PoisonError::into_inner) = Some(c);
        DatFile::Highres.release();
        self.highres_id.store(id, Ordering::Release);
    }

    /// A per-read handle on one of the three files (see the module doc).
    pub fn slot(self: &Arc<Self>, which: DatFile) -> DatSlot {
        DatSlot {
            files: Arc::clone(self),
            which,
        }
    }
}

/// One DAT file's lock. Item FT9: with no worker (ADR 0010 superseded) there is no
/// contention to yield to or to count — a plain acquire.
#[inline]
fn lock_counted<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- HH13b: which RECORDS the draw thread looks up ----------------------------

const LOOKUP_KINDS: usize = 64;
#[allow(clippy::declare_interior_mutable_const)]
const ZERO: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Per file, per record type (`id >> 24`, clamped; cell.dat folded into one
/// bucket): the DRAW thread's lookups since the last take. Counting only —
/// it names which body reads during a worker window (STEP 1(d) of HH13b).
static LOOKUPS: [[std::sync::atomic::AtomicU64; LOOKUP_KINDS]; 3] = [
    [ZERO; LOOKUP_KINDS],
    [ZERO; LOOKUP_KINDS],
    [ZERO; LOOKUP_KINDS],
];

#[inline]
fn note_lookup(which: DatFile, id: DataId) {
    let k = match which {
        DatFile::Cell => 0,
        _ => ((id.raw() >> 24) as usize).min(LOOKUP_KINDS - 1),
    };
    LOOKUPS[which as usize][k].fetch_add(1, Ordering::Relaxed);
    PENDING[which as usize][k].fetch_add(1, Ordering::Relaxed);
    ANY_PENDING.store(true, Ordering::Release);
}

/// The draw thread's lookups since the last call, `(file, type byte, count)`
/// for every non-zero bucket, and reset.
pub fn take_dat_lookups() -> Vec<(DatFile, u8, u64)> {
    let mut out = Vec::new();
    for (f, file) in [DatFile::Cell, DatFile::Portal, DatFile::Highres]
        .into_iter()
        .enumerate()
    {
        for (k, c) in LOOKUPS[f].iter().enumerate() {
            let n = c.swap(0, Ordering::Relaxed);
            if n > 0 {
                out.push((file, k as u8, n));
            }
        }
    }
    out
}

// ---- HH13c: the same census BY STAGE of the play loop ---------------------------

/// The draw thread's lookups since the last stage mark, per file and kind —
/// drained into [`BY_STAGE`] under the mark's name by [`bill_lookups`] (the
/// stage clock calls it from `mark`, so a read is billed exactly as its time
/// is: to the mark that FOLLOWS it).
static PENDING: [[std::sync::atomic::AtomicU64; LOOKUP_KINDS]; 3] = [
    [ZERO; LOOKUP_KINDS],
    [ZERO; LOOKUP_KINDS],
    [ZERO; LOOKUP_KINDS],
];
static BY_STAGE: Mutex<Vec<(&'static str, DatFile, u8, u64)>> = Mutex::new(Vec::new());
/// Item CI1 (BACKLOG #888): a lookup was counted into [`PENDING`] since the last bill —
/// a stage mark with none (the steady frame's ~25) walks no bucket.
static ANY_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Bill the draw thread's lookups since the previous mark to `stage`.
pub fn bill_lookups(stage: &'static str) {
    if !ANY_PENDING.swap(false, Ordering::AcqRel) {
        return;
    }
    let mut moved: Vec<(DatFile, u8, u64)> = Vec::new();
    for (f, file) in [DatFile::Cell, DatFile::Portal, DatFile::Highres]
        .into_iter()
        .enumerate()
    {
        for (k, c) in PENDING[f].iter().enumerate() {
            let n = c.swap(0, Ordering::Relaxed);
            if n > 0 {
                moved.push((file, k as u8, n));
            }
        }
    }
    if moved.is_empty() {
        return;
    }
    let mut by = BY_STAGE.lock().unwrap_or_else(PoisonError::into_inner);
    for (file, k, n) in moved {
        match by
            .iter_mut()
            .find(|(s, f, kk, _)| *s == stage && *f == file && *kk == k)
        {
            Some(row) => row.3 += n,
            None => by.push((stage, file, k, n)),
        }
    }
}

/// The by-stage census since the last call, `(stage, file, kind, count)`,
/// and reset. Lookups no mark has billed yet stay pending.
pub fn take_dat_lookups_by_stage() -> Vec<(&'static str, DatFile, u8, u64)> {
    std::mem::take(&mut *BY_STAGE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// One line: `physics: setup(02) ×412; dyn-snapshot: palette(04) ×330, setup(02) ×110`.
pub fn describe_lookups_by_stage(v: &[(&'static str, DatFile, u8, u64)]) -> String {
    let mut stages: Vec<&'static str> = Vec::new();
    for (s, _, _, _) in v {
        if !stages.contains(s) {
            stages.push(s);
        }
    }
    stages
        .into_iter()
        .map(|st| {
            let rows: Vec<(DatFile, u8, u64)> = v
                .iter()
                .filter(|(s, _, _, _)| *s == st)
                .map(|(_, f, k, n)| (*f, *k, *n))
                .collect();
            format!("{st}: {}", describe_lookups(&rows))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// A record type byte named (`dat/portal.md`'s table), for a census line.
pub fn record_kind_name(kind: u8) -> &'static str {
    match kind {
        0x01 => "gfxobj",
        0x02 => "setup",
        0x03 => "animation",
        0x04 => "palette",
        0x05 => "surftex",
        0x06 => "texture",
        0x08 => "surface",
        0x09 => "motion-table",
        0x0A => "sound",
        0x0D => "environment",
        0x0E => "misc",
        0x0F => "palette-set",
        0x10 => "clothing",
        0x11 => "degrade",
        0x12 => "scene",
        0x13 => "region",
        0x20 => "keymap",
        0x22 => "string-table",
        0x30 => "emitter",
        0x32 => "sound-table",
        0x33 => "pes",
        0x34 => "pes-table",
        0x38 => "ui-layout",
        _ => "other",
    }
}

/// One line: `cell ×12; portal setup(02) ×140, gfxobj(01) ×3`.
pub fn describe_lookups(v: &[(DatFile, u8, u64)]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for file in [DatFile::Cell, DatFile::Portal, DatFile::Highres] {
        let mut items: Vec<String> = v
            .iter()
            .filter(|(f, _, _)| *f == file)
            .map(|(_, k, n)| match file {
                DatFile::Cell => format!("×{n}"),
                _ => format!("{}({k:02x}) ×{n}", record_kind_name(*k)),
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        let name = match file {
            DatFile::Cell => "cell",
            DatFile::Portal => "portal",
            DatFile::Highres => "highres",
        };
        items.sort();
        parts.push(format!("{name} {}", items.join(", ")));
    }
    parts.join("; ")
}

// ---- the debug order assertion ------------------------------------------------

#[cfg(debug_assertions)]
thread_local! {
    /// The files THIS thread holds a guard on, one bit per [`DatFile`].
    static HELD: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

impl DatFile {
    /// Debug builds: panic on an out-of-order (`portal` while `highres` is held)
    /// or re-entrant (`portal` while `portal` is held) acquire. Release builds:
    /// nothing — the lock is a `std::sync::Mutex` and costs what it costs. The
    /// held set is per THREAD: the worker (HH12c) keeps the same order on its
    /// own reads, and a guard held on one thread never enters the other's set.
    #[inline]
    fn acquire(self) {
        #[cfg(debug_assertions)]
        HELD.with(|h| {
            let held = h.get();
            assert!(
                held >> (self as u8) == 0,
                "DAT lock order (item HH12b): acquiring {self:?} while holding {held:#05b} \
                 (bits: cell 0, portal 1, highres 2) — the order is cell → portal → highres, \
                 never the same file twice on one thread"
            );
            h.set(held | 1 << (self as u8));
        });
    }

    #[inline]
    fn release(self) {
        #[cfg(debug_assertions)]
        HELD.with(|h| h.set(h.get() & !(1 << (self as u8))));
    }
}

// ---- the hold census (debug builds, where every gate and probe runs) ----------

/// The longest single hold is ADR 0010's number for this stage: the worst-case
/// wait a draw-side read would take behind a worker's read. Counted in debug
/// builds only (an `Instant` pair per acquisition costs more than the lock
/// itself, 50 ns against 3 ns on this machine); a release build reports zeros.
static HOLDS: AtomicU64 = AtomicU64::new(0);
static HOLD_NANOS: AtomicU64 = AtomicU64::new(0);
static HOLD_MAX_NANOS: AtomicU64 = AtomicU64::new(0);

struct Hold {
    #[cfg(debug_assertions)]
    t0: std::time::Instant,
}

impl Hold {
    #[inline]
    fn start() -> Self {
        Hold {
            #[cfg(debug_assertions)]
            t0: std::time::Instant::now(),
        }
    }

    #[inline]
    fn end(&self) {
        #[cfg(debug_assertions)]
        {
            let n = self.t0.elapsed().as_nanos() as u64;
            HOLDS.fetch_add(1, Ordering::Relaxed);
            HOLD_NANOS.fetch_add(n, Ordering::Relaxed);
            HOLD_MAX_NANOS.fetch_max(n, Ordering::Relaxed);
        }
    }
}

/// `(acquisitions, total ms, longest single hold ms)` since the last call, and
/// reset — the probes' number, like `ac_dat::take_dat_reads`. Zeros in a
/// release build (see [`HOLDS`]).
pub fn take_dat_holds() -> (u64, f64, f64) {
    let n = HOLDS.swap(0, Ordering::Relaxed);
    let t = HOLD_NANOS.swap(0, Ordering::Relaxed);
    let m = HOLD_MAX_NANOS.swap(0, Ordering::Relaxed);
    (n, t as f64 / 1.0e6, m as f64 / 1.0e6)
}

// ---- the guards -------------------------------------------------------------------

/// The CELL or PORTAL container, locked for as long as this lives.
pub struct DatGuard<'a> {
    g: MutexGuard<'a, Container<ac_dat::container::DatFile>>,
    which: DatFile,
    hold: Hold,
}

impl Deref for DatGuard<'_> {
    type Target = Container<ac_dat::container::DatFile>;
    fn deref(&self) -> &Container<ac_dat::container::DatFile> {
        &self.g
    }
}

impl DerefMut for DatGuard<'_> {
    fn deref_mut(&mut self) -> &mut Container<ac_dat::container::DatFile> {
        &mut self.g
    }
}

impl Drop for DatGuard<'_> {
    fn drop(&mut self) {
        self.hold.end();
        self.which.release();
    }
}

impl DatSource for DatGuard<'_> {
    fn lookup(&mut self, id: DataId) -> Result<Option<Entry>, DatError> {
        // HH13c: a guard's lookup is censused like a slot's — HH13b counted
        // the slots alone, so a `dats.portal().setup(..)` site was invisible.
        note_lookup(self.which, id);
        Container::lookup(&mut self.g, id)
    }
    fn read(&mut self, entry: &Entry) -> Result<Vec<u8>, DatError> {
        Container::read(&mut self.g, entry)
    }
}

/// The high-res container, locked for as long as this lives — built only when
/// a file is open in the slot, so the deref cannot miss.
pub struct HighresGuard<'a> {
    g: MutexGuard<'a, Option<Container<ac_dat::container::DatFile>>>,
    hold: Hold,
}

impl Deref for HighresGuard<'_> {
    type Target = Container<ac_dat::container::DatFile>;
    fn deref(&self) -> &Container<ac_dat::container::DatFile> {
        self.g
            .as_ref()
            .expect("HighresGuard is built only over Some")
    }
}

impl DerefMut for HighresGuard<'_> {
    fn deref_mut(&mut self) -> &mut Container<ac_dat::container::DatFile> {
        self.g
            .as_mut()
            .expect("HighresGuard is built only over Some")
    }
}

impl Drop for HighresGuard<'_> {
    fn drop(&mut self) {
        self.hold.end();
        DatFile::Highres.release();
    }
}

impl DatSource for HighresGuard<'_> {
    fn lookup(&mut self, id: DataId) -> Result<Option<Entry>, DatError> {
        Container::lookup(&mut **self, id)
    }
    fn read(&mut self, entry: &Entry) -> Result<Vec<u8>, DatError> {
        Container::read(&mut **self, entry)
    }
}

// ---- the per-read handle ----------------------------------------------------------

/// A handle on one shared container that holds NO lock between calls: every
/// [`DatSource`] call takes the file's lock, does the one read, and releases
/// it before returning. This is ADR 0010's *"held per DAT read, never across a
/// whole compose"* made a type — a body generic over `CellSource` /
/// `PortalSource` / `DatSource` that is handed one of these acquires per read
/// whatever it does in between.
pub struct DatSlot {
    files: Arc<DatFiles>,
    which: DatFile,
}

impl DatSlot {
    /// Which of the three files this names.
    pub fn which(&self) -> DatFile {
        self.which
    }
}

impl DatSource for DatSlot {
    fn lookup(&mut self, id: DataId) -> Result<Option<Entry>, DatError> {
        note_lookup(self.which, id);
        match self.which {
            DatFile::Cell => self.files.cell().lookup(id),
            DatFile::Portal => self.files.portal().lookup(id),
            // No file in the slot: the DID is simply not there, which is what
            // `PortalPool::read`'s `IsMember` probe asks.
            DatFile::Highres => match self.files.highres() {
                Some(mut h) => h.lookup(id),
                None => Ok(None),
            },
        }
    }

    fn read(&mut self, entry: &Entry) -> Result<Vec<u8>, DatError> {
        match self.which {
            DatFile::Cell => self.files.cell().read(entry),
            DatFile::Portal => self.files.portal().read(entry),
            DatFile::Highres => match self.files.highres() {
                Some(mut h) => h.read(entry),
                // Unreachable through a `lookup` that answered `Some`; an
                // entry handed in from elsewhere reads a file that is not open.
                None => Err(DatError::Io(std::io::Error::from(
                    std::io::ErrorKind::NotFound,
                ))),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> Arc<DatFiles> {
        let install = std::env::var("AC_INSTALL").expect("AC_INSTALL for the DAT order test");
        let p = std::path::Path::new(&install);
        let portal = Container::open(&p.join("client_portal.dat")).unwrap();
        let cell = Container::open(&p.join("client_cell_1.dat")).unwrap();
        DatFiles::new(cell, portal)
    }

    /// The order `cell → portal → highres` may nest forwards …
    #[test]
    fn nested_in_order_is_allowed() {
        let f = files();
        let c = f.cell();
        let p = f.portal();
        assert_ne!(c.header().magic, 0);
        assert_ne!(p.header().magic, 0);
        drop(p);
        drop(c);
        // … and the held set is clean afterwards: a fresh acquire of either works.
        let _p = f.portal();
    }

    /// … and a debug build panics on the reverse.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "DAT lock order")]
    fn out_of_order_acquire_panics() {
        let f = files();
        let _p = f.portal();
        let _c = f.cell();
    }

    /// … and on the same file twice (which would otherwise deadlock).
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "DAT lock order")]
    fn reentrant_acquire_panics() {
        let f = files();
        let _a = f.portal();
        let _b = f.portal();
    }

    /// A slot holds nothing between calls: two slots on one file interleave
    /// freely, and a guard can be taken right after a slot's read.
    #[test]
    fn a_slot_holds_no_lock_between_reads() {
        let f = files();
        let mut a = f.slot(DatFile::Portal);
        let mut b = f.slot(DatFile::Portal);
        let region = DataId::new(0x1300_0000);
        let ea = a.lookup(region).unwrap().expect("the region record");
        let eb = b.lookup(region).unwrap().expect("the region record");
        assert_eq!(ea.offset, eb.offset);
        let _g = f.portal();
        // With the guard held, a slot read on the SAME file would deadlock in
        // release and panic in debug — so the test stops here, having shown
        // the slot left nothing held.
    }

    /// The unopened high-res slot answers "not here" to a lookup.
    #[test]
    fn unopened_highres_slot_misses() {
        let f = files();
        assert!(!f.highres_open());
        assert!(f.highres().is_none());
        let mut h = f.slot(DatFile::Highres);
        assert!(h.lookup(DataId::new(0x0600_0001)).unwrap().is_none());
    }
}

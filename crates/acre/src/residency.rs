//! Which cells the physics may collide with: the client's one residency policy.
//!
//! [`Landscapes`] files the core blocks' collision onto one [`WorldLandscape`] — each
//! block's physics face is the ONE land block's own (`LoadedBlock::physics`, item BP1:
//! `world/cells.md` §3.8.1), made, parked, taken back and destroyed by the land-block
//! table with its statics — and each interior cell's physics face is the ONE CELL record's
//! own (`LoadedCell::physics`, item ST8: `world/objects.md` §3.8.0), held on the one CELL
//! store beside the draw's links. `ac-physics` reads
//! residency through [`ac_physics::collide::Landscape::env_cell`] and
//! `physics/collision.md` §3.12(c)/(d) hangs real behaviour off the answer — a
//! resident neighbour is admitted by its own cell BSP, an absent one only by the
//! portal plane — so who decides has to be one place, and this is it.
//!
//! # Why this is a library module and not part of the binaries (roadmap B.9)
//!
//! It used to be a private `struct Landscapes` inside **both** `bin/acre.rs`
//! and `bin/acre-headless` (`main.rs`), 120 near-identical lines each. A Rust binary
//! exports nothing, so no xtask, no test and no parity row could call the policy
//! however much it wanted to — and `client/CLAUDE.md` names exactly that boundary:
//! *"anything that decides what production draws, loads, or sends lives in a lib
//! crate; the binary wires, it does not decide."*
//!
//! **B.9 is what that costs.** The `phys-door` parity row and the `--probe-door`
//! live leg both walk a Holtburg doorway, and both pass — because both prime
//! residency by hand before they walk (`land.add_env_cell(c)` in the row,
//! `ensure_cell(d.interior_cell)` in the leg). Ordinary play primes nothing, and
//! the policy it ran instead never made a building's interior cells resident at
//! all. So `check_building_transit` skipped every entry, the body walked into the
//! Holtburg tavern still holding the **outdoor landcell** id, and the position it
//! reported — `0xA9B40022` at the interior floor's height — is one the server's
//! physics cannot stand a body on. A character logged off there, logged in on retail,
//! and was relocated to its lifestone.
//!
//! Two gates ran a different path than production and neither could see it. The
//! move into the lib is what lets the `phys-report` parity row drive *this* code.

use ac_dat::{Container, RegionDesc};
use ac_physics::collide::WorldLandscape;
use ac_types::DataId;
use ac_world::block::{MeshCache, PhysicsFace};
use ac_world::collide::ObjectList;
use ac_world::envcell::{CellManager, LoadedCell};
use ac_world::lscape::LScape;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

/// Builds block collision out of the user's own DATs, on demand, and keeps one
/// [`WorldLandscape`] with everything loaded so far. The same plumbing the
/// `phys-ground` parity check uses, driven by where the server actually put us.
/// One cell static's registration (`collision.md` §3.8.1(d′)), as it happened.
#[derive(Debug, Clone)]
pub struct StaticRegistration {
    /// The cell whose record lists the object.
    pub home: u32,
    pub did: u32,
    /// Its index in that cell's `static_objects` list — the join the DRAW side
    /// needs, because one cell lists the same DID many times (`envcell.md`
    /// §3.6; item B1).
    pub index: usize,
    /// The CELLARRAY in ADD order, `home` first — resident or not.
    pub cells: Vec<u32>,
    /// Whether a portal to the outside was reached.
    pub outside: bool,
    /// **Item BC1** — the land cells of §3.8.1(e)'s outside rectangle, resident
    /// or not (empty when no portal to the outside was reached).
    pub land_cells: Vec<u32>,
    /// The OTHER cells this surface holds that received the shapes.
    pub filed: Vec<u32>,
    /// How many collision pieces the object contributes to each — its parts
    /// with a physics BSP, else its cylspheres/spheres (§3.9).
    pub shapes: usize,
    /// Every (portal, part) decision that reached point 3.
    pub hops: Vec<ac_physics::collide::registration::Hop>,
}

/// **Which cells may DRAW a cell static** — the CELLARRAY `envcell.md` §3.6's
/// `calc_cross_cells_static` gave it, read by the draw path.
///
/// `world/objects.md` §3.8.2(b): *"a part is drawn by the FIRST cell the
/// traversal reaches — and every traversal runs FAR → NEAR, so that is the
/// FARTHEST registered cell … This is A·R124's 'the farthest cell draws' for
/// statics, and it is the rule for **every** part."* So a cell static is offered
/// by every cell its registration reached, not only by the cell whose record
/// lists it, and `envcell.md` §3.11.3's object pass walks the drawing cell's own
/// `CPartCell` — the shadow parts that registration created.
///
/// It is a trait so the one registration [`Landscapes`] already performs for
/// collision is the one the draw joins on: never a second walk, and a scene
/// built without a residency surface cannot silently fall back to "its own cell
/// only" (item B1).
pub trait CellStaticCells {
    /// The CELLARRAY for the static at `index` in `home`'s `static_objects`
    /// list, `home` first. Empty when the cell has not been registered.
    fn cells_of(&self, home: u32, index: usize) -> &[u32];
    /// **Item DOOR6** — the LAND cells of the same CELLARRAY that hold the static's
    /// shadow (§3.8.1(e)'s rectangle, live entries only, as a landscape static's draw
    /// files its live shadows): `add_shadows_to_cells` (g) puts the static in their object
    /// lists, so a land cell's object pass may draw it (`world/objects.md` §3.8.2(b)).
    /// Empty when it reached none.
    fn land_of(&self, _home: u32, _index: usize) -> &[u32] {
        &[]
    }
}

/// **No registration** — every cell static is offered by its own cell alone.
/// It is the PRE-B1 behaviour and it is wrong wherever a static reaches into a
/// neighbour; it exists so a caller with no residency surface has to say so in
/// its own source rather than get the wrong answer silently. Every use is a
/// `client/docs/04-DERIVED.md` row.
pub struct NoCellRegistration;

impl CellStaticCells for NoCellRegistration {
    fn cells_of(&self, _home: u32, _index: usize) -> &[u32] {
        &[]
    }
}

impl CellStaticCells for Landscapes {
    fn cells_of(&self, home: u32, index: usize) -> &[u32] {
        self.cell_static_cells
            .get(&(home, index))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
    fn land_of(&self, home: u32, index: usize) -> &[u32] {
        self.cell_static_land
            .get(&(home, index))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

pub struct Landscapes {
    cell: Container<ac_dat::container::DatFile>,
    portal: Container<ac_dat::container::DatFile>,
    region: RegionDesc,
    /// **Item ST5 — a STANDALONE residency's one SETUP / GFXOBJ store** (an xtask
    /// probe, a capture: a process with no draw-side `Dats`). `None` in the App,
    /// whose `Landscapes` is handed `Dats`' store at every call
    /// ([`Self::ensure_cell_on`]) — `world/objects.md` §3.8.0: one store per record
    /// type, so the statics' part arrays and the draw read the same records.
    tool_models: Option<MeshCache>,
    /// **Item BP1 — a STANDALONE residency's one land-block table** (radius 1: the 3×3
    /// core). `None` in the App, whose `Landscapes` is handed the scene's `LScape` — the
    /// ONE `CLandBlock` store (`world/cells.md` §3.8.1) — at every call.
    tool_lscape: Option<LScape>,
    /// **Item ST8 — a STANDALONE residency's one CELL store.** `None` in the App, whose
    /// `Landscapes` is handed `Dats`' `CellManager` — the ONE CELL record store
    /// (`world/objects.md` §3.8.0), whose records carry the render face and the physics
    /// face — at every call.
    tool_cells: Option<CellManager>,
    /// Every resident cell static's registration, in load order — what
    /// `stair-registration` checks against the spec's worked example. A
    /// re-registration replaces its entry; a released cell's entries go with it
    /// (item BC1).
    pub registrations: Vec<StaticRegistration>,
    /// `(home cell, static index)` -> that static's CELLARRAY — the same
    /// answer [`Self::registrations`] carries, in the form the draw path joins
    /// on (`world/objects.md` §3.8.2(b): every registered cell may draw the
    /// part, the farthest one does). One registration, read twice; never a
    /// second walk. Shared with the scene as a snapshot ([`Self::registration`]).
    cell_static_cells: std::sync::Arc<std::collections::HashMap<(u32, usize), Vec<u32>>>,
    /// `(home cell, static index)` -> the land cells of its outside rectangle
    /// (§3.8.1(e)) — the rest of the registration `is_completely_visible` reads.
    land_cells_of: std::collections::HashMap<(u32, usize), Vec<u32>>,
    /// **Item DOOR6** — `(home cell, static index)` -> the land cells of
    /// [`Self::land_cells_of`] that took the static's shadow (`add_land_static`), the
    /// draw's land half ([`CellStaticCells::land_of`]); shared with the scene beside
    /// [`Self::cell_static_cells`].
    cell_static_land: std::sync::Arc<std::collections::HashMap<(u32, usize), Vec<u32>>>,
    /// **Item DOOR3** — `(block word, static index)` -> the INTERIOR cells of that landblock
    /// or scenery static's CELLARRAY (`collision.md` §3.8.1(d″)), resident or not, in ADD
    /// order; a static reaching no room has no entry. The block's own copy for the draw is
    /// `LoadedBlock::static_env_cells`, written from this.
    block_env_cells: std::collections::HashMap<(u32, usize), Vec<u32>>,
    /// **Item DOOR3** — the core blocks filed by this change: their statics' first
    /// registration runs after the grab (§3.8.1(d″) step 1's second loop nest).
    entered: Vec<u32>,
    /// **Item BC1 — the 3×3 core** (`world/cells.md` §3.8's band table,
    /// §3.10(i)): the blocks whose lcells are on the surface. Only a full-detail block
    /// has lcells an object can be registered in; every other block answers NULL, as an
    /// unloaded one does. **Item BP1:** each entry is the ONE block's own physics face
    /// (`LoadedBlock::physics` — its collision surface and its stablist), filed from the
    /// table; nothing here is built or kept beyond the block's own record.
    filed: std::collections::BTreeMap<u32, std::sync::Arc<PhysicsFace>>,
    /// **Item BC1 — `CEnvCell::visible_cell_table`**: the interior cells
    /// resident on the surface.
    env_loaded: BTreeSet<u32>,
    /// `CEnvCell::cell_flush_table`: cells demoted on this change, released by
    /// the flush unless the grab rescued them — in demote order (a cell already in it is not
    /// inserted again); [`Self::flush_cells`] walks it in the table's order (item MR1).
    flush: Vec<u32>,
    /// The cells this residency holds whose statics are built (`static_objects != NULL`):
    /// `init_static_objects`' first-load arm has run, the revisit arm runs next — each the
    /// ONE CELL record (item ST8), its statics the record's.
    built: std::collections::HashMap<u32, Arc<LoadedCell>>,
    /// Cells loaded by this change's grab, whose statics the flush builds.
    built_pending: Vec<Arc<LoadedCell>>,
    /// **Item BC2 — the CELL `DBOCache` free list** (`world/objects.md` §3.8.0): each
    /// genuinely released cell, oldest first, with its release stamp (`FreelistAdd`'s
    /// `Timer::cur_time`) and the cell as parked ([`WorldLandscape::park_env_cell`]). Item
    /// ST8: the record parks HELD (`CellManager::hold_physics`) — its statics stay in
    /// [`Self::built`] and their shadows in the world until this list destroys it.
    free: std::collections::VecDeque<(u32, f64, ac_physics::collide::EnvCell)>,
    /// `Timer::cur_time` as [`Self::use_time`] last latched it — the stamp of a release.
    now: f64,
    /// **Item CI1 (tooling)** — what this change of position did, for its one console line.
    hop: HopTally,
    /// **Item SC3** — bumped by every change of position that changed the surface: the
    /// grab after which an object that is not completely visible re-registers.
    residency_gen: u64,
    /// `CellManager::curr_cell` / `load_pos` — the cell the last change took.
    curr: Option<u32>,
    /// **Item BP1** — that change's load point (`portals.md` §4.1 / §4.2): a function of
    /// the cell alone, kept so a frame on the same cell reads no record.
    curr_centre: Option<u32>,
    /// The collision world itself. Public because a caller that wants to *ask*
    /// what is resident — `env_cells()`, `cells()`, `Landscape::env_cell` — is
    /// asking a different question from the loading this type does.
    pub land: WorldLandscape,
    handle: std::sync::Arc<dyn ac_physics::collide::Landscape + Send + Sync>,
}

/// The CELL `DBOCache`'s `FreelistDef` (`world/objects.md` §3.8.0): `m_nIdealSize` 20,
/// `m_nMaxSize` 144, and `UseTime`'s 30.0 s age (item BC2).
pub const CELL_FREE_IDEAL: usize = 20;
pub const CELL_FREE_MAX: usize = 144;
pub const CELL_FREE_AGE: f64 = 30.0;

/// **Item CI1 (tooling — the residency census, `docs/audits/2026-10-02-chapter-3-check.md`
/// BC1)** — what one change of position did to the physics surface, printed as one line
/// ([`Landscapes::ensure_cell_on`]). Counting only; nothing reads it back.
#[derive(Debug, Default, Clone, Copy)]
struct HopTally {
    /// Core blocks whose physics face left the surface / was filed on it.
    blocks_left: usize,
    blocks_filed: usize,
    /// Interior cells moved into the flush table (the old cell's set, a leaving block's stablist).
    demoted: usize,
    /// Grabbed: rescued from the flush table, taken back from the free list, loaded.
    rescued: usize,
    taken_back: usize,
    loaded: usize,
    /// The flush: parked on the CELL free list, destroyed (no park, or past its maximum).
    parked: usize,
    destroyed: usize,
    /// Destroyed by `use_time`'s age test since the previous change (once a pass).
    aged: usize,
    /// The revisit arm: cells walked, statics re-registered (not completely visible).
    revisited: usize,
    reregistered: usize,
    /// The first-load arm: cells whose statics were built, and how many statics.
    first_loads: usize,
    first_statics: usize,
}

/// **Item BC1** — a snapshot of [`Landscapes`]' cell-static registration, for a
/// caller that cannot hold the surface (the scene's outdoor compose): the same
/// map, shared, never a second walk.
#[derive(Clone, Default)]
pub struct CellRegistration(
    std::sync::Arc<std::collections::HashMap<(u32, usize), Vec<u32>>>,
    std::sync::Arc<std::collections::HashMap<(u32, usize), Vec<u32>>>,
);

impl CellStaticCells for CellRegistration {
    fn cells_of(&self, home: u32, index: usize) -> &[u32] {
        self.0.get(&(home, index)).map(Vec::as_slice).unwrap_or(&[])
    }
    fn land_of(&self, home: u32, index: usize) -> &[u32] {
        self.1.get(&(home, index)).map(Vec::as_slice).unwrap_or(&[])
    }
}

impl Landscapes {
    /// A standalone residency with its own store (an xtask probe, a capture).
    pub fn open(install: &Path) -> Result<Landscapes, String> {
        Landscapes::open_with(install, ObjectList::Co1)
    }

    /// **Item ST5** — the App's residency: no store of its own; every call that
    /// builds collision is handed the draw side's ONE store ([`Self::ensure_cell_on`]).
    /// **Item BP1:** nor a land-block table — it is handed the scene's ([`Self::ensure_cell_on`]).
    pub fn open_on_shared_store(install: &Path) -> Result<Landscapes, String> {
        let mut l = Landscapes::open_with(install, ObjectList::Co1)?;
        l.tool_models = None;
        l.tool_lscape = None;
        l.tool_cells = None;
        Ok(l)
    }

    /// [`Landscapes::open`] with the object-list rule named (item CO1).
    pub fn open_with(install: &Path, list: ObjectList) -> Result<Landscapes, String> {
        let mut portal = Container::open(&install.join("client_portal.dat"))
            .map_err(|e| format!("client_portal.dat: open: {e}"))?;
        let entry = portal
            .lookup(DataId::new(0x1300_0000))
            .map_err(|e| format!("region lookup: {e}"))?
            .ok_or("region record 0x13000000 missing from the portal")?;
        let bytes = portal
            .read(&entry)
            .map_err(|e| format!("region read: {e}"))?;
        let region = RegionDesc::parse(&bytes).map_err(|e| format!("region parse: {e}"))?;
        let cell = Container::open(&install.join("client_cell_1.dat"))
            .map_err(|e| format!("client_cell_1.dat: open: {e}"))?;
        let land = WorldLandscape::new();
        let handle = land.handle();
        Ok(Landscapes {
            cell,
            portal,
            region,
            tool_models: Some(MeshCache::new()),
            tool_lscape: Some({
                let mut l = LScape::new(1);
                l.set_collision_list(list);
                l
            }),
            tool_cells: Some(CellManager::new()),
            registrations: Vec::new(),
            cell_static_cells: Default::default(),
            land_cells_of: Default::default(),
            cell_static_land: Default::default(),
            block_env_cells: Default::default(),
            entered: Vec::new(),
            filed: Default::default(),
            env_loaded: BTreeSet::new(),
            flush: Vec::new(),
            built: Default::default(),
            built_pending: Vec::new(),
            free: Default::default(),
            now: 0.0,
            hop: HopTally::default(),
            residency_gen: 0,
            curr: None,
            curr_centre: None,
            land,
            handle,
        })
    }

    /// **Item BC2 — `DBOCache::UseTime` for CELL** (`world/objects.md` §3.8.0), once a pass
    /// after the clock latch and before the pass's `ChangePosition`: with more than
    /// [`CELL_FREE_IDEAL`] parked, the OLDEST goes when its release is strictly more than
    /// 30.0 s old — at most one per call. Answers whether a cell was destroyed.
    pub fn use_time(&mut self, cells: &mut CellManager, now: f64) -> bool {
        self.now = now;
        let due = self.free.len() > CELL_FREE_IDEAL
            && self
                .free
                .front()
                .is_some_and(|(_, stamp, _)| stamp + CELL_FREE_AGE < now);
        if due {
            if let Some((id, _, _)) = self.free.pop_front() {
                self.destroy_cell(cells, id);
                self.hop.aged += 1;
                self.handle = self.land.handle();
                return true;
            }
        }
        false
    }

    /// The parked cells: `(cell, release stamp)`, oldest first.
    pub fn free_list(&self) -> Vec<(u32, f64)> {
        self.free.iter().map(|(id, t, _)| (*id, *t)).collect()
    }

    /// `DestroyObj` on a CELL record: `CEnvCell::Destroy` sends each static through
    /// `leave_world` — its shadows go from every cell — and the record is gone; a later want
    /// is a first load. Item ST8: the ONE record's physics hold is let go
    /// (`CellManager::release_physics` — destroyed there unless the draw still links it).
    fn destroy_cell(&mut self, cells: &mut CellManager, id: u32) {
        let owners: Vec<u64> = self
            .built
            .remove(&id)
            .map(|c| {
                (0..c.statics.len())
                    .map(|i| ac_physics::collide::cell_owner(id, i as u32))
                    .collect()
            })
            .unwrap_or_default();
        cells.release_physics(id);
        self.land.remove_shadows(&owners);
        std::sync::Arc::make_mut(&mut self.cell_static_cells).retain(|(h, _), _| *h != id);
        self.land_cells_of.retain(|(h, _), _| *h != id);
        std::sync::Arc::make_mut(&mut self.cell_static_land).retain(|(h, _), _| *h != id);
        self.registrations.retain(|r| r.home != id);
    }

    /// **Item SC3** — the generation of the residency (see [`Self::residency_gen`]'s field).
    pub fn residency_gen(&self) -> u64 {
        self.residency_gen
    }

    /// Is this cell (land or interior) on the surface — a non-NULL `CELLARRAY` entry?
    pub fn resident(&self, cell: u32) -> bool {
        if ac_types::position::is_outdoor_cell(cell) {
            self.land.has_land_cell(cell)
        } else {
            self.land.has_env_cell(cell)
        }
    }

    /// The registration as it stands, shareable (item BC1).
    pub fn registration(&self) -> CellRegistration {
        CellRegistration(
            self.cell_static_cells.clone(),
            self.cell_static_land.clone(),
        )
    }

    /// An outdoor change of position into `block_word` — [`Self::ensure_cell`] at
    /// the block's first land cell.
    pub fn ensure(&mut self, block_word: u32) -> Result<bool, String> {
        self.ensure_cell((block_word << 16) | 1)
    }

    /// [`Self::ensure`] on the App's one store (item ST5), its one table (item BP1) and its
    /// one CELL store (item ST8).
    pub fn ensure_on(
        &mut self,
        models: &mut MeshCache,
        cells: &mut CellManager,
        lscape: &mut LScape,
        block_word: u32,
    ) -> Result<bool, String> {
        self.ensure_cell_on(models, cells, lscape, (block_word << 16) | 1)
    }

    /// **Item PF8 — the physics residency's census**, for the crossing line:
    /// `(landblocks loaded, interior cells loaded, cells parked on its BC2 free list,
    /// static registrations)`. Item ST8: the parsed Environments are the one CELL store's. Since item BC1 the first two and the last are retail's
    /// residency (the core, the visible table and its statics). The statics'
    /// records are the one SETUP / GFXOBJ store's (item ST5), counted on its line.
    pub fn census(&self) -> (usize, usize, usize, usize) {
        (
            self.filed.len(),
            self.env_loaded.len(),
            self.free.len(),
            self.registrations.len(),
        )
    }

    /// **`CellManager::ChangePosition` on the physics surface** (`world/portals.md`
    /// §4.1, `world/crossing.md` §1.2, item BC1), run on every call with the body's
    /// cell and a no-op for the cell it already holds (step 3):
    ///
    /// 1. **step 5 — the old cell's `release_cells`**: an interior cell moves itself
    ///    and its visible set out of the visible table into the flush table; a land
    ///    cell's is the shared `ret` and demotes nothing (`crossing.md` §1.2 item 2);
    /// 2. **step 7 — the load point**: outdoors, or into a `seen_outside` interior,
    ///    the 3×3 core around the cell's block; into a sealed interior,
    ///    `LScape::release_all` — no core at all (`portals.md` §4.2(a)). A block
    ///    leaving the core (`notify_change_size`, `cells.md` §3.10(i)) puts its
    ///    stablist's interiors into the flush table and its cells and statics go;
    ///    an entering block is built and registered (`init_static_objs`' first load);
    /// 3. **the grab** — an interior cell's own id and its visible set
    ///    (`CEnvCell::grab_visible_cells`), and, outdoors or `seen_outside`, every
    ///    core block's stablist (`LScape::grab_visible_cells` pass 1) — each a hit, a
    ///    rescue from the flush table, or a load (`add_visible_cell`); then pass 2,
    ///    every core block's reload arm ([`WorldLandscape::grab_statics`]);
    /// 4. **step 8 — `flush_cells`**: every cell left in the flush table released
    ///    (its cell, what was filed in it and its statics' shadows), then
    ///    `init_static_objects` over the whole visible table — the first-load arm
    ///    for a new cell, the revisit arm (re-register what is not completely
    ///    visible) for the rest.
    ///
    /// Answers whether the surface changed. A standalone residency's form: its own
    /// store ([`Self::open`]); the App calls [`Self::ensure_cell_on`].
    pub fn ensure_cell(&mut self, cell_id: u32) -> Result<bool, String> {
        let (Some(mut models), Some(mut lscape), Some(mut cells)) = (
            self.tool_models.take(),
            self.tool_lscape.take(),
            self.tool_cells.take(),
        ) else {
            return Err(format!(
                "cell {cell_id:#010x}: this residency shares the App's store — ensure_cell_on"
            ));
        };
        let r = self.ensure_cell_on(&mut models, &mut cells, &mut lscape, cell_id);
        self.tool_models = Some(models);
        self.tool_lscape = Some(lscape);
        self.tool_cells = Some(cells);
        r
    }

    /// [`Self::ensure_cell`] with the ONE SETUP / GFXOBJ store handed in (item ST5,
    /// `world/objects.md` §3.8.0): every static this crossing builds takes its part
    /// array's records from `models`. **Item BP1:** and the ONE land-block table, `lscape`
    /// (`world/cells.md` §3.8.1: one `CLandBlock` for render and physics) — moved here when
    /// it is not at this change's centre (`portals.md` §4.1: one `ChangePosition`), its
    /// core blocks' physics faces filed on the surface. **Item ST8:** and the ONE CELL store,
    /// `cells` — each interior cell is that store's record, held by this residency
    /// ([`CellManager::hold_physics`]), its physics face filed.
    pub fn ensure_cell_on(
        &mut self,
        models: &mut MeshCache,
        cells: &mut CellManager,
        lscape: &mut LScape,
        cell_id: u32,
    ) -> Result<bool, String> {
        let same = self.curr == Some(cell_id);
        // Item BP1: the cell is unchanged, but the one table may have moved or been
        // released under the render since (a radius change's `release_all`): re-enter it.
        if same && lscape.load_point() == self.curr_centre && self.files(lscape) {
            return Ok(false);
        }
        let indoor = !ac_types::position::is_outdoor_cell(cell_id);
        let mut changed = false;
        let from = self.curr;
        // Item CI1: this change's tally (the use_time destroys since the last one carried).
        self.hop = HopTally {
            aged: self.hop.aged,
            ..HopTally::default()
        };
        // 1. `release_cells` on the old cell — an interior's alone.
        if let Some(old) = self.curr.take().filter(|o| *o != cell_id) {
            if !ac_types::position::is_outdoor_cell(old) {
                for id in self.held_set(old) {
                    if self.env_loaded.remove(&id) {
                        self.demote(id);
                        self.hop.demoted += 1;
                    }
                }
            }
        }
        // 2. The load point.
        let (seen_outside, set) = if indoor {
            let set = self.own_set(models, cells, cell_id)?;
            let seen = set
                .first()
                .is_some_and(|c| c.did.raw() == cell_id && c.physics.seen_outside);
            (seen, set.iter().map(|c| c.did.raw()).collect())
        } else {
            (false, Vec::new())
        };
        let centre = (!indoor || seen_outside).then_some(cell_id >> 16);
        self.curr_centre = centre;
        changed |= self.update_loadpoint(models, lscape, centre);
        // 3. The grab: the interior's own set, then the core's stablists.
        for id in set {
            changed |= self.add_visible_cell(models, cells, id)?;
        }
        if centre.is_some() {
            let core: Vec<u32> = self.filed.keys().copied().collect();
            for b in &core {
                let stab = self.filed[b].stablist.clone();
                for id in stab {
                    changed |= self.add_visible_cell(models, cells, id)?;
                }
            }
            for b in core {
                changed |= self.land.grab_statics(b) > 0;
            }
        }
        // 4. The flush — with the core's landblock statics registered between its two
        // loops (item DOOR3, [`Self::register_block_statics`]).
        changed |= self.flush_cells(cells, lscape);
        self.curr = Some(cell_id);
        if changed {
            self.handle = self.land.handle();
            self.residency_gen += 1;
        }
        self.print_hop(from, cell_id, changed);
        Ok(changed)
    }

    /// An interior cell's own id and its visible set — `CEnvCell::grab_visible_cells`'
    /// `add_visible_cell` calls (`render/lighting.md` §3.4.2). [DERIVED — item FX7: the portal
    /// neighbours are added beside the stab list (`CellManager::physics_set`), so a body is
    /// never in a cell whose neighbour through a portal is absent; §3.4.2's
    /// `grab_visible_cells` adds the stab list alone.]
    fn own_set(
        &mut self,
        models: &mut MeshCache,
        cells: &mut CellManager,
        cell_id: u32,
    ) -> Result<Vec<Arc<LoadedCell>>, String> {
        cells
            .physics_set(&mut self.cell, &mut self.portal, cell_id, models)
            .map_err(|e| format!("indoor cell {cell_id:#010x}: {e}"))
    }

    /// The old cell's set at `release_cells` — the same ids [`Self::own_set`] read, off the
    /// record this residency holds (no load: a cell it no longer holds holds nothing here).
    fn held_set(&self, cell_id: u32) -> Vec<u32> {
        let Some(c) = self.built.get(&cell_id) else {
            return vec![cell_id];
        };
        let mut out = vec![cell_id];
        out.extend(
            ac_world::envcell::physics_neighbours(c)
                .into_iter()
                .filter(|id| *id != cell_id),
        );
        out
    }

    /// `LScape::update_loadpoint` for physics: the core becomes the 3×3 around
    /// `centre` (none for a sealed interior's `release_all`). A block leaving it
    /// demotes its stablist's interiors and leaves the surface
    /// ([`WorldLandscape::remove_block`]); an entering block's collision is built
    /// and filed ([`WorldLandscape::add_block`]) and its stablist read.
    fn update_loadpoint(
        &mut self,
        models: &mut MeshCache,
        lscape: &mut LScape,
        centre: Option<u32>,
    ) -> bool {
        // Item BP1 — `world/portals.md` §4.1 / `world/cells.md` §3.8.1: the ONE table moves
        // (or `release_all`s, §4.2) once per change; a move the render already made is not
        // made again, and one made here is held for the render's compose.
        match centre {
            Some(c) if lscape.load_point() != Some(c) => lscape.update_loadpoint_held(
                &mut self.cell,
                &mut self.portal,
                &self.region,
                c,
                models,
            ),
            None if lscape.load_point().is_some() => lscape.release_all_held(),
            _ => {}
        }
        let want: std::collections::BTreeMap<u32, std::sync::Arc<PhysicsFace>> = if centre.is_some()
        {
            lscape
                .physics_faces()
                .map(|(b, f)| (b, std::sync::Arc::clone(f)))
                .collect()
        } else {
            Default::default()
        };
        let mut changed = false;
        // A block whose face left the core (step 10, a park, a release) — or was made
        // anew (a first load after an eviction) — leaves the surface with its stablist.
        let leaving: Vec<u32> = self
            .filed
            .iter()
            .filter(|(b, f)| !want.get(b).is_some_and(|w| std::sync::Arc::ptr_eq(w, f)))
            .map(|(b, _)| *b)
            .collect();
        for b in leaving {
            if let Some(face) = self.filed.remove(&b) {
                for id in &face.stablist {
                    if self.env_loaded.remove(id) {
                        self.demote(*id);
                        self.hop.demoted += 1;
                    }
                }
            }
            self.land.remove_block(b);
            // Item DOOR3: `release_objs` unlinks EVERY shadow of the block's statics — the
            // interior cells' too (§3.8.1(d″)); `remove_block` reaches the land cells only.
            let gone: Vec<(u32, usize)> = self
                .block_env_cells
                .keys()
                .filter(|(bb, _)| *bb == b)
                .copied()
                .collect();
            for key in gone {
                if let Some(ids) = self.block_env_cells.remove(&key) {
                    let owner = ac_physics::collide::block_owner(b, key.1 as u32);
                    for id in ids {
                        self.land.remove_shadow_from(id, owner);
                    }
                }
            }
            self.hop.blocks_left += 1;
            changed = true;
        }
        for (b, face) in want {
            if self.filed.contains_key(&b) {
                continue;
            }
            self.land.add_block(&face.collision);
            self.filed.insert(b, face);
            self.entered.push(b);
            self.hop.blocks_filed += 1;
            changed = true;
        }
        changed
    }

    /// **Item BP1** — does the surface hold exactly the table's core faces?
    fn files(&self, lscape: &LScape) -> bool {
        let mut core = lscape.physics_faces();
        let mut ours = self.filed.iter();
        loop {
            match (core.next(), ours.next()) {
                (None, None) => return true,
                (Some((a, f)), Some((b, g))) if a == *b && std::sync::Arc::ptr_eq(f, g) => {}
                _ => return false,
            }
        }
    }

    /// A demote into `cell_flush_table` (`world/objects.md` §3.8.1, A·R156): a cell the table
    /// already holds is not inserted again.
    fn demote(&mut self, id: u32) {
        if !self.flush.contains(&id) {
            self.flush.push(id);
        }
    }

    /// `CEnvCell::add_visible_cell`: a cell in the visible table is a hit; one in
    /// the flush table is rescued with everything it holds; any other is loaded.
    fn add_visible_cell(
        &mut self,
        models: &mut MeshCache,
        cells: &mut CellManager,
        id: u32,
    ) -> Result<bool, String> {
        if self.env_loaded.contains(&id) {
            return Ok(false);
        }
        if let Some(at) = self.flush.iter().position(|c| *c == id) {
            // A rescue is an unlink: the others keep their order (A·R156).
            self.flush.remove(at);
            self.env_loaded.insert(id);
            self.hop.rescued += 1;
            return Ok(false);
        }
        // Item BC2 — `DBObj::Get` → `GetIfInMemory`: a cell parked on the free list comes
        // back whole (`FreelistRemove`; the reload hook is the `mov al,1` stub) — its
        // statics were never unmade, so the flush takes the revisit arm for it.
        if let Some(at) = self.free.iter().position(|(c, _, _)| *c == id) {
            if let Some((_, _, cell)) = self.free.remove(at) {
                self.land.unpark_env_cell(cell);
                self.env_loaded.insert(id);
                self.hop.taken_back += 1;
                return Ok(true);
            }
        }
        // Item ST8: the ONE CELL record (loaded if absent), held by this residency; its
        // physics face is what the surface files.
        let Some(c) = cells
            .hold_physics(&mut self.cell, &mut self.portal, DataId::new(id), models)
            .map_err(|e| format!("indoor cell {id:#010x}: {e}"))?
        else {
            return Ok(false);
        };
        self.land.add_env_cell(&c.physics);
        self.env_loaded.insert(id);
        self.built.remove(&id);
        self.built_pending.push(c);
        self.hop.loaded += 1;
        Ok(true)
    }

    /// `CEnvCell::flush_cells` (`crossing.md` §1.5 step 17): loop 1 releases every
    /// cell left in the flush table; loop 2 runs `init_static_objects` over the
    /// whole visible table. Between them, item DOOR3's landblock statics
    /// ([`Self::register_block_statics`]).
    fn flush_cells(&mut self, cells: &mut CellManager, lscape: &mut LScape) -> bool {
        let mut changed = false;
        // Loop 1 — `release_objects` + `DBObj::Release`: item BC2, the record PARKS on the
        // CELL free list (§3.8.0 `FreelistAdd`): stamped now, at the young end; past
        // [`CELL_FREE_MAX`] the oldest is destroyed at once, with no clock test.
        // Item MR1 — `world/objects.md` §3.8.1 *The order one flush parks its cells* (A·R156):
        // `cell_flush_table`'s walk, buckets 0 → 190, each chain front to back — ascending
        // `id mod 191`, the cell demoted later first within a bucket. Which cells are the last
        // 20 parked, and so keep their statics past the drain, is this order's (`world/memory.md`
        // S2.2 (b)).
        let mut order: Vec<(usize, u32)> = std::mem::take(&mut self.flush)
            .into_iter()
            .enumerate()
            .collect();
        order.sort_by_key(|(at, id)| {
            (
                id % crate::scene::CELL_FLUSH_TABLE_BUCKETS,
                std::cmp::Reverse(*at),
            )
        });
        for (_, id) in order {
            if let Some(cell) = self.land.park_env_cell(id) {
                self.free.push_back((id, self.now, cell));
                self.hop.parked += 1;
            } else {
                self.destroy_cell(cells, id);
                self.hop.destroyed += 1;
            }
            if self.free.len() > CELL_FREE_MAX {
                if let Some((old, _, _)) = self.free.pop_front() {
                    self.destroy_cell(cells, old);
                    self.hop.destroyed += 1;
                }
            }
            changed = true;
        }
        // Item DOOR3 — the core's landblock statics, with the surface's interior cells now
        // exactly the visible table (every flush-table cell released above).
        changed |= self.register_block_statics(lscape);
        let mut fresh: BTreeSet<u32> = BTreeSet::new();
        for c in std::mem::take(&mut self.built_pending) {
            let id = c.did.raw();
            if !self.env_loaded.contains(&id) {
                continue;
            }
            for index in 0..c.statics.len() {
                self.register_cell_static(&c, index);
            }
            self.hop.first_loads += 1;
            self.hop.first_statics += c.statics.len();
            self.built.insert(id, c);
            fresh.insert(id);
            changed = true;
        }
        let visible: Vec<u32> = self.env_loaded.difference(&fresh).copied().collect();
        for id in visible {
            let Some(c) = self.built.get(&id).cloned() else {
                continue;
            };
            self.hop.revisited += 1;
            for index in 0..c.statics.len() {
                if !self.completely_visible(id, index) {
                    self.unregister_cell_static(id, index);
                    self.register_cell_static(&c, index);
                    self.hop.reregistered += 1;
                    changed = true;
                }
            }
        }
        changed
    }

    /// **Item CI1 (tooling)** — one console line per change of position: the core's blocks
    /// left / filed; the interior cells demoted, grabbed (rescued / taken back / loaded),
    /// flushed (parked / destroyed, and aged out since the last change); the first-load and
    /// revisit arms' verdicts; and what stands after. A change that moved nothing on the
    /// surface (an outdoor step to the next land cell of the same core) prints nothing.
    fn print_hop(&mut self, from: Option<u32>, to: u32, changed: bool) {
        if !changed {
            return;
        }
        let h = self.hop;
        let from = from.map_or_else(|| "none".to_string(), |c| format!("{c:#010x}"));
        println!(
            "residency: {from} -> {to:#010x} | blocks -{} +{} ({} filed) | cells demoted {}; grabbed {} rescued / {} back from the free list / {} loaded; flushed {} parked / {} destroyed ({} aged out) | first load {} cell(s), {} static(s); revisit {} cell(s), {} static(s) re-registered | {} cells resident, {} parked, {} registrations",
            h.blocks_left,
            h.blocks_filed,
            self.filed.len(),
            h.demoted,
            h.rescued,
            h.taken_back,
            h.loaded,
            h.parked,
            h.destroyed,
            h.aged,
            h.first_loads,
            h.first_statics,
            h.revisited,
            h.reregistered,
            self.env_loaded.len(),
            self.free.len(),
            self.registrations.len(),
        );
        self.hop.aged = 0;
    }

    /// `CPhysicsObj::is_completely_visible` (`cells.md` §3.10(i)) for a cell
    /// static: every other cell of its last registration — interior and land —
    /// is resident and still holds its shadow.
    fn completely_visible(&self, home: u32, index: usize) -> bool {
        let owner = ac_physics::collide::cell_owner(home, index as u32);
        let Some(cells) = self.cell_static_cells.get(&(home, index)) else {
            return false;
        };
        let land = self
            .land_cells_of
            .get(&(home, index))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        cells
            .iter()
            .skip(1)
            .chain(land)
            .all(|id| self.land.holds(*id, owner))
    }

    /// `calc_cross_cells_static`'s first half on a re-registration: the static's
    /// old shadows removed from every OTHER cell (its own cell keeps the object).
    fn unregister_cell_static(&mut self, home: u32, index: usize) {
        let owner = ac_physics::collide::cell_owner(home, index as u32);
        let cells = std::sync::Arc::make_mut(&mut self.cell_static_cells)
            .remove(&(home, index))
            .unwrap_or_default();
        let land = self
            .land_cells_of
            .remove(&(home, index))
            .unwrap_or_default();
        std::sync::Arc::make_mut(&mut self.cell_static_land).remove(&(home, index));
        for id in cells.iter().skip(1).chain(&land) {
            self.land.remove_shadow_from(*id, owner);
        }
        self.registrations
            .retain(|r| !(r.home == home && r.index == index));
    }

    /// One cell static's registration: its part boxes and spheres off the CELL record's
    /// ONE part array (item ST8, `world/objects.md` §3.6 — the drawn parts, each at its
    /// `part->pos`, the scale-1 composition ST2 / ST4 state),
    /// `collide::registration::bbox_cell_list` — `find_bbox_cell_list`, the one body a
    /// BSP dynamic registers by too (item DOOR1) — then its collision — the record's
    /// physics face's entry for it — appended to every OTHER cell the walk reached and
    /// this surface holds (`add_shadows_to_cells`, §3.8.1(g)); a portal to the outside
    /// puts §3.8.1(e)'s rectangle of land cells in the same array.
    fn register_cell_static(&mut self, c: &LoadedCell, index: usize) {
        use ac_physics::collide::registration::{bbox_cell_list, PartBox};
        let home = c.did.raw();
        let owner = ac_physics::collide::cell_owner(home, index as u32);
        let inst = &c.statics[index];
        let parts: Vec<PartBox> = inst.parts.iter().map(PartBox::from).collect();
        let rect = ac_world::registration::outside_rectangle(&inst.parts);
        let mut hops = Vec::new();
        let (array, outside) = bbox_cell_list(&self.land, home, &parts, &rect, &mut hops);
        // The one CELLARRAY, split by cell kind for the two surfaces it files into:
        // the interior cells (`home` first) and (e)'s land cells.
        let cells: Vec<u32> = array
            .iter()
            .copied()
            .filter(|&id| !ac_types::position::is_outdoor_cell(id))
            .collect();
        let land_cells: Vec<u32> = array
            .iter()
            .copied()
            .filter(|&id| ac_types::position::is_outdoor_cell(id))
            .collect();
        // The static's OBJECT (item ST8, `collision.md` §3.8.1 (g)): its own cell's entry —
        // the record's physics face's — named by every other cell the registration reaches,
        // never a copy shifted into that cell's block.
        let obj = c.physics.objects.get(index);
        let shadow = obj.map(|o| self.land.cell_object(home, owner, o));
        let mut filed = Vec::new();
        for &id in cells.iter().skip(1) {
            if let Some(o) = &shadow {
                if self.land.add_env_static(id, o) {
                    filed.push(id);
                }
            }
        }
        let mut live_land = Vec::new();
        for &id in &land_cells {
            if let Some(o) = &shadow {
                if self.land.add_land_static(id, o) {
                    filed.push(id);
                    live_land.push(id);
                }
            }
        }
        let shapes = obj.map_or(0, |o| o.parts.len() + o.shapes.len());
        std::sync::Arc::make_mut(&mut self.cell_static_cells).insert((home, index), cells.clone());
        self.land_cells_of.insert((home, index), land_cells.clone());
        // Item DOOR6: the draw's land half — the live entries only.
        if live_land.is_empty() {
            std::sync::Arc::make_mut(&mut self.cell_static_land).remove(&(home, index));
        } else {
            std::sync::Arc::make_mut(&mut self.cell_static_land).insert((home, index), live_land);
        }
        self.registrations.push(StaticRegistration {
            home,
            did: inst.placement.did.raw(),
            index,
            cells,
            outside,
            land_cells,
            filed,
            shapes,
            hops,
        });
    }

    /// **Item DOOR3 — `init_static_objs` → `add_obj_to_cell` → `calc_cross_cells_static`
    /// for the core's landblock and scenery statics** (`physics/collision.md` §3.8.1(d″),
    /// A·R493), run once the core's buildings are on their sort cells (each filed block's
    /// `bld_portals`) and every core block's stablist is in the visible table — (d″) step 1's
    /// two loop nests, the statics in the second. Per static of every core block:
    ///
    /// * a block filed by THIS change takes its first registration (the first-load arm);
    ///   any other static re-registers only when it is not `is_completely_visible`
    ///   (`cells.md` §3.10(i), the reload arm) — some cell of its last array, land or
    ///   interior, not resident or no longer holding it;
    /// * (b)'s arm: a building is its sort cell alone (§3.8.1(f), no array); physics BSP or
    ///   neither BSP nor cylsphere → `find_bbox_cell_list` ([`bbox_cell_list`], the one body:
    ///   the land cells' building arm (d) offering each interior through the part
    ///   `check_building_transit`, then the interior's (d′)); cylspheres and no BSP → the
    ///   sphere `find_cell_list` ([`ac_physics::collide::dynamic_cells_of`]: the building
    ///   reached through the SPHERE overloads, §3.12(e), A·R199) — the static's own LAND cell
    ///   the seed, so §3.12(c)'s interior-start stab prune never applies;
    /// * `GetOtherCell` is `CEnvCell::GetVisible` (d″ step 4): the surface's interior cells,
    ///   which here are exactly the visible table — a lookup, nothing loaded;
    /// * the array's interior half gets the static's ONE object (`add_shadows_to_cells`,
    ///   (g)) in each cell the surface holds, and is written to the block for the draw
    ///   (`LScape::set_static_env_cells`). The land half is the block load's own
    ///   (`StaticInstance::land_cells`, the same rectangle arithmetic) and is not re-filed.
    fn register_block_statics(&mut self, lscape: &mut LScape) -> bool {
        use ac_physics::collide::registration::{bbox_cell_list, PartBox};
        use ac_world::registration::{arm, cell_id, global_cell, outside_rectangle, Arm};
        let entered = std::mem::take(&mut self.entered);
        let mut changed = false;
        let core: Vec<u32> = self.filed.keys().copied().collect();
        for b in core {
            let Some(block) = lscape.get(b).cloned() else {
                continue;
            };
            let fresh = entered.contains(&b);
            let mut regs: Vec<(usize, Vec<u32>)> = Vec::new();
            for (i, inst) in block.statics.iter().enumerate() {
                let owner = ac_physics::collide::block_owner(b, i as u32);
                let old = self.block_env_cells.get(&(b, i));
                if !fresh {
                    // The block's OWN land cells hold the static from `add_block` until the
                    // block leaves, so only another block's cells and the interiors are asked.
                    let complete = inst
                        .land_cells
                        .iter()
                        .filter(|id| *id >> 16 != b)
                        .chain(old.into_iter().flatten())
                        .all(|id| self.land.holds(*id, owner));
                    if complete {
                        continue;
                    }
                }
                let a = arm(inst);
                if a == Arm::Building {
                    continue;
                }
                let f = &inst.placement.frame;
                let Some(own) = cell_id(global_cell(inst.placement.cell, f.origin[0], f.origin[1]))
                else {
                    continue;
                };
                let array = if a == Arm::Box {
                    let parts: Vec<PartBox> = inst.parts.iter().map(PartBox::from).collect();
                    let rect = outside_rectangle(&inst.parts);
                    bbox_cell_list(&self.land, own, &parts, &rect, &mut Vec::new()).0
                } else {
                    let spheres = crate::scene::cylsphere_spheres(&inst.cylspheres, f);
                    ac_physics::collide::dynamic_cells_of(&self.land, own, &spheres)
                };
                let interior: Vec<u32> = array
                    .into_iter()
                    .filter(|&id| !ac_types::position::is_outdoor_cell(id))
                    .collect();
                // `calc_cross_cells_static`: `remove_shadows_from_cells` before the new array's
                // `add_shadows_to_cells` — the old interior shadows go (the land ones are the
                // block load's and the land reload's, unchanged).
                if let Some(old) = self.block_env_cells.remove(&(b, i)) {
                    for id in old {
                        self.land.remove_shadow_from(id, owner);
                    }
                    changed = true;
                }
                if !interior.is_empty() {
                    if let Some(obj) = self.land.block_object(&inst.land_cells, owner) {
                        for &id in &interior {
                            changed |= self.land.add_env_static(id, &obj);
                        }
                    }
                    self.block_env_cells.insert((b, i), interior.clone());
                }
                regs.push((i, interior));
            }
            // The table's own `Arc` is the one written; a clone held here would make it a copy.
            drop(block);
            if !regs.is_empty() {
                lscape.set_static_env_cells(b, &regs);
            }
        }
        changed
    }

    /// Replace the DYNAMIC objects on the surface — `collision.md` §3.13's
    /// doors — and refresh the shared handle so the simulation sees them.
    ///
    /// It lives beside the block loading rather than in the caller because the
    /// handle is this type's invariant: a caller that wrote
    /// `land.set_dynamics(..)` and forgot `land.handle()` would leave the
    /// driver holding a snapshot with the doors where they were LAST tick,
    /// which is a door that blocks after it has opened.
    ///
    /// Wholesale and per tick, unlike everything else here: the geometry IS the
    /// animated part frames, so there is nothing to cache.
    pub fn set_dynamics(
        &mut self,
        by_cell: std::collections::BTreeMap<u32, Vec<ac_physics::collide::DynObject>>,
    ) {
        self.land.set_dynamics(by_cell);
        self.handle = self.land.handle();
    }

    /// **Item SC3** — patch one object's entries on the persistent per-cell lists
    /// ([`WorldLandscape::patch_dynamic`], `world/cells.md` §3.8.3). The caller refreshes the
    /// handle once after a sweep's patches ([`Self::refresh_handle`]).
    pub fn patch_dynamic(
        &mut self,
        id: u32,
        old: &[u32],
        new: &[u32],
        obj: Option<&ac_physics::collide::DynObject>,
    ) {
        self.land.patch_dynamic(id, old, new, obj);
    }

    /// The shared handle brought to the surface as it stands (after [`Self::patch_dynamic`]).
    pub fn refresh_handle(&mut self) {
        self.handle = self.land.handle();
    }

    /// Item HB1: replace the house-object table the barrier reads
    /// (`collision.md` §3.16.3 step 5) and refresh the shared handle — the same
    /// invariant as [`Residency::set_dynamics`]. Called on a change of the
    /// directory's house state, not per tick.
    pub fn set_houses(
        &mut self,
        by_iid: std::collections::BTreeMap<u32, ac_physics::collide::HouseAccess>,
    ) {
        self.land.set_houses(by_iid);
        self.handle = self.land.handle();
    }

    pub fn handle(&self) -> std::sync::Arc<dyn ac_physics::collide::Landscape + Send + Sync> {
        self.handle.clone()
    }
}

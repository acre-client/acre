//! `LScape` — the outdoor **landblock residency table**: which landblocks are
//! loaded, where the load point is, and what happens to them when it moves.
//!
//! Implemented from `../specs/world/portals.md` §4 (§4.1
//! `CellManager::ChangePosition`, §4.2 `seen_outside`, §4.4 `PreFetchCells` /
//! `blocking_for_cells`) and `../specs/world/cells.md` §3.1 (the block grid,
//! the DID↔block-word mapping, and the viewer-relative load point).
//!
//! **Why this is a type of its own and not part of the cell manager.**
//! `portals.md` §4.1's field table reads `CellManager` +0x00 = `lscape`
//! (`LScape *`) and +0x24 = `curr_cell` — the cell manager *has* an LScape, it
//! is not one. §4.4 splits prefetch the same way (`LScape::PreFetchCells` for
//! an outdoor id, `CEnvCell::PreFetchCells` for an indoor one), and §4.2's
//! whole `seen_outside` decision is the cell manager calling
//! `LScape::release_all()` or `LScape::update_loadpoint()`. So: landblocks
//! live here, interior cells live in [`crate::envcell`], and
//! [`crate::cellmgr::CellManager`] owns both and decides between them.
//!
//! ## The radius, and what it is NOT (`cells.md` §3.8, A·R92)
//!
//! Until 2026-09-09 this module carried a paragraph saying no spec gave the
//! outdoor load radius, and a `DEFAULT_LOAD_RADIUS = 1` that was a parameter
//! with an `$AC_LOAD_RADIUS` override. **§3.8 now gives all of it**, and the
//! shape is not the one that guess implied:
//!
//! * the resident set is a **`(2r+1)²` SQUARE**, not a ring and not a
//!   distance — `mid_width × mid_width` slots centred on the load point, and a
//!   slot off the `0..=254` grid is a NULL, not a smaller table;
//! * `mid_radius` **is** the `Render.LandscapeDrawDistance` preference used
//!   directly as a block count, choices [`LANDSCAPE_DRAW_DISTANCE_VALUES`]
//!   and shipped default [`LANDSCAPE_DRAW_DISTANCE_DEFAULT`] — so retail's
//!   out-of-the-box landscape is **17 × 17 = 289 landblocks**, not 9;
//! * [`LScape::set_mid_radius`] is the only writer, it **refuses while a
//!   table exists**, and its two callers are a region change and a preference
//!   change. FullScreen / Resolution / RefreshRate take a different arm
//!   entirely and never touch it;
//! * the **LOD bands are FIXED** ([`block_detail`]) and do not scale with the
//!   radius. Raising the draw distance adds only 1 × 1-cell blocks; the
//!   **nine** full-detail blocks are the same at radius 3 and at radius 25,
//!   and they are exactly the blocks that get statics and scenery.
//!
//! ## The bands build the block (`cells.md` §3.10, A·R151 + A·R152; item WL8)
//!
//! Every resident block is `generate`d at the grid its slot implies
//! ([`crate::terrain::generate`]): the full 8 × 8 in the core, 4 × 4 / 2 × 2 /
//! 1 × 1 beyond, with `TransAdjust` on the band edges [`BlockDetail::dir`]
//! names. A band change regenerates the block in place
//! ([`crate::block::regenerate_block`]).
//!
//! **Objects live only on full-detail blocks** (§3.10(i)).
//! [`LScape::get_landblock`] / [`LScape::get_landcell`] refuse a block whose
//! `side_cell_count ≠ 8` exactly as they refuse an unloaded one, so a
//! registration names such a cell as NULL. A block that leaves the core is
//! `notify_change_size`d BEFORE its mesh rebuild: its statics, its scenery and
//! its buildings are destroyed, and every other block's shadow in its cells is
//! released. A block that returns comes back empty and is rebuilt at the next
//! `grab_visible_cells` as a first load. This client runs a grab after every
//! `update_loadpoint` ([`LScape::update_loadpoint`] ends with it), because both
//! of its callers are `CellManager::ChangePosition`'s — there is no
//! `SmartBox::UseTime` load-point move here.

use crate::block::{
    apply_reload, init_static_objs, load_block, regenerate_block, reload_plan, CellSource,
    LoadedBlock, MeshCache, PhysicsFace, PortalSource,
};
use crate::dbocache::{self, RecordCache};
pub use crate::draworder::Direction;
use crate::WorldError;
use ac_dat::RegionDesc;
use ac_types::DataId;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// `LandDefs::get_vars`' grid (`cells.md` §3.1): 0xFF × 0xFF blocks, so a
/// block coordinate is `0..=254` on both axes. A ring clipped by this is
/// smaller at the map edge, which is correct and not an error.
pub const BLOCK_COORD_MAX: i32 = 254;

/// §3.8: the shipped choice list behind `Render.LandscapeDrawDistance`
/// (`ui/widgets.md` §4.11's *VeryLow…Extreme*), read out of `.rdata` in both
/// images. **The preference is the radius itself, not an index into this.**
pub const LANDSCAPE_DRAW_DISTANCE_VALUES: [i32; 6] = [3, 5, 8, 11, 15, 25];

/// §3.8: the preference's stored default — `8`, so 17 × 17 = 289 landblocks
/// and 3,264 m across.
pub const LANDSCAPE_DRAW_DISTANCE_DEFAULT: i32 = 8;

/// §3.8: `LScape`'s **constructor** seeds `mid_radius = 5`, and that value
/// only ever applies before the first `SmartBox::SetRegion` — which then
/// passes the preference. Kept because [`LScape::set_mid_radius`] refusing
/// while a table exists is only meaningful if there is a before-state to
/// refuse from.
pub const CTOR_MID_RADIUS: i32 = 5;

/// §3.8's four LOD bands, as `get_block_orient` picks them: the **divisor**
/// applied to a block's 8 × 8 cell grid, and the seam `Direction` it hands
/// `TransAdjust` (§3.10(c)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockDetail {
    /// 1, 2, 4 or 8.
    pub divisor: u32,
    /// `get_block_orient`'s `Direction` (§3.10(c)): the compass edge of its
    /// own band the slot lies on, `IN_VIEWER_BLOCK` when it lies on none —
    /// and always for band 8.
    pub dir: Direction,
}

impl BlockDetail {
    /// The load point's own slot: divisor 1, `IN_VIEWER_BLOCK`. This is what
    /// a caller that loads exactly one block passes, and it is asserted to
    /// equal `block_detail(0, 0)` rather than written twice.
    pub const FULL: BlockDetail = BlockDetail {
        divisor: 1,
        dir: Direction::InViewerBlock,
    };

    /// `side_cell_count` = `8 / divisor` (§3.7).
    pub fn side_cell_count(self) -> u32 {
        8 / self.divisor
    }

    /// `side_vertex_count` = `side_cell_count + 1` (§3.7).
    pub fn side_vertex_count(self) -> u32 {
        self.side_cell_count() + 1
    }

    /// §3.2: the one state in which statics and scenery are built at all.
    pub fn is_full(self) -> bool {
        self.side_cell_count() == 8
    }
}

/// §3.8's `get_block_orient`: the LOD band of the slot `(dx, dy)` blocks from
/// the load point, in a table of radius `mid_radius`.
///
/// | Chebyshev `d` | divisor | cells/side | at radius 8 |
/// |---|---|---|---|
/// | 0, 1 | 1 | **8 (full detail)** | 9 blocks |
/// | 2 | 2 | 4 | 16 |
/// | 3, 4 | 4 | 2 | 56 |
/// | ≥ 5 | 8 | 1 | 208 |
///
/// **Only the last band grows with the radius.** The inner 81 blocks are the
/// same at radius 3 and at radius 25, and the nine full-detail ones are what
/// `scenery.md` §3.2 gates the whole generator on.
///
/// It takes no `mid_radius`, and that is the point of the table rather than an
/// omission: the bands are **fixed**.
///
/// The `Direction` is §3.10(c)'s: with `r` the band's divisor (1, 2, 4), `dx =
/// r` gives NORTHEAST / SOUTHEAST / EAST as `dy` is `r` / `−r` / neither,
/// `dx = −r` the western three the same way, otherwise NORTH at `dy = r`,
/// SOUTH at `dy = −r`, else `IN_VIEWER_BLOCK`; band 8 is always
/// `IN_VIEWER_BLOCK`. East and north positive.
pub fn block_detail(dx: i32, dy: i32) -> BlockDetail {
    use Direction::*;
    let d = dx.abs().max(dy.abs());
    let divisor: u32 = match d {
        0 | 1 => 1,
        2 => 2,
        3 | 4 => 4,
        _ => 8,
    };
    let r = divisor as i32;
    let dir = if divisor == 8 {
        InViewerBlock
    } else if dx == r {
        match dy {
            _ if dy == r => NorthEast,
            _ if dy == -r => SouthEast,
            _ => East,
        }
    } else if dx == -r {
        match dy {
            _ if dy == r => NorthWest,
            _ if dy == -r => SouthWest,
            _ => West,
        }
    } else if dy == r {
        North
    } else if dy == -r {
        South
    } else {
        InViewerBlock
    };
    BlockDetail { divisor, dir }
}

/// The LOD band of a resident block, from its block word and the load point's
/// — the form every caller outside this module actually has.
pub fn block_detail_of(centre: u32, block: u32) -> BlockDetail {
    let (cx, cy) = ((centre >> 8) as i32, (centre & 0xFF) as i32);
    let (bx, by) = ((block >> 8) as i32, (block & 0xFF) as i32);
    block_detail(bx - cx, by - cy)
}

/// `portals.md` §4.1 step 6: `outdoor = (id & 0xFFFF) < 0x100` — the same
/// discriminator `collision.md`'s outdoor/indoor split uses, byte for byte.
pub fn is_outdoor_cell(objcell_id: u32) -> bool {
    (objcell_id & 0xFFFF) < 0x100
}

/// The block word (`cells.md` §3.1: `block_x` high byte, `block_y` next) of
/// any cell id, indoor or outdoor.
pub fn block_word(objcell_id: u32) -> u32 {
    objcell_id >> 16
}

/// `Position::get_outside_cell_id` (`portals.md` §4.2): the outdoor landblock
/// id underneath any cell id — the `id | 0xFFFF` projection the indoor arm
/// re-anchors the load point on.
pub fn outside_cell_id(objcell_id: u32) -> u32 {
    (objcell_id & 0xFFFF_0000) | 0xFFFF
}

/// The LandBlock DID (`0xBXBYFFFF`) of a block word.
pub fn block_did(block_word: u32) -> DataId {
    DataId::new((block_word << 16) | 0xFFFF)
}

/// What one [`LScape::update_loadpoint`] did, so a caller can log it, upload
/// only what changed, and tell "nothing to do" from "everything failed".
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoadReport {
    /// **Item TC1** — of the blocks loaded, the ones taken back from LAND_BLOCK's free
    /// list (parked with their cells) instead of read from the DAT.
    pub land_block_hits: Vec<u32>,
    /// Block words newly resident this call, nearest first.
    pub loaded: Vec<u32>,
    /// **Item HH13** — of [`Self::loaded`], the blocks ADOPTED from a parked
    /// table instead of loaded here (`update_loadpoint_with_parked`): the
    /// compose worker's own `update_loadpoint` built them on its snapshot of
    /// this table for the same load point, so their content is what this
    /// load would have produced.
    pub adopted: Vec<u32>,
    /// Block words dropped this call because they left the square.
    pub released: Vec<u32>,
    /// §3.8 step 4: whether this move **rebuilt** the table — forced, no
    /// table, or `|dx| >= mid_width` / `|dy| >= mid_width` — rather than
    /// shifting it in place.
    ///
    /// The resident set is the same either way (it is a set difference
    /// whichever branch runs), so this is the only place the distinction is
    /// visible, and it is worth a field: a client that rebuilt on every step
    /// would reload the world at every seam and look identical in a count of
    /// resident blocks. That is defect 35 pointed the other way.
    pub rebuilt: bool,
    /// Blocks whose LOD band (divisor or `Direction`) changed without their
    /// residency changing — the slots a shift moved into a different ring of
    /// §3.8's fixed bands, each regenerated in place at its new band
    /// (§3.10(h)); one that left the core lost its objects (§3.10(i)).
    pub redetailed: Vec<u32>,
    /// **Item HH9** — of [`Self::redetailed`], the ones whose `divisor` did NOT
    /// change and whose `Direction` alone did: `cells.md` §3.8.1(a)'s
    /// **direction-only** arm, which re-runs `ConstructVertices` on the same
    /// lattice and *"allocates nothing and frees nothing"* — the polygons, the
    /// UV indices and the surface are reused. Retail takes it for 28 blocks of
    /// 529 at every radius from 5 to 25.
    pub direction_only: Vec<u32>,
    /// Blocks the grab rebuilt as a FIRST load (`init_static_objs`' first
    /// arm, §3.10(i)): a block that returned to the core empty.
    pub regrabbed: Vec<u32>,
    /// Full-detail blocks whose statics re-registered at the grab and landed
    /// in different live cells (`is_completely_visible` failed and the NULLs
    /// moved, §3.10(i)).
    pub reregistered: Vec<u32>,
    /// **Item CR2** — the blocks whose statics were DESTROYED this call
    /// (`crossing.md` §1.4 step 10, `CLandBlock::notify_change_size` →
    /// `destroy_static_objects`): a block leaving the 3×3 core — regenerated
    /// here or adopted from the worker's copy that did it, a block taken back from
    /// the free list into a non-core slot (step 10's guard) — and, item SC4, a parked
    /// block the LAND_BLOCK cache destroyed past its maximum (`Destroy`). A RELEASE
    /// destroys nothing (`world/cells.md` §3.8.1 (a)). The effects registry removes
    /// exactly these blocks' entries.
    pub statics_destroyed: Vec<u32>,
    /// **Item CR2** — the blocks whose statics were MADE this call
    /// (`crossing.md` §1.5 step 15, `init_static_objs`' first-load arm —
    /// `makeObject` per LBI object and scenery object): [`Self::regrabbed`],
    /// a block adopted into the core with its statics already built by
    /// the worker, and (item EM5) a full-detail block freshly loaded by
    /// `load_block`, which inits its statics itself. The effects registry
    /// admits exactly these blocks' statics.
    pub statics_inited: Vec<u32>,
    /// Block words that could not be loaded, with the reason. A block is
    /// recorded here once and not retried while the load point stands still.
    pub failed: Vec<(u32, String)>,
    /// **Item HH10 — where the walk's time went, ms.** The release loop
    /// (`null_shadows_into` per fallen-off block), the regenerate loop (all
    /// redetailed blocks, and the direction-only subset of it), the fetch
    /// loop (entering blocks: DAT record + `generate` + statics), and the
    /// visible-set grab (`init_static_objs` on full-detail blocks not yet
    /// initialised).
    pub ms_release: f64,
    pub ms_regenerate: f64,
    pub ms_regenerate_direction_only: f64,
    pub ms_load: f64,
    pub ms_grab: f64,
    /// **Item HH13** — of `ms_grab`: `init_static_objs` on the blocks that
    /// entered the full-detail core (a first load: the LBI statics, the
    /// scenery, the meshes), and the reload pass over every core block
    /// (`reload_plan` + `apply_reload`: heights and shadows).
    pub ms_grab_init: f64,
    pub ms_grab_reload: f64,
}

impl LoadReport {
    /// Whether anything about the resident set changed — the caller's cue to
    /// rebuild GPU state.
    pub fn changed(&self) -> bool {
        // `redetailed` counts, and it is the arm that is easy to leave out:
        // a block moving INTO the full-detail core gains its statics and its
        // scenery without any block becoming resident or leaving. At the edge
        // of the world a step can turn over nothing at all and still do that,
        // and a caller that skipped the re-upload would draw a core block with
        // no trees on it until the next real load.
        !self.loaded.is_empty()
            || !self.released.is_empty()
            || !self.redetailed.is_empty()
            || !self.regrabbed.is_empty()
            || !self.reregistered.is_empty()
    }
}

/// The loaded-landblock table (`portals.md` §4's `LScape`).
///
/// Residency is by **block word**, never by DID, because that is the unit
/// §4.4's outdoor prefetch short-circuits on (*"the block word
/// `(id ^ last_prefetch_cell_id) & 0xFFFF0000` has not changed"*).
///
/// **Item HH12c:** `Clone` so a worker can take a snapshot of the table and
/// move ITS load point ahead (`Arc<LoadedBlock>` per block — a clone is 529
/// refcount bumps; `update_loadpoint`'s `Arc::make_mut` then copies only the
/// blocks the worker regenerates, and the draw thread's table never sees it).
#[derive(Clone)]
pub struct LScape {
    /// The block the square is centred on. `None` after
    /// [`LScape::release_all`] — §4.2's sealed-interior arm, where there is no
    /// landscape at all.
    load_point: Option<u32>,
    /// §3.8's `mid_radius`, in landblocks. `mid_width` is `2r + 1`.
    mid_radius: i32,
    /// Resident blocks. `BTreeMap` so iteration order is the block word's,
    /// which makes every report and every gate deterministic.
    blocks: BTreeMap<u32, Arc<LoadedBlock>>,
    /// Blocks tried at the current load point and refused. Cleared whenever
    /// the load point moves, so a failure is not permanent — but a block is
    /// not retried every frame either, which is what would happen if a
    /// missing record simply stayed missing from `blocks`.
    failed: BTreeMap<u32, String>,
    /// §4.4. Set when a prefetch finds something missing, cleared when the
    /// ring is resident. See [`LScape::blocking_for_cells`] for the honest
    /// caveat about what this can and cannot mean in this client.
    blocking_for_cells: bool,
    /// §4.4's `SendNotice_RuntimeDDDStatus(_, done, total)` pair.
    prefetch_done: u32,
    prefetch_total: u32,
    /// **Item TC1 — the LAND_BLOCK free list** (`world/objects.md` §3.8.0, ideal 21 /
    /// max 144; `cells.md` §3.5.2.1). A block leaving the square is NOT destroyed:
    /// `CLandBlock::release_all` parks the record here with its cells, their polygons
    /// and therefore its terrain composites; a block asked for again while parked comes
    /// back from here (a hit), one the free list destroyed comes back through the DAT.
    land_blocks: RecordCache<LoadedBlock>,
    /// **Item SC4** — the blocks a LAND_BLOCK eviction destroyed (`CLandBlock::Destroy` →
    /// `destroy_static_objects`, `world/cells.md` §3.8.1 (a)) while they held statics:
    /// their objects end there ([`Self::take_evicted_statics`]).
    evicted_statics: Vec<u32>,
    /// **Item BP1** — which statics the blocks' physics faces list
    /// ([`crate::collide::ObjectList`]; `Co1` in production).
    collision_list: crate::collide::ObjectList,
    /// **Item BP1 — a move HELD for the render** (`world/portals.md` §4.1: one
    /// `ChangePosition` moves the one table). The physics change ([`Self::update_loadpoint_held`],
    /// [`Self::release_all_held`]) moves the table and composes nothing; the next
    /// [`Self::update_loadpoint`] hands that move's report out with its own, so the render
    /// composes what the move changed. A whole [`Self::release_all`] supersedes it.
    pending: Option<LoadReport>,
}

impl Default for LScape {
    /// §3.8: `LScape`'s constructor seeds `mid_radius = 5` — a value that only
    /// applies before the first `SetRegion`. A caller that wants the shipped
    /// landscape passes [`LANDSCAPE_DRAW_DISTANCE_DEFAULT`] to
    /// [`LScape::new`], or lets `SetRegion` do it through
    /// [`LScape::set_mid_radius`].
    fn default() -> Self {
        Self::new(CTOR_MID_RADIUS)
    }
}

impl LScape {
    /// An empty landscape at a given `mid_radius`.
    ///
    /// The radius is a **parameter and never an environment read**. B.3's
    /// `$AC_LOAD_RADIUS` put a process-global inside a blessed reference, and
    /// because `cargo test` runs tests as threads of one process that was a
    /// live race rather than a hygiene preference (`render_indoor`'s module
    /// docs carry the whole story). It is gone.
    pub fn new(mid_radius: i32) -> Self {
        LScape {
            load_point: None,
            mid_radius: mid_radius.max(1),
            blocks: BTreeMap::new(),
            failed: BTreeMap::new(),
            blocking_for_cells: false,
            prefetch_done: 0,
            prefetch_total: 0,
            land_blocks: RecordCache::new(dbocache::LAND_BLOCK),
            evicted_statics: Vec::new(),
            collision_list: crate::collide::ObjectList::Co1,
            pending: None,
        }
    }

    /// **Item BP1** — the object list the blocks' physics faces are built with (a gate's
    /// sabotage arm passes `PreCo1`; production never calls this).
    pub fn set_collision_list(&mut self, list: crate::collide::ObjectList) {
        self.collision_list = list;
    }

    /// **Item BP1** — a copy of the table for the compose worker (item HH12c): the same
    /// blocks (`Arc` per block), without a held move — the move's report is the draw
    /// thread's to hand out.
    pub fn snapshot(&self) -> LScape {
        let mut l = self.clone();
        l.pending = None;
        l
    }

    /// **Item BP1** — the physics `ChangePosition`'s move of the ONE table: [`Self::update_loadpoint`]
    /// whose report is HELD for the next render update (the `pending` field).
    pub fn update_loadpoint_held<C: CellSource, P: PortalSource>(
        &mut self,
        cell: &mut C,
        portal: &mut P,
        region: &RegionDesc,
        centre: u32,
        cache: &mut MeshCache,
    ) {
        let report = self.update_loadpoint(cell, portal, region, centre, cache);
        self.pending = Some(report);
    }

    /// **Item BP1** — the physics `ChangePosition`'s `LScape::release_all` (`portals.md` §4.2):
    /// the release held for the render.
    pub fn release_all_held(&mut self) {
        let released = self.release_all();
        self.pending = Some(LoadReport {
            released,
            ..LoadReport::default()
        });
    }

    /// **Item BP1** — a move the physics change made that no render update has handed out.
    pub fn has_held_move(&self) -> bool {
        self.pending.is_some()
    }

    /// **Item BP1** — the blocks of the core (full detail) that carry a physics face, with it.
    pub fn physics_faces(&self) -> impl Iterator<Item = (u32, &Arc<PhysicsFace>)> {
        self.blocks
            .iter()
            .filter(|(_, b)| b.detail.is_full())
            .filter_map(|(k, b)| b.physics.as_ref().map(|f| (*k, f)))
    }

    /// §3.8's `mid_radius`, in landblocks.
    pub fn mid_radius(&self) -> i32 {
        self.mid_radius
    }

    /// §3.8's `mid_width` — `2·mid_radius + 1`, the side of the table.
    pub fn mid_width(&self) -> i32 {
        2 * self.mid_radius + 1
    }

    /// `LScape::SetMidRadius(r)` (§3.8) — **the only writer of the radius**.
    ///
    /// It refuses, changing nothing and returning `false`, unless `r >= 1`
    /// **and the table is currently null**. Both halves are retail's, and the
    /// second is the interesting one: a live landscape cannot be resized in
    /// place, which is why both callers go through `SmartBox::set_mid_radius`
    /// — reset the cell manager first, then re-enter the player's position.
    /// A client that let this through mid-session would reindex a table whose
    /// contents are addressed by slot.
    ///
    /// Its two callers are `SmartBox::SetRegion` (every region change, with
    /// the `Render.LandscapeDrawDistance` preference) and
    /// `Render::UpdateFromPreferences` (when that preference *changes*).
    /// FullScreen / Resolution / RefreshRate take a different arm entirely and
    /// never reach here, and the region does not scale it.
    pub fn set_mid_radius(&mut self, mid_radius: i32) -> bool {
        if mid_radius < 1 || !self.blocks.is_empty() || self.load_point.is_some() {
            return false;
        }
        self.mid_radius = mid_radius;
        true
    }

    /// The block the square is centred on, or `None` when the landscape is
    /// released.
    pub fn load_point(&self) -> Option<u32> {
        self.load_point
    }

    /// The block words that *should* be resident for a load point: §3.8's
    /// `(2·mid_radius + 1)²` **square**, clipped to the `0..=254` grid
    /// (`cells.md` §3.1), **nearest first** — the load point, then Chebyshev
    /// shells outward.
    ///
    /// The clip is §3.8's null slot: the edge of the world is holes in the
    /// table, not a smaller table. The order matters — it is the order
    /// [`LScape::update_loadpoint`] loads in, so a budget or an interruption
    /// leaves the player standing on loaded ground rather than a hole.
    pub fn neighbourhood(&self, centre: u32) -> Vec<u32> {
        neighbourhood_of(centre, self.mid_radius)
    }

    /// Whether a block word is resident.
    pub fn contains(&self, block_word: u32) -> bool {
        self.blocks.contains_key(&block_word)
    }

    /// A resident block.
    pub fn get(&self, block_word: u32) -> Option<&Arc<LoadedBlock>> {
        self.blocks.get(&block_word)
    }

    /// **Item DOOR3** — write the interior half of some statics' registrations on the ONE
    /// block (`physics/collision.md` §3.8.1(d″); [`LoadedBlock::static_env_cells`]): each
    /// `(index, cells)` replaces that static's entry (an empty list removes it). A block
    /// whose entries change takes a fresh [`LoadedBlock::registration`], so a consumer that
    /// filed its statics by cell re-files them; an unchanged write touches nothing.
    pub fn set_static_env_cells(&mut self, block_word: u32, regs: &[(usize, Vec<u32>)]) {
        let Some(lb) = self.blocks.get_mut(&block_word) else {
            return;
        };
        let same = regs
            .iter()
            .all(|(i, c)| lb.static_env_cells.get(i).map_or(c.is_empty(), |o| o == c));
        if same {
            return;
        }
        let b = Arc::make_mut(lb);
        for (i, c) in regs {
            if c.is_empty() {
                b.static_env_cells.remove(i);
            } else {
                b.static_env_cells.insert(*i, c.clone());
            }
        }
        b.registration = crate::block::fresh_id();
    }

    /// `LScape::get_landblock` (§3.10(i) point 1): the resident block, **only
    /// when its `side_cell_count` is 8** — a reduced block is NULL, exactly as
    /// an empty slot is.
    pub fn get_landblock(&self, block_word: u32) -> Option<&Arc<LoadedBlock>> {
        self.blocks.get(&block_word).filter(|b| b.detail.is_full())
    }

    /// `LScape::get_landcell` (§3.10(i) point 1): the land cell `id` names, or
    /// NULL for any id whose block is not resident at full detail. There is no
    /// covering-cell fallback. Answers with the id itself — this client's
    /// cells are keyed by id.
    pub fn get_landcell(&self, id: u32) -> Option<u32> {
        let low = id & 0xFFFF;
        if !(1..=64).contains(&low) {
            return None;
        }
        self.get_landblock(block_word(id)).map(|_| id)
    }

    /// Every resident block, in block-word order.
    pub fn loaded(&self) -> impl Iterator<Item = (u32, &Arc<LoadedBlock>)> {
        self.blocks.iter().map(|(k, v)| (*k, v))
    }

    /// How many blocks are resident.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    /// Whether nothing is resident.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// `portals.md` §4.4's flag, and the one `portalspace.md` says the tunnel
    /// waits on.
    ///
    /// **Honest caveat, because a consumer gating on this needs it.** Retail's
    /// prefetch is asynchronous: `PreFetchCells` schedules, `blocking_for_cells`
    /// stays set while the fetch runs, and `CheckPrefetchStatus` re-polls on a
    /// 5.0 s floor. **This client's loads are synchronous** — [`LScape::prefetch`]
    /// raises the flag and the very next [`LScape::update_loadpoint`] lowers it,
    /// so between two calls it is true and across a call it is false. The flag
    /// is therefore *honest about residency* and is the right seam, but it will
    /// not, on its own, hold portal space open for a perceptible interval. Making
    /// the load actually asynchronous is a separate item.
    pub fn blocking_for_cells(&self) -> bool {
        self.blocking_for_cells
    }

    /// **Item FT6** — how many blocks at the current load point were refused (no record):
    /// `CellManager::all_cells_available` is false while any is (`physics/frame.md` §3.7.2
    /// W9a's gate).
    pub fn failed_count(&self) -> usize {
        self.failed.len()
    }

    /// §4.4's progress pair as `SendNotice_RuntimeDDDStatus` reports it:
    /// `(done, total)` for the ring at the current load point.
    pub fn prefetch_progress(&self) -> (u32, u32) {
        (self.prefetch_done, self.prefetch_total)
    }

    /// `LScape::PreFetchCells` (§4.4), outdoor arm: count what the ring at
    /// `centre` still needs and set [`LScape::blocking_for_cells`] if
    /// `blocking` and anything is missing. Returns the number missing.
    ///
    /// The §4.4 short-circuit is reproduced: when nothing is missing and the
    /// **block word** has not changed, this is a no-op.
    pub fn prefetch(&mut self, centre: u32, blocking: bool) -> u32 {
        let want = self.neighbourhood(centre);
        self.prefetch_total = want.len() as u32;
        let missing = want
            .iter()
            .filter(|b| !self.blocks.contains_key(b) && !self.failed.contains_key(b))
            .count() as u32;
        self.prefetch_done = self.prefetch_total - missing;
        if blocking && missing > 0 {
            self.blocking_for_cells = true;
        } else if missing == 0 {
            self.blocking_for_cells = false;
        }
        missing
    }

    /// `LScape::release_all()` (`portals.md` §4.2(a)): **unload every
    /// landblock**. This is the sealed-interior arm — a cell with
    /// `seen_outside == 0` and `keep_lscape_loaded == 0` has no outside, and
    /// retail drops the whole landscape rather than keeping it behind the
    /// walls. The load point goes with it: there is no landscape to be
    /// centred on.
    /// **Item TC1** — `DBOCache::UseTime` for LAND_BLOCK, once a frame after the clock
    /// latch (`world/objects.md` §3.8.0): past 21 parked, the oldest goes once its release
    /// is more than 30 s old, one per call. Answers whether a block was destroyed — its
    /// cells' composite references go with it (`cells.md` §3.5.2.1).
    pub fn land_block_use_time(&mut self, now: f64) -> bool {
        match self.land_blocks.use_time_record(now) {
            Some((did, lb)) => {
                if lb.statics_init {
                    self.evicted_statics.push(did >> 16);
                }
                true
            }
            None => false,
        }
    }

    /// **Item SC4** — the blocks whose parked record the cache destroyed while it held
    /// statics, since the last call: `Destroy` → `destroy_static_objects`.
    pub fn take_evicted_statics(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.evicted_statics)
    }

    /// **Item SC4 — `CLandBlock::release_all`** (`world/cells.md` §3.8.1 (a)): `release_objs`
    /// unlinks every shadow from the block's 64 cells (`remove_shadow_object` nulls the
    /// shadow's cell) and `ReleaseObjCell` skips the statics; `DBObj::Release` parks the
    /// record WHOLE — its statics, its scenery and its buildings kept. A record the park
    /// pushes past the maximum is destroyed at once, statics and all.
    fn park_block(&mut self, b: u32, mut lb: Arc<LoadedBlock>) {
        if lb
            .statics
            .iter()
            .any(|s| s.shadows.iter().flatten().any(|c| block_word(*c) == b))
        {
            let block = Arc::make_mut(&mut lb);
            for s in &mut block.statics {
                for sh in &mut s.shadows {
                    if sh.is_some_and(|c| block_word(c) == b) {
                        *sh = None;
                    }
                }
            }
            block.registration = crate::block::fresh_id();
        }
        if let Some((did, old)) = self.land_blocks.park_record(block_did(b).raw(), lb) {
            if old.statics_init {
                self.evicted_statics.push(did >> 16);
            }
        }
    }

    /// **Item TC1** — the codes the parked blocks' cells name: each still holds its
    /// composite (`cells.md` §3.5.2.1).
    pub fn parked_codes(&self) -> BTreeSet<u32> {
        self.land_blocks
            .parked_records()
            .flat_map(|(_, lb, _)| lb.terrain.cells.iter().map(|c| c.code))
            .collect()
    }

    /// **Item TC1** — the LAND_BLOCK free list: `(parked, destroyed so far, the oldest
    /// and the youngest release stamp)`.
    pub fn land_block_census(&self) -> (usize, u64, Option<f64>, Option<f64>) {
        let stamps: Vec<f64> = self
            .land_blocks
            .parked_records()
            .map(|(_, _, t)| t)
            .collect();
        (
            stamps.len(),
            self.land_blocks.destroyed,
            stamps.first().copied(),
            stamps.last().copied(),
        )
    }

    pub fn release_all(&mut self) -> Vec<u32> {
        // Item BP1: a whole release supersedes a held move.
        self.pending = None;
        let released: Vec<u32> = self.blocks.keys().copied().collect();
        // Item TC1: `CLandBlock::release_all` parks each record on LAND_BLOCK's free
        // list in the table's order (`cells.md` §3.5.2.1) — past 144 the oldest goes.
        for (b, lb) in std::mem::take(&mut self.blocks) {
            self.park_block(b, lb);
        }
        self.failed.clear();
        self.load_point = None;
        self.blocking_for_cells = false;
        self.prefetch_done = 0;
        self.prefetch_total = 0;
        released
    }

    /// `LScape::update_loadpoint(id)` (`cells.md` §3.8, `portals.md` §4.1
    /// step 7 / §4.2(a)): move the load point to `centre`'s block, load every
    /// block of the new **square** that is not already resident, release every
    /// block that is no longer in it, and rebuild any block whose LOD band
    /// changed.
    ///
    /// This is the whole of defect 35's mechanism. `centre` is a *block word*
    /// — call it with [`block_word`] of an outdoor id, or of
    /// [`outside_cell_id`] for §4.2(a)'s indoor re-anchor.
    ///
    /// **Shift or rebuild.** §3.8 step 4 splits the move two ways: a full
    /// rebuild when the table is new or the step is at least `mid_width`
    /// blocks on either axis, and an in-place shift otherwise. The resident
    /// *set* is the same either way — it is a set difference — so the split is
    /// recorded in [`LoadReport::rebuilt`] rather than branching the code, and
    /// asserted there.
    ///
    /// A block whose records do not resolve is recorded in
    /// [`LoadReport::failed`] and skipped: the map edge and the handful of
    /// blocks with no LandBlock record must not take the whole square down
    /// with them.
    pub fn update_loadpoint<C: CellSource, P: PortalSource>(
        &mut self,
        cell: &mut C,
        portal: &mut P,
        region: &RegionDesc,
        centre: u32,
        cache: &mut MeshCache,
    ) -> LoadReport {
        self.update_loadpoint_with_parked(cell, portal, region, centre, cache, &mut BTreeMap::new())
    }

    /// **Item HH13** — [`Self::update_loadpoint`] with a PARKED table: for a
    /// block this move would LOAD, a parked `LoadedBlock` for the same block
    /// word at the same LOD band is adopted as is — no record read, no
    /// `generate`, no `init_static_objs` here, because the parked block IS
    /// that work, done by the compose worker's own `update_loadpoint` on a
    /// snapshot of this table for this load point (HH12 §1d: the load and
    /// the grab are a pure function of the entering block set). Release,
    /// regenerate, the reload pass and every failure arm run exactly as in
    /// the plain call; a parked block at another band, or for a block not
    /// entering, is ignored. Adopted blocks are named in
    /// [`LoadReport::adopted`].
    pub fn update_loadpoint_with_parked<C: CellSource, P: PortalSource>(
        &mut self,
        cell: &mut C,
        portal: &mut P,
        region: &RegionDesc,
        centre: u32,
        cache: &mut MeshCache,
        parked: &mut BTreeMap<u32, Arc<LoadedBlock>>,
    ) -> LoadReport {
        // Item BP1: a move the physics change made and held is this update's too.
        let mut report = self.pending.take().unwrap_or_default();
        let previous = self.load_point;
        // §3.8 step 4: forced (no previous load point), or a step of at least
        // mid_width on either axis, means release_all + a fresh table.
        report.rebuilt |= match previous {
            None => true,
            Some(old) => {
                let (dx, dy) = block_shift(old, centre);
                dx.abs() >= self.mid_width() || dy.abs() >= self.mid_width()
            }
        };
        if previous != Some(centre) {
            // A moved load point retires the previous point's failures: a
            // block refused from over there is worth one more try from here.
            self.failed.clear();
        }
        self.load_point = Some(centre);

        let resident: BTreeSet<u32> = self.blocks.keys().copied().collect();
        let (to_load, to_release) = plan(&resident, centre, self.mid_radius);
        let want: BTreeSet<u32> = self.neighbourhood(centre).into_iter().collect();

        // Release first, so the peak resident count is one square's and not
        // two.
        let t_release = std::time::Instant::now();
        for b in to_release {
            // Item CR2: a block released with its statics — `destroy_static_objects`.
            // Item TC1: the record itself parks on LAND_BLOCK's free list, its cells
            // (and so its terrain composites) kept until the list destroys it
            // (`cells.md` §3.5.2.1).
            // Item SC4 — `world/cells.md` §3.8.1 (a): the park keeps the statics; only a
            // LAND_BLOCK eviction destroys them (reported below as it happens).
            if let Some(lb) = self.blocks.remove(&b) {
                self.park_block(b, lb);
            }
            // The block's cells release their objects: a shadow another
            // block's static held in them goes NULL (`remove_shadow_object`).
            self.null_shadows_into(b);
            report.released.push(b);
        }
        report.ms_release += t_release.elapsed().as_secs_f64() * 1000.0;
        self.failed.retain(|b, _| want.contains(b));

        // §3.8's fixed bands are relative to the load point, so a block that
        // stayed resident can still have changed detail — its divisor, or only
        // its seam `Direction` (§3.10(c)). `update_block` regenerates it in
        // place at the new band (§3.10(h) step 2).
        //
        // **Leaving the core destroys its objects** (§3.10(i), A·R152 —
        // `scenery.md` §3.2 step 1 CORRECTED): `notify_change_size` runs
        // BEFORE `generate`, while the 64 cells still exist — every other
        // block's shadow in them is released, then the block's statics, its
        // scenery and its buildings go ([`regenerate_block`]). Between reduced
        // levels there is no notify, and a block returning to the core comes
        // back EMPTY: the grab below rebuilds it as a first load.
        let moved: Vec<u32> = self
            .blocks
            .iter()
            .filter(|(b, lb)| lb.detail != block_detail_of(centre, **b))
            .map(|(b, _)| *b)
            .collect();
        for b in moved {
            let now = block_detail_of(centre, b);
            if self.blocks[&b].detail.is_full() && !now.is_full() {
                self.null_shadows_into(b);
                // Item CR2: `notify_change_size` runs on this block — here
                // (`regenerate_block`) or in the worker's copy adopted below.
                report.statics_destroyed.push(b);
            }
            let was = self.blocks[&b].detail;
            // HH13: a parked block already regenerated at this band (and, if
            // it entered the core, already grabbed) is adopted; the shadow
            // release above and the bookkeeping below are the crossing's.
            if let Some(pb) = parked.remove(&b) {
                if pb.did == block_did(b) && pb.detail == now {
                    // Item CR2: the worker's grab made this block's statics
                    // (`init_static_objs`' first-load arm) as it entered the core.
                    if pb.statics_init && now.is_full() && !was.is_full() {
                        report.statics_inited.push(b);
                    }
                    self.blocks.insert(b, pb);
                    report.redetailed.push(b);
                    report.adopted.push(b);
                    if was.divisor == now.divisor {
                        report.direction_only.push(b);
                    }
                    continue;
                }
            }
            let block = self
                .blocks
                .get_mut(&b)
                .expect("iterating this table's own keys");
            let t_one = std::time::Instant::now();
            match regenerate_block(Arc::make_mut(block), region, now) {
                Ok(()) => {
                    let d = t_one.elapsed().as_secs_f64() * 1000.0;
                    report.ms_regenerate += d;
                    report.redetailed.push(b);
                    if was.divisor == now.divisor {
                        report.direction_only.push(b);
                        report.ms_regenerate_direction_only += d;
                    }
                }
                Err(e) => {
                    // A block that generated once and refuses now is a corrupt
                    // record, not a map edge: drop it rather than keep a mesh
                    // at the wrong detail.
                    let msg = e.to_string();
                    self.blocks.remove(&b);
                    self.failed.insert(b, msg.clone());
                    report.failed.push((b, msg));
                }
            }
        }

        // Load nearest first — `neighbourhood` documents why.
        let t_load = std::time::Instant::now();
        for b in to_load {
            if self.failed.contains_key(&b) {
                continue;
            }
            // Item TC1: a record parked on LAND_BLOCK's free list is in memory — a hit.
            let from_free = self.land_blocks.take(block_did(b).raw());
            if let Some(pb) = parked.remove(&b) {
                if pb.did == block_did(b) && pb.detail == block_detail_of(centre, b) {
                    // Item FX7 — `world/cells.md` §3.8.1 (b)/(c): a block the worker took back
                    // off LAND_BLOCK's free list is the SAME object with the same statics. Kept
                    // (into the core) → nothing made, nothing destroyed; step 10's guard ran
                    // in the worker (outside the core) → its statics' destroy is reported here,
                    // as the main path's take-back reports it. Item CR2: a first load's statics
                    // were built by the worker's grab.
                    let had = from_free
                        .as_ref()
                        .filter(|f| f.statics_init)
                        .map(|f| f.statics_gen);
                    let same = had.is_some_and(|g| pb.statics_init && pb.statics_gen == g);
                    if had.is_some() && !same {
                        report.statics_destroyed.push(b);
                    }
                    if pb.statics_init && !same {
                        report.statics_inited.push(b);
                    }
                    self.blocks.insert(b, pb);
                    report.loaded.push(b);
                    report.adopted.push(b);
                    continue;
                }
            }
            if let Some(mut lb) = from_free {
                let now = block_detail_of(centre, b);
                let block = Arc::make_mut(&mut lb);
                // Item SC4 — `world/cells.md` §3.8.1 (b)/(c): the SAME object comes back
                // with its statics. Into the core it keeps them — the grab's reuse arm
                // (`reload_plan`: `adjust_scene_obj_height`, then `calc_cross_cells_static`
                // for each, the park having nulled their shadows). Outside the core step 10's
                // guard (`regenerate_block`'s `notify_change_size`) destroys them.
                let had = block.statics_init;
                let ok = block.detail == now || regenerate_block(block, region, now).is_ok();
                if had && !block.statics_init {
                    report.statics_destroyed.push(b);
                }
                if ok {
                    self.blocks.insert(b, lb);
                    report.loaded.push(b);
                    report.land_block_hits.push(b);
                    continue;
                }
            }
            match load_block(
                cell,
                portal,
                region,
                block_did(b),
                cache,
                block_detail_of(centre, b),
            ) {
                Ok(lb) => {
                    // Item EM5: `load_block` runs `init_static_objs`' first-load arm
                    // itself on a full-detail block (`crossing.md` §1.5 step 15 —
                    // every core block at login's first load, and at a full rebuild),
                    // so the grab below skips it: report it here or no one does.
                    if lb.statics_init {
                        report.statics_inited.push(b);
                    }
                    self.blocks.insert(b, Arc::new(lb));
                    report.loaded.push(b);
                }
                Err(e) => {
                    let msg = e.to_string();
                    self.failed.insert(b, msg.clone());
                    report.failed.push((b, msg));
                }
            }
        }

        report.ms_load += t_load.elapsed().as_secs_f64() * 1000.0;
        // Item SC4: a park past the maximum destroyed the oldest at once.
        report
            .statics_destroyed
            .extend(std::mem::take(&mut self.evicted_statics));
        self.prefetch_total = want.len() as u32;
        self.prefetch_done = (self.blocks.len() + self.failed.len()) as u32;
        self.blocking_for_cells = false;
        // `CellManager::ChangePosition` grabs the new cell's visible set right
        // after `update_loadpoint` (§3.10(i)); both of this client's callers
        // are that path, so the grab is part of the move here.
        let t_grab = std::time::Instant::now();
        self.grab_visible_cells(cell, portal, region, cache, &mut report);
        report.ms_grab += t_grab.elapsed().as_secs_f64() * 1000.0;
        self.make_physics_faces(cell, portal, region, cache, &mut report);
        report
    }

    /// **Item BP1** — the physics face of every full-detail block whose statics were made
    /// and which has none (`world/cells.md` §3.8.1: one `CLandBlock` — the collision
    /// surface and the stablist are the block's, made with its statics by the same
    /// `init_static_objs` first-load arm). A block taken back with its statics keeps its
    /// face (the reuse arm makes nothing) — unless the reuse arm moved a static (item ST6:
    /// the face reads the drawn part arrays, so it is made again from the moved parts).
    fn make_physics_faces<C: CellSource, P: PortalSource>(
        &mut self,
        cell: &mut C,
        portal: &mut P,
        region: &RegionDesc,
        cache: &mut MeshCache,
        report: &mut LoadReport,
    ) {
        let want: Vec<u32> = self
            .blocks
            .iter()
            .filter(|(_, b)| b.detail.is_full() && b.statics_init && b.physics.is_none())
            .map(|(k, _)| *k)
            .collect();
        for b in want {
            // Item ST6: from the block's own ONE static list (the drawn part arrays).
            let collision = match crate::collide::block_collision(
                cell,
                portal,
                region,
                &self.blocks[&b],
                cache,
                self.collision_list,
            ) {
                Ok(c) => c,
                Err(e) => {
                    report.failed.push((b, format!("physics face: {e}")));
                    continue;
                }
            };
            let stablist = match crate::buildings::building_view_cells(cell, b) {
                Ok(ids) => ids,
                Err(e) => {
                    report
                        .failed
                        .push((b, format!("physics face stablist: {e}")));
                    Vec::new()
                }
            };
            let block = self.blocks.get_mut(&b).expect("a resident block");
            Arc::make_mut(block).physics = Some(Arc::new(PhysicsFace {
                collision,
                stablist,
            }));
        }
    }

    /// `LScape::grab_visible_cells`' landscape half (§3.10(i), `scenery.md`
    /// §3.2): on every full-detail block, `init_static_objs` — its FIRST-LOAD
    /// arm on a block that holds no statics (one that returned to the core
    /// empty), else its RELOAD arm: `adjust_scene_obj_height`, then
    /// `calc_cross_cells_static` on each static that is not completely
    /// visible, against the cells that are live now.
    fn grab_visible_cells<C: CellSource, P: PortalSource>(
        &mut self,
        cell: &mut C,
        portal: &mut P,
        region: &RegionDesc,
        cache: &mut MeshCache,
        report: &mut LoadReport,
    ) {
        let full: Vec<u32> = self
            .blocks
            .iter()
            .filter(|(_, b)| b.detail.is_full())
            .map(|(k, _)| *k)
            .collect();
        let t_init = std::time::Instant::now();
        for &b in &full {
            if self.blocks[&b].statics_init {
                continue;
            }
            let block = self.blocks.get_mut(&b).expect("a resident block");
            match init_static_objs(Arc::make_mut(block), cell, portal, region, cache) {
                Ok(()) => {
                    report.regrabbed.push(b);
                    report.statics_inited.push(b);
                }
                Err(e) => report.failed.push((b, e.to_string())),
            }
        }
        report.ms_grab_init += t_init.elapsed().as_secs_f64() * 1000.0;
        let t_reload = std::time::Instant::now();
        let live: BTreeSet<u32> = full.iter().copied().collect();
        let is_live = |id: u32| {
            let low = id & 0xFFFF;
            (1..=64).contains(&low) && live.contains(&block_word(id))
        };
        for &b in &full {
            let plan = reload_plan(&self.blocks[&b], is_live);
            if plan.is_empty() {
                continue;
            }
            let block = self.blocks.get_mut(&b).expect("a resident block");
            match apply_reload(Arc::make_mut(block), plan, portal, cache) {
                Ok(()) => report.reregistered.push(b),
                Err(e) => report.failed.push((b, e.to_string())),
            }
        }
        report.ms_grab_reload += t_reload.elapsed().as_secs_f64() * 1000.0;
    }

    /// `CObjCell::release_objects` over every cell of block `gone`, as seen
    /// from the OTHER blocks: each shadow a static of theirs held in one of
    /// those cells goes NULL (`remove_shadow_object`), so the static is no
    /// longer completely visible and re-registers at the next grab (§3.10(i)).
    fn null_shadows_into(&mut self, gone: u32) {
        let holders: Vec<u32> = self
            .blocks
            .iter()
            .filter(|(k, b)| {
                **k != gone
                    && b.statics
                        .iter()
                        .any(|s| s.shadows.iter().flatten().any(|c| block_word(*c) == gone))
            })
            .map(|(k, _)| *k)
            .collect();
        for k in holders {
            let block = Arc::make_mut(self.blocks.get_mut(&k).expect("a resident block"));
            for s in &mut block.statics {
                for sh in &mut s.shadows {
                    if sh.is_some_and(|c| block_word(c) == gone) {
                        *sh = None;
                    }
                }
            }
            block.registration = crate::block::fresh_id();
        }
    }
}

/// §3.8 step 2's `get_block_shift`: the move in **blocks**, per axis.
///
/// The two block words' coordinates differ directly, which is the same answer
/// as retail's arithmetic shift of the global cell coordinates by 3 with its
/// round-toward-zero fix-up — a block word *is* the shifted coordinate. The
/// "force" case (`old == 0`) is not expressible here: this client's load point
/// is an `Option`, and `None` is what carries it.
pub fn block_shift(old: u32, new: u32) -> (i32, i32) {
    (
        ((new >> 8) as i32) - ((old >> 8) as i32),
        ((new & 0xFF) as i32) - ((old & 0xFF) as i32),
    )
}

/// The **pure residency decision**: given what is resident now and where the
/// load point is moving to, what must be loaded (in ring order) and what must
/// be released.
///
/// Split out of [`LScape::update_loadpoint`] deliberately. The policy is the
/// whole of defect 35 and it is the part worth testing exhaustively, but a
/// `LoadedBlock` cannot be fabricated cheaply — so the policy is tested here
/// over bare block words, and the DAT-backed round trip is gated by the
/// `world-lscape` parity row over the real landblocks.
pub fn plan(resident: &BTreeSet<u32>, centre: u32, radius: i32) -> (Vec<u32>, Vec<u32>) {
    let want = neighbourhood_of(centre, radius);
    let want_set: BTreeSet<u32> = want.iter().copied().collect();
    let to_load = want
        .into_iter()
        .filter(|b| !resident.contains(b))
        .collect::<Vec<_>>();
    let to_release = resident
        .iter()
        .copied()
        .filter(|b| !want_set.contains(b))
        .collect::<Vec<_>>();
    (to_load, to_release)
}

/// [`LScape::neighbourhood`]'s rule as a free function, so a test or a caller
/// can ask for a ring without an `LScape`.
///
/// Nearest-first by Chebyshev ring, then by `(dx, dy)` within a ring, so the
/// order is total and deterministic.
pub fn neighbourhood_of(centre: u32, radius: i32) -> Vec<u32> {
    let (cx, cy) = ((centre >> 8) as i32, (centre & 0xFF) as i32);
    let mut out = Vec::with_capacity(((2 * radius + 1) * (2 * radius + 1)) as usize);
    for r in 0..=radius.max(0) {
        for dx in -r..=r {
            for dy in -r..=r {
                // Only this ring's shell — the inner rings are already out.
                if dx.abs().max(dy.abs()) != r {
                    continue;
                }
                let (x, y) = (cx + dx, cy + dy);
                if !(0..=BLOCK_COORD_MAX).contains(&x) || !(0..=BLOCK_COORD_MAX).contains(&y) {
                    continue;
                }
                out.push(((x as u32) << 8) | y as u32);
            }
        }
    }
    out
}

/// The one error this module adds over [`WorldError`]: a caller asked to
/// centre the landscape on something that is not an outdoor cell.
pub fn require_outdoor(objcell_id: u32) -> Result<u32, WorldError> {
    if is_outdoor_cell(objcell_id) {
        Ok(block_word(objcell_id))
    } else {
        Err(WorldError::NotALandBlock(DataId::new(objcell_id)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outdoor_discriminator_is_the_low_word_under_0x100() {
        // portals.md §4.1 step 6, byte for byte: `(id & 0xFFFF) < 0x100`.
        assert!(is_outdoor_cell(0xAB94_0000));
        assert!(is_outdoor_cell(0xAB94_00FF));
        assert!(!is_outdoor_cell(0xAB94_0100));
        // And the boundary the rule is written to exclude: `0xFFFF` is the
        // *LandBlock record* selector, not an outside cell, so it fails the
        // test. Pinned because `block_did` produces exactly this id and a
        // caller that round-trips it back through the discriminator would
        // otherwise silently classify the landscape as indoors.
        assert!(!is_outdoor_cell(0xAB94_FFFF));
    }

    #[test]
    fn outside_cell_id_projects_to_the_landblock() {
        assert_eq!(outside_cell_id(0xAB94_0123), 0xAB94_FFFF);
        assert_eq!(outside_cell_id(0xAB94_FFFF), 0xAB94_FFFF);
        assert_eq!(block_word(0xAB94_0123), 0xAB94);
        assert_eq!(block_did(0xAB94).raw(), 0xAB94_FFFF);
    }

    /// `cells.md` §3.10(c): `get_block_orient`'s `Direction` by the band's own
    /// radius `r` = its divisor, and §3.10(c)'s radius-11 census (the spec's
    /// numbers): 9 / 16 / 56 / 448 per band, 11 each of N/S/E/W, 3 of each
    /// diagonal, 473 `IN_VIEWER_BLOCK`.
    #[test]
    fn block_orient_directions_and_the_radius_11_census() {
        use Direction::*;
        assert_eq!(block_detail(0, 0), BlockDetail::FULL);
        assert_eq!(block_detail(1, 0).dir, East);
        assert_eq!(block_detail(-1, 1).dir, NorthWest);
        assert_eq!(
            block_detail(0, -2),
            BlockDetail {
                divisor: 2,
                dir: South
            }
        );
        assert_eq!(
            block_detail(-4, -4),
            BlockDetail {
                divisor: 4,
                dir: SouthWest
            }
        );
        assert_eq!(
            block_detail(3, 1),
            BlockDetail {
                divisor: 4,
                dir: InViewerBlock
            }
        );
        assert_eq!(block_detail(5, 0).dir, InViewerBlock);
        let mut per_dir = [0usize; 9];
        let mut per_div = [0usize; 9];
        for dx in -11..=11 {
            for dy in -11..=11 {
                let d = block_detail(dx, dy);
                per_dir[d.dir as usize] += 1;
                per_div[d.divisor as usize] += 1;
            }
        }
        assert_eq!(per_dir, [473, 11, 11, 11, 11, 3, 3, 3, 3]);
        assert_eq!(
            (per_div[1], per_div[2], per_div[4], per_div[8]),
            (9, 16, 56, 448)
        );
    }

    #[test]
    fn radius_zero_is_the_load_point_alone() {
        assert_eq!(neighbourhood_of(0x8080, 0), vec![0x8080]);
    }

    #[test]
    fn radius_one_is_nine_blocks_nearest_first() {
        let n = neighbourhood_of(0x8080, 1);
        assert_eq!(n.len(), 9);
        assert_eq!(n[0], 0x8080, "the load point is loaded first");
        let want: BTreeSet<u32> = [
            0x7F7F, 0x7F80, 0x7F81, 0x807F, 0x8080, 0x8081, 0x817F, 0x8180, 0x8181,
        ]
        .into_iter()
        .collect();
        assert_eq!(n.iter().copied().collect::<BTreeSet<_>>(), want);
    }

    #[test]
    fn rings_come_out_in_chebyshev_order() {
        let n = neighbourhood_of(0x8080, 2);
        assert_eq!(n.len(), 25);
        let ring = |b: u32| {
            let (x, y) = ((b >> 8) as i32, (b & 0xFF) as i32);
            (x - 0x80).abs().max((y - 0x80).abs())
        };
        let rings: Vec<i32> = n.iter().map(|b| ring(*b)).collect();
        let mut sorted = rings.clone();
        sorted.sort_unstable();
        assert_eq!(
            rings, sorted,
            "nearest-first, so an interruption leaves the player on ground"
        );
    }

    #[test]
    fn the_ring_clips_at_the_grid_edge() {
        // cells.md §3.1: block coords are 0..=254. A corner block's ring is a
        // quarter of one, and that is correct, not an error.
        let n = neighbourhood_of(0x0000, 1);
        assert_eq!(n.len(), 4, "SW corner: only +x/+y neighbours exist");
        let n = neighbourhood_of(0xFEFE, 1);
        assert_eq!(n.len(), 4, "NE corner");
        let n = neighbourhood_of(0x0080, 1);
        assert_eq!(n.len(), 6, "west edge");
    }

    /// The block words of a radius-1 ring, as a set.
    fn ring(centre: u32) -> BTreeSet<u32> {
        neighbourhood_of(centre, 1).into_iter().collect()
    }

    #[test]
    fn a_standing_still_load_point_loads_and_releases_nothing() {
        let (load, release) = plan(&ring(0x8080), 0x8080, 1);
        assert!(load.is_empty(), "re-entering the same block is a no-op");
        assert!(release.is_empty());
    }

    #[test]
    fn one_block_east_loads_a_column_and_releases_a_column() {
        // This IS defect 35: crossing a seam must load the three blocks that
        // came into range and DROP the three that left, not reload the world.
        let (load, release) = plan(&ring(0x8080), 0x8180, 1);
        assert_eq!(
            load.iter().copied().collect::<BTreeSet<_>>(),
            [0x827F, 0x8280, 0x8281]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            "the new east column"
        );
        assert_eq!(
            release.iter().copied().collect::<BTreeSet<_>>(),
            [0x7F7F, 0x7F80, 0x7F81]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            "the west column falls out of range"
        );
        assert_eq!(load.len(), 3);
        assert_eq!(release.len(), 3);
    }

    #[test]
    fn a_diagonal_seam_crossing_turns_over_five_blocks_each_way() {
        let (load, release) = plan(&ring(0x8080), 0x8181, 1);
        assert_eq!(load.len(), 5);
        assert_eq!(release.len(), 5);
        // The four blocks the two rings share must NOT be reloaded.
        let kept: BTreeSet<u32> = ring(0x8080).intersection(&ring(0x8181)).copied().collect();
        assert_eq!(kept.len(), 4);
        for k in &kept {
            assert!(!load.contains(k), "{k:#06x} is already resident");
            assert!(!release.contains(k), "{k:#06x} is still in range");
        }
    }

    #[test]
    fn a_teleport_far_away_releases_the_whole_old_ring() {
        let (load, release) = plan(&ring(0x8080), 0x2020, 1);
        assert_eq!(load.len(), 9);
        assert_eq!(release.len(), 9);
        assert!(release.iter().copied().collect::<BTreeSet<_>>() == ring(0x8080));
    }

    #[test]
    fn planning_from_nothing_loads_the_whole_ring_in_order() {
        let (load, release) = plan(&BTreeSet::new(), 0x8080, 1);
        assert_eq!(load.len(), 9);
        assert_eq!(load[0], 0x8080, "the load point first");
        assert!(release.is_empty());
    }

    #[test]
    fn release_all_drops_everything_including_the_load_point() {
        // §4.2(a): a sealed interior has no outside, so there is no landscape
        // AND nothing for it to be centred on.
        let mut ls = LScape::new(1);
        ls.load_point = Some(0x8080);
        ls.blocking_for_cells = true;
        let released = ls.release_all();
        assert!(released.is_empty());
        assert_eq!(ls.load_point(), None);
        assert!(!ls.blocking_for_cells());
        assert_eq!(ls.prefetch_progress(), (0, 0));
    }

    /// §3.8: the constructor seeds 5; `SmartBox::SetRegion`'s
    /// `SetMidRadius(preference)` on the still-null table applies the radius;
    /// `r < 1` and a live table are refused with the radius kept, so a change
    /// must reset first. The shipped 8 is 289 blocks; the reference rig's High 11 is 529.
    #[test]
    fn set_mid_radius_is_the_region_path_and_refuses_a_live_table() {
        let mut ls = LScape::default();
        assert_eq!(ls.mid_radius(), CTOR_MID_RADIUS);
        assert!(ls.set_mid_radius(11));
        assert_eq!(ls.mid_width(), 23);
        assert_eq!(ls.neighbourhood(0x8080).len(), 529);
        assert!(!ls.set_mid_radius(0));
        assert_eq!(ls.mid_radius(), 11);
        ls.load_point = Some(0x8080);
        assert!(
            !ls.set_mid_radius(8),
            "a live table is never resized in place"
        );
        assert_eq!(ls.mid_radius(), 11);
        ls.release_all();
        assert!(ls.set_mid_radius(8));
        assert_eq!(ls.neighbourhood(0x8080).len(), 289);
    }

    #[test]
    fn prefetch_counts_what_the_ring_still_needs() {
        let mut ls = LScape::new(1);
        // Nothing resident: all nine missing, and `blocking` raises the flag.
        assert_eq!(ls.prefetch(0x8080, true), 9);
        assert!(ls.blocking_for_cells());
        assert_eq!(ls.prefetch_progress(), (0, 9));
        // Non-blocking never raises it (§4.4: "if `blocking` and anything is
        // still missing").
        let mut ls = LScape::new(1);
        assert_eq!(ls.prefetch(0x8080, false), 9);
        assert!(!ls.blocking_for_cells());
    }
}

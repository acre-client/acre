//! Indoor cells as drawable geometry: which `EnvCell`s are loaded, which are
//! visible from the one you stand in, and what each one puts on screen.
//!
//! Implemented from `specs/world/envcell.md` — §3.11 ("what it takes to DRAW
//! the cell") is the whole brief, with §3.1–§3.10 supplying the record. The
//! record *readers* are `ac_dat::envcell` (B.1a); this module is the layer
//! above them, the same relation `block` has to `ac_dat::landblock`.
//!
//! **The five things §3.11 says a client still needs after parsing**, and where
//! each one is here:
//!
//! 1. the `CCellStruct` behind the environment DID + index — [`CellManager`]
//!    caches the `Environment` record and indexes it with `cell_struct`
//!    (`get_cellstruct` is a bare array index, §3.7);
//! 2. the Surface records the **cell's own** array names, *in that order* —
//!    [`LoadedCell::mesh`] is built with the cell's surface DIDs, so a polygon's
//!    `pos_surface` indexes them (§3.2 field 7). This is what re-textures one
//!    shared room shape per cell, and it is why the mesh cache is keyed on the
//!    surface list as well as on the cellstruct;
//! 3. the cell's Position as the model transform — [`LoadedCell::world`],
//!    block-local plus the block origin (§3.2 field 10 / §3.11 step 4);
//! 4. the per-vertex UV chosen by the polygon's `pos_uv_indices` rather than by
//!    the vertex — `mesh::build_mesh_from` already does exactly that (§3.9);
//! 5. a light array sized to the vertex count — B.R4's, and it is
//!    `ac_render::lighting`'s burn-in over [`LoadedCell::mesh`] with the lights
//!    this module collects into [`LoadedCell::lights`] (`render/lighting.md`
//!    §3.4).
//!
//! **Three upstream behaviours reproduced rather than improved:**
//!
//! * `PView::DrawCells` **skips a cell whose `drawing_bsp` is null**, in all
//!   three passes, and `DrawEnvCell` would dereference it (§3.11/§4). Three
//!   retail cellstructs have none, referenced by 8,236 cells of the 2015 set.
//!   [`LoadedCell::mesh`] is `None` for those and the draw skips them; the cell
//!   still loads, still has statics, and is still a legal stab-list neighbour.
//! * The block word that expands a cell's 16-bit references is the **`cell_id`
//!   field's** high word, not the DataId's (§4). [`ac_dat::envcell::EnvCell::block`]
//!   is the one place that decides it and this module never re-derives it.
//! * **A block owns exactly `num_cells` EnvCells** and a few blocks carry orphan
//!   records past that count which the client never loads (§3.1). [`CellManager`]
//!   reads the block's `LandBlockInfo` once and refuses anything at or above the
//!   bound with [`WorldError::OrphanEnvCell`] — a named refusal, so if this ever
//!   fires on a cell a server actually put a character in, the run says so
//!   instead of drawing something retail would not.
//!
//! **Not here, and deliberately.** Collision and the BSP walks are B.2's
//! (`specs/physics/bsp.md`); portal traversal is B.R2's. This module reads the
//! stab list and the portal records as *data* and does nothing with them beyond
//! naming neighbours — `visible_from` is §3.5's potentially-visible set, not a
//! visibility test. Retail narrows it further at draw time
//! (`find_visible_child_cell` → `point_in_cell`), which needs the cell BSP and
//! is therefore downstream of B.2.

use crate::block::{BlockLight, MeshCache, PortalSource, StaticInstance};
use crate::block::{CellSource, StaticKind, StaticPlacement};
use crate::dbocache::RecordCache;
use crate::mesh::{build_mesh_from, TriMesh};
use crate::WorldError;
use ac_dat::did::{cell_selector, divine_type, DB_TYPE_SETUP};
use ac_dat::envcell::{EnvCell, Environment};
use ac_dat::landblock::LandBlockInfo;
use ac_dat::setup::Frame;
use ac_types::DataId;
use std::collections::HashMap;
use std::sync::Arc;

/// §3.1: the LandBlockInfo selector — where a block's `num_cells` is read from.
const LBI_SELECTOR: u32 = 0xFFFE;
/// §3.1: the first EnvCell selector in a block.
const FIRST_ENVCELL: u32 = 0x0100;

/// One loaded indoor cell: the record, where it stands, the room's geometry,
/// and the statics standing in it.
#[derive(Debug, Clone)]
pub struct LoadedCell {
    pub did: DataId,
    /// **Item PF8** — the ENVIRONMENT record this cell links (§3.7), released
    /// to that cache's free list when the cell record is destroyed.
    pub env_did: DataId,
    pub cell: EnvCell,
    /// §3.2 field 10 + §3.11 step 4: the cell's placement frame, **block-local**
    /// — the record's Position verbatim, origin measured from the cell's own
    /// landblock origin, quaternion verbatim. This is the model transform the
    /// room mesh is drawn under (`positionPush(3, &cell->pos)`, the same
    /// instructions as terrain — `camera.md` §3.13.1 item 16); the block delta
    /// to the viewer is added at draw time and nowhere here.
    pub frame: Frame,
    /// The room, as a triangle list over the cell's own surface array.
    ///
    /// `None` when the cellstruct has no drawing BSP: `PView::DrawCells` refuses
    /// to enter its per-cell body at all in that case, so the room is simply
    /// never drawn (§3.11/§4). The cell is still loaded and still has statics.
    pub mesh: Option<Arc<TriMesh>>,
    /// §3.6: the cell's static objects, each a `Position` in the cell's block —
    /// the frame **verbatim**, composed with nothing. Not with
    /// [`Self::frame`]: a cell's placement frame and its statics' frames are
    /// siblings in one landblock-local space, and for a landscape BUILDING
    /// they are the same frame twice (§3.6.1), so composing them adds the
    /// building's placement a second time and throws a prop 218 m.
    pub statics: Vec<StaticInstance>,
    /// Every placed light the cell's Setup statics carry, flattened in record
    /// order — the insertion order `render/lighting.md` §3.2 sorts from.
    pub lights: Vec<BlockLight>,
    /// §3.4's cell portals with their hole polygons, transformed by the cell's
    /// placement into the cell's **block-local** space — what
    /// `world/portals.md` §5.6's visibility walk reads ([`crate::pview`],
    /// roadmap B.7), which relates each portal's block to the viewer's by one
    /// `get_block_offset`.
    ///
    /// Block space and not the cell's own frame, unlike the collision side's
    /// [`crate::envcoll::EnvPortal`]: the walk is over the whole visible set at
    /// once and every cell in it carries a different placement, so a per-cell
    /// frame would have to be re-applied at every step of the clip. The record
    /// reading is still the collision side's — `envcoll::cell_portals` — so
    /// there is one reader of §3.4 and not two.
    pub portals: Vec<crate::pview::PortalGeom>,
    /// **Item ST8 — the cell's PHYSICS face** (`world/objects.md` §3.8.0: ONE CELL record;
    /// `world/cells.md` §3.8.1 is BP1's same shape for the land block): its collision
    /// content — the cellstruct's physics polygons and trees, its portals, its stab list,
    /// `seen_outside`, `restriction_obj` — built off this record, and its statics as §3.9's
    /// targets read off [`Self::statics`]' ONE part arrays (`world/objects.md` §3.6,
    /// `collide::static_of`). The physics residency files it; nothing re-reads the record.
    pub physics: Arc<crate::envcoll::EnvCellCollision>,
}

impl LoadedCell {
    /// `CObjCell::seen_outside` (`world/portals.md` §4.2): can this interior
    /// cell see out?
    ///
    /// The cell manager reads it twice at the boundary — whether the landscape
    /// stays loaded, and whether the world takes the region's light or a flat
    /// dungeon minimum — and 61,702 retail cells set it, so a client that lights
    /// every interior the same way is wrong for those in one direction or for
    /// all the others in the other.
    pub fn seen_outside(&self) -> bool {
        self.cell.flags & ac_dat::envcell::FLAG_SEEN_OUTSIDE != 0
    }

    /// §3.5: the cell's potentially-visible set, expanded `block | low`.
    ///
    /// This is `stab_list` verbatim. It is not a visibility *answer*: retail
    /// walks it against the loaded-cell table and asks each candidate
    /// `point_in_cell` (§3.5), which is B.2's cell BSP.
    pub fn visible_cells(&self) -> impl Iterator<Item = DataId> + '_ {
        (0..self.cell.visible_cells.len()).filter_map(|i| self.cell.visible_cell_did(i))
    }
}

/// The loaded-cell table: **the one owner of "which cells are loaded"**.
///
/// It resolves records, caches the `Environment`s and the built room meshes, and
/// answers the stab list. It makes no draw or collision decision — both are
/// callers.
/// One CELL record as the table holds it (item PF8): the record and its
/// holders' links — `m_numLinks` less the cache's own one; 0 = released
/// (parked on the CELL free list, which `acre::scene::CellCache` keeps
/// with the flush table's order).
struct CellEntry {
    rec: Arc<LoadedCell>,
    links: u32,
    /// **Item ST8** — the physics residency holds the record (its visible table, or its BC2
    /// free list with the record's statics' shadows still filed): the second holder of the
    /// ONE record, beside the draw's links. [`CellManager::release_all`] (the draw's reset)
    /// leaves it; [`CellManager::destroy`] refuses a held record.
    physics: bool,
}

/// **The CELL and ENVIRONMENT `DBOCache`s** (`world/objects.md` §3.8.0, item
/// PF8) and the built room meshes: **the one owner of "which cells are loaded"**.
///
/// It resolves records, caches the `Environment`s and the built room meshes, and
/// answers the stab list. It makes no draw or collision decision — both are
/// callers.
///
/// **Lifetimes (PF8).** A CELL record is held by its holders' links —
/// [`Self::acquire`] / [`Self::release`]: the visible cell table (the indoor
/// visible set and the 3×3 core's building interiors, `crossing.md` §1.5) —
/// and, once released, sits on the CELL free list until that list destroys it
/// ([`Self::destroy`]). The free list itself, with §3.8.1's flush-table order,
/// is `acre::scene::CellCache`; this table answers the links. Before PF8
/// every cell ever loaded stayed for the life of the process. A cell's
/// `CEnvironment` is a link on the ENVIRONMENT cache (ideal 3 / max 15), taken
/// at load and released at the cell's destroy — `RecordCache` here. The room
/// mesh belongs to the cell record (§3.8: `DestroyMesh` runs in
/// `CEnvCell::Destroy`); two cells with the same cellstruct and surface list
/// share one built copy, dropped with the last cell that holds it.
pub struct CellManager {
    cells: HashMap<u32, CellEntry>,
    /// Environment DID → record, under §3.8.0's ENVIRONMENT sizes. 734,976
    /// EnvCells reference 3,168 cellstructs across 772 Environment records
    /// (§3.12), so this cache is the difference between one parse and thousands.
    envs: RecordCache<Environment>,
    /// (environment DID, cellstruct index, the cell's surface list) → room mesh.
    ///
    /// The surface list is part of the key and not an afterthought: two cells
    /// sharing a cellstruct and listing *different* surfaces draw the same room
    /// with different textures, which §4 names as the mechanism rather than a
    /// coincidence. Keyed on the list itself rather than a hash of it — a
    /// collision here would silently paint a room with another room's textures.
    meshes: HashMap<(u32, u16, Vec<u16>), Arc<TriMesh>>,
    /// Block word → `num_cells` from its LandBlockInfo (§3.1). `None` means the
    /// block has no LandBlockInfo, and therefore owns no EnvCells.
    block_cells: HashMap<u32, Option<u32>>,
    /// **Item PF8** — bumped on every insert and destroy: the population's
    /// signature for the readers that re-walk the table when it changes
    /// (the dynamics snapshot; item CR2 took the static-animating list off it —
    /// that follows [`Self::take_events`]). A count no longer is one, now that
    /// records leave.
    revision: u64,
    /// **Item HH13c** — counting only: cell RECORDS read from the DAT and room
    /// meshes BUILT (a first-seen cellstruct + surface list) since the start;
    /// a crossing line's split reads the deltas.
    pub records_read: u64,
    pub meshes_built: u64,
    /// **Item PF8** — counting only: cell records destroyed since the start.
    pub destroyed: u64,
    /// **Item CR2** — the record events since the last [`Self::take_events`]:
    /// a cell's statics are made when its record is built
    /// (`CEnvCell::init_static_objects`' first-load arm, `world/envcell.md`
    /// §3.6, `crossing.md` step 18) and destroyed with it (`CEnvCell::Destroy`
    /// → `leave_world` per static) — the effects registry follows these,
    /// never a walk of the table.
    events: Vec<CellEvent>,
}

/// **Item CR2** — one cell-record event (see `CellManager::events`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellEvent {
    /// The record was built (its statics exist from now).
    Built(u32),
    /// The record was destroyed (its statics went through `leave_world`).
    Destroyed(u32),
}

impl Default for CellManager {
    fn default() -> Self {
        CellManager {
            cells: HashMap::new(),
            envs: RecordCache::new(crate::dbocache::ENVIRONMENT),
            meshes: HashMap::new(),
            block_cells: HashMap::new(),
            revision: 0,
            records_read: 0,
            meshes_built: 0,
            destroyed: 0,
            events: Vec::new(),
        }
    }
}

impl CellManager {
    /// The resident-cell half of `SmartBox::set_mid_radius`'s "reset the cell
    /// manager" (`world/cells.md` §3.8): every holder's link let go — the
    /// records are RELEASED, not destroyed (`CellManager::Reset` demotes and
    /// flushes; §3.8.1's reprieve applies). Answers the ids whose links were
    /// dropped, for the caller to park through the CELL free list.
    pub fn release_all(&mut self) -> Vec<u32> {
        let mut out = Vec::new();
        for (id, e) in self.cells.iter_mut() {
            if e.links > 0 {
                e.links = 0;
                out.push(*id);
            }
            // Item ST8: the physics residency's hold is not the draw's to let go.
        }
        out
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// An already-loaded cell, or `None` — a lookup, no lifetime effect (the
    /// reader holds it, or is a census).
    pub fn get(&self, did: DataId) -> Option<&Arc<LoadedCell>> {
        self.cells.get(&did.raw()).map(|e| &e.rec)
    }

    /// Every cell in memory — held or parked (a parked `CEnvCell` keeps its
    /// statics, §3.8.1's reprieve) — in no particular order.
    pub fn loaded(&self) -> impl Iterator<Item = &Arc<LoadedCell>> {
        self.cells.values().map(|e| &e.rec)
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// The population's signature (item PF8): moves on every insert and destroy.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// How many links `did` carries (0 when parked or absent).
    pub fn links(&self, did: u32) -> u32 {
        self.cells.get(&did).map_or(0, |e| e.links)
    }

    /// Cells in memory with no holder — the free list's population as this
    /// table sees it.
    pub fn released_len(&self) -> usize {
        self.cells
            .values()
            .filter(|e| e.links == 0 && !e.physics)
            .count()
    }

    /// A holder's `DBObj::Get` (item PF8): the record — loaded if absent —
    /// with one more link. The holder owes a [`Self::release`]. (The free-list
    /// unlink of a parked record is the caller's `CellCache::unlink`.)
    pub fn acquire<C: CellSource, P: PortalSource>(
        &mut self,
        cell_src: &mut C,
        portal: &mut P,
        did: DataId,
        meshes: &mut MeshCache,
    ) -> Result<Arc<LoadedCell>, WorldError> {
        let rec = self.ensure(cell_src, portal, did, meshes)?;
        if let Some(e) = self.cells.get_mut(&did.raw()) {
            e.links += 1;
        }
        Ok(rec)
    }

    /// A holder's `DBObj::Release`: one link fewer. Answers the links left —
    /// 0 means the record is now the free list's to park (`FreeObject` →
    /// `FreelistAdd`, the caller's `CellCache`). A `did` not in memory or
    /// already at 0 answers 0 and changes nothing.
    pub fn release(&mut self, did: u32) -> u32 {
        match self.cells.get_mut(&did) {
            Some(e) if e.links > 0 => {
                e.links -= 1;
                e.links
            }
            _ => 0,
        }
    }

    /// `CEnvCell::Destroy` (item PF8): the record leaves the table — its
    /// statics with their GfxObj links (the parts' `Arc`s), its ENVIRONMENT
    /// link released to that cache's free list, and its room mesh dropped
    /// unless another cell still holds the same built copy. The free list's
    /// arm only: a record with links — or the physics residency's hold (item
    /// ST8) — is never destroyed (answers `false`).
    pub fn destroy(&mut self, did: u32) -> bool {
        let Some(e) = self.cells.get(&did) else {
            return false;
        };
        if e.links > 0 || e.physics {
            return false;
        }
        let e = self.cells.remove(&did).expect("present");
        let env = e.rec.env_did.raw();
        drop(e);
        self.envs.release(env);
        // §3.8: the mesh dies with the cell record; a shared copy with its
        // last holder.
        self.meshes.retain(|_, m| Arc::strong_count(m) > 1);
        self.revision += 1;
        self.destroyed += 1;
        self.events.push(CellEvent::Destroyed(did));
        true
    }

    /// **Item CR2** — the record events since the last call, oldest first.
    pub fn take_events(&mut self) -> Vec<CellEvent> {
        std::mem::take(&mut self.events)
    }

    /// `DBOCache::UseTime` for the ENVIRONMENT cache (§3.8.0): at most one
    /// record destroyed per call.
    pub fn envs_use_time(&mut self, now: f64) -> Option<u32> {
        self.envs.use_time(now)
    }

    /// `(cells in memory, cells released, environments in memory,
    /// environments parked, room meshes)` — the crossing line's census.
    pub fn census(&self) -> (usize, usize, usize, usize, usize) {
        (
            self.cells.len(),
            self.released_len(),
            self.envs.len(),
            self.envs.free_len(),
            self.meshes.len(),
        )
    }

    /// Load one EnvCell and everything it needs to draw: its Environment, the
    /// room mesh over the cell's own surface array, and its statics.
    ///
    /// Idempotent — a second call returns the cached cell without touching the
    /// containers.
    pub fn ensure<C: CellSource, P: PortalSource>(
        &mut self,
        cell_src: &mut C,
        portal: &mut P,
        did: DataId,
        meshes: &mut MeshCache,
    ) -> Result<Arc<LoadedCell>, WorldError> {
        if let Some(e) = self.cells.get(&did.raw()) {
            return Ok(e.rec.clone());
        }
        let sel = cell_selector(did);
        if !ac_dat::envcell::ENVCELL_SELECTOR.contains(&sel) {
            return Err(WorldError::NotAnEnvCell(did));
        }
        let block = did.raw() & 0xFFFF_0000;
        // §3.1: the block's LandBlockInfo enumerates its cells, and orphan
        // records past `num_cells` are never loaded.
        let owned = self.block_cell_count(cell_src, block)?;
        let index = u32::from(sel) - FIRST_ENVCELL;
        match owned {
            Some(n) if index < n => {}
            _ => return Err(WorldError::OrphanEnvCell(did)),
        }

        let bytes = cell_src.record(did)?.ok_or(WorldError::MissingDid(did))?;
        let cell = EnvCell::parse(&bytes).map_err(WorldError::Env)?;
        self.records_read += 1;

        // §3.7: the environment record, then a bare array index into it.
        let env_did = cell.environment_did();
        // The Environment record is in the PORTAL file, not the cell file:
        // `dat/dataid.md` §3.3 routes DB_TYPE 0x10 there, beside the GfxObjs and
        // Setups this cell's statics also come from. So an indoor cell needs both
        // containers — the record from one, its geometry from the other.
        // Item PF8: the cell's link on its ENVIRONMENT record
        // (`CEnvCell::UnPack` `Get`s type 0x10 — `crossing.md` §1.5 step 14),
        // released at the cell's destroy.
        let env = self
            .envs
            .acquire(env_did.raw(), || portal.environment(env_did))?
            .ok_or(WorldError::MissingDid(env_did))?;
        let cs = env
            .cellstruct(cell.cell_struct)
            .ok_or(WorldError::MissingCellStruct(env_did, cell.cell_struct))?;

        // §3.11 step 4: the cell's Position is the model transform, and it is
        // block-local exactly as a LandBlockInfo static's frame is — held
        // verbatim; the block's origin is never added (`camera.md` §3.13).
        let frame = cell.position;

        // §3.11/§4: no drawing BSP, no draw. Reproduce the skip; do not make the
        // draw tolerant.
        let mesh = if cs.drawing_bsp.is_none() {
            None
        } else {
            let key = (env_did.raw(), cell.cell_struct, cell.surfaces.clone());
            Some(match self.meshes.get(&key) {
                Some(m) => m.clone(),
                None => {
                    let surfaces: Vec<DataId> = (0..cell.surfaces.len())
                        .map(|i| cell.surface_did(i).expect("index < len"))
                        .collect();
                    let m = Arc::new(build_mesh_from(&cs.vertices, &cs.polygons, surfaces)?);
                    self.meshes.insert(key, m.clone());
                    self.meshes_built += 1;
                    m
                }
            })
        };

        // §3.6: the statics, at the frame verbatim, in the cell's own block.
        //
        // **This was a STATED DIVERGENCE and is not one any more.** §3.6 used
        // to say the frame *"is cell-local: it composes with the cell's own
        // placement frame (field 10), not with a block origin"* and tag it
        // DERIVED; B.1b measured that reading 0 of 30 on the §6 worked cell
        // and took the block-origin one anyway, filing the disagreement.
        // A·R91 then re-read it and **corrected the spec**: `add_obj_to_cell`
        // is `enter_cell` (which sets `m_Position.objcell_id` and nothing
        // else) plus a verbatim 0x40-byte `Frame::operator=`, `Frame::combine`
        // is not on the path at all, and `Position::get_offset` drops the cell
        // selector by comparing HIGH WORDS before any arithmetic. The client
        // did not move; the spec did.
        //
        // A·R99 then measured the same thing on a landscape BUILDING (§3.6.1),
        // where it matters most: a building's `building_frame` is
        // BIT-IDENTICAL to the placement frame of every cell its portals open
        // into (5,464/5,464), so `combine` double-counts a real placement
        // rather than a zero one. Over Holtburg's 405 building-cell statics
        // the split is **405 / 0 / 0** with the rejected readings' worst prop
        // 218.5 m out. Both `cargo xtask parity envcell-draw` and
        // `render-door` (through `building_scene::build`) re-score all three readings every run, so if the
        // answer ever moves the gate names which reading now wins instead of
        // going quietly green on the one it was written for.
        let mut statics = Vec::new();
        let mut lights = Vec::new();
        for s in cell.static_objects.iter().flatten() {
            let placement = StaticPlacement {
                did: s.id,
                // §3.6: `makeObject` divines Setup vs GfxObj from the DID range,
                // exactly as outdoors. A cell carries no building list.
                kind: if divine_type(s.id) == DB_TYPE_SETUP {
                    StaticKind::Setup
                } else {
                    StaticKind::GfxObj
                },
                cell: did.raw(),
                frame: s.frame,
            };
            // `objects.md` §3.6.1: a cell static poses at 0x65 (fallback 0) —
            // `CEnvCell::init_static_objects` → `makeObject` → `CreateSetup`.
            let inst = meshes.instantiate_static(portal, &placement, 1.0)?;
            lights.extend_from_slice(&inst.lights);
            statics.push(inst);
        }

        // §3.4 → `portals.md` §5.6: the holes, in the cell's block. The plane is
        // re-derived from the transformed corners by the SAME `make_plane`
        // rule the collision side uses (`envcoll::EnvPoly::from_verts`), so a
        // rotated cell cannot end up with a plane from one frame and corners
        // from another.
        let portals = crate::envcoll::cell_portals(&cell, cs)
            .into_iter()
            .map(|p| {
                let verts: Vec<[f32; 3]> = p
                    .poly
                    .as_ref()
                    .map(|q| {
                        q.verts
                            .iter()
                            .map(|v| {
                                let r = crate::assembly::rotate(frame.quat, *v);
                                [
                                    r[0] + frame.origin[0],
                                    r[1] + frame.origin[1],
                                    r[2] + frame.origin[2],
                                ]
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let plane = crate::envcoll::EnvPoly::from_verts(verts.clone());
                crate::pview::PortalGeom {
                    cell: did.raw(),
                    other_cell_id: p.other_cell_id,
                    other_portal_id: p.other_portal_id,
                    exact_match: p.exact_match,
                    side_negative: p.side_negative,
                    verts,
                    normal: plane.as_ref().map(|q| q.normal).unwrap_or([0.0; 3]),
                    d: plane.as_ref().map(|q| q.d).unwrap_or(0.0),
                }
            })
            .collect();

        // Item ST8 — the physics face, off this record: the cellstruct already in hand, and
        // the statics' collision read off their ONE part arrays (`objects.md` §3.6) — one
        // entry per static, `objects[i]` the record's `static_objects[i]` (a static whose
        // collision fails to resolve carries none; one with no physics part, cylsphere or
        // sphere is empty and collides with nothing).
        let mut physics = crate::envcoll::cell_collision(&cell, cs);
        physics.objects = statics
            .iter()
            .enumerate()
            .map(|(i, inst)| {
                crate::collide::static_of(portal, meshes, inst, i as u32).unwrap_or_else(|_| {
                    crate::collide::CollStatic {
                        did: inst.placement.did,
                        index: i as u32,
                        scale: inst.scale[0],
                        parts: Vec::new(),
                        shapes: Vec::new(),
                        cells: Vec::new(),
                        building: false,
                    }
                })
            })
            .collect();
        let loaded = Arc::new(LoadedCell {
            did,
            env_did,
            cell,
            frame,
            mesh,
            statics,
            lights,
            portals,
            physics: Arc::new(physics),
        });
        self.cells.insert(
            did.raw(),
            CellEntry {
                rec: loaded.clone(),
                links: 0,
                physics: false,
            },
        );
        self.revision += 1;
        self.events.push(CellEvent::Built(did.raw()));
        Ok(loaded)
    }

    /// **Item ST8 — the physics residency's `DBObj::Get` of a CELL record**: the ONE
    /// record (loaded if absent, [`Self::ensure`]), held by the physics side until
    /// [`Self::release_physics`]. `None` for an id that names no loadable cell
    /// ([`physics_found`]): `collision.md` §3.12(d) tracks an absent neighbour by id.
    pub fn hold_physics<C: CellSource, P: PortalSource>(
        &mut self,
        cell_src: &mut C,
        portal: &mut P,
        did: DataId,
        meshes: &mut MeshCache,
    ) -> Result<Option<Arc<LoadedCell>>, WorldError> {
        let Some(rec) = physics_found(self.ensure(cell_src, portal, did, meshes))? else {
            return Ok(None);
        };
        if let Some(e) = self.cells.get_mut(&did.raw()) {
            e.physics = true;
        }
        Ok(Some(rec))
    }

    /// **Item ST8** — the ONE record of `did` as the physics reads it, loaded if absent, no
    /// link (a tool's read): `None` for an id that names no loadable cell ([`physics_found`]).
    pub fn physics_of<C: CellSource, P: PortalSource>(
        &mut self,
        cell_src: &mut C,
        portal: &mut P,
        did: u32,
        meshes: &mut MeshCache,
    ) -> Result<Option<Arc<LoadedCell>>, WorldError> {
        physics_found(self.ensure(cell_src, portal, DataId::new(did), meshes))
    }

    /// **Item ST8** — the physics residency lets the record go (its BC2 free list's
    /// destroy): the hold dropped and, when no draw link is left, the record destroyed
    /// ([`Self::destroy`]). Answers whether it was.
    pub fn release_physics(&mut self, did: u32) -> bool {
        if let Some(e) = self.cells.get_mut(&did) {
            e.physics = false;
        }
        self.destroy(did)
    }

    /// **Item ST8** — `did` and the cells the physics wants beside it: the cell, then every
    /// id of its stab list (`envcell.md` §3.5) and every portal neighbour, sorted, each the
    /// ONE record of this store, loaded if absent (no link: the holder holds what it keeps).
    /// Ids that name no loadable cell are skipped; an empty answer when `did` itself names
    /// none. One level deep: the stab list is already the potentially-visible set.
    pub fn physics_set<C: CellSource, P: PortalSource>(
        &mut self,
        cell_src: &mut C,
        portal: &mut P,
        did: u32,
        meshes: &mut MeshCache,
    ) -> Result<Vec<Arc<LoadedCell>>, WorldError> {
        let Some(start) = physics_found(self.ensure(cell_src, portal, DataId::new(did), meshes))?
        else {
            return Ok(Vec::new());
        };
        let mut ids = physics_neighbours(&start);
        ids.retain(|id| *id != did);
        let mut out = vec![start];
        for id in ids {
            if let Some(c) = physics_found(self.ensure(cell_src, portal, DataId::new(id), meshes))?
            {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Load `did` **and every cell in its stab list** (§3.5) — the set retail
    /// has resident to draw the room you are standing in.
    ///
    /// One level deep, not transitive: the stab list is already the cell's whole
    /// potentially-visible set, so following the neighbours' lists as well would
    /// load the dungeon. A neighbour that fails to load is reported and skipped
    /// rather than failing the set — a cell you can see into being absent is a
    /// missing room, while the cell you are standing in being absent is not
    /// recoverable, and only the second is an error here.
    pub fn ensure_visible_set<C: CellSource, P: PortalSource>(
        &mut self,
        cell_src: &mut C,
        portal: &mut P,
        did: DataId,
        meshes: &mut MeshCache,
    ) -> Result<VisibleSet, WorldError> {
        // Item PF8: `add_visible_cell`'s `DBObj::Get` LINKS the record (the
        // table node's link, `objects.md` §3.8.1) — every cell of the set is
        // acquired here; the promote releases the ones it already held.
        let here = self.acquire(cell_src, portal, did, meshes)?;
        let mut out = VisibleSet {
            here: did,
            loaded: vec![did],
            failed: Vec::new(),
        };
        for n in here.visible_cells() {
            if n == did {
                continue;
            }
            match self.acquire(cell_src, portal, n, meshes) {
                Ok(_) => out.loaded.push(n),
                Err(e) => out.failed.push((n, e.to_string())),
            }
        }
        Ok(out)
    }

    /// §3.1: how many EnvCells a block owns, read once from its LandBlockInfo.
    /// `None` when the block has no LandBlockInfo — such a block owns none.
    fn block_cell_count<C: CellSource>(
        &mut self,
        cell_src: &mut C,
        block: u32,
    ) -> Result<Option<u32>, WorldError> {
        if let Some(&n) = self.block_cells.get(&block) {
            return Ok(n);
        }
        let lbi_did = DataId::new(block | LBI_SELECTOR);
        let n = match cell_src.record(lbi_did)? {
            Some(b) => Some(LandBlockInfo::parse(&b)?.num_cells),
            None => None,
        };
        self.block_cells.insert(block, n);
        Ok(n)
    }
}

/// **Item ST8** — the ids [`CellManager::physics_set`] reads beside a cell: its stab list
/// and every portal neighbour, sorted and deduped (the cell itself may be among them).
pub fn physics_neighbours(c: &LoadedCell) -> Vec<u32> {
    let mut ids = c.physics.stab_list.clone();
    for p in &c.physics.portals {
        if p.other_cell_id != 0xFFFF_FFFF {
            ids.push(p.other_cell_id);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// **Item ST8** — a CELL load as the physics reads it: an id that names no loadable cell
/// (not an EnvCell selector, past the block's `num_cells`, a record or the Environment or
/// the cellstruct absent) is `None`, not an error — `collision.md` §3.12(d) tracks an
/// absent neighbour by id and lets it contribute nothing. A record that fails to PARSE is
/// still an error.
pub fn physics_found(
    r: Result<Arc<LoadedCell>, WorldError>,
) -> Result<Option<Arc<LoadedCell>>, WorldError> {
    match r {
        Ok(c) => Ok(Some(c)),
        Err(
            WorldError::NotAnEnvCell(_)
            | WorldError::OrphanEnvCell(_)
            | WorldError::MissingDid(_)
            | WorldError::MissingCellStruct(..),
        ) => Ok(None),
        Err(e) => Err(e),
    }
}

/// What [`CellManager::ensure_visible_set`] loaded: the cell you are in, every
/// stab-list neighbour that resolved, and every one that did not with the reason.
///
/// The failures are carried rather than swallowed because "the room next door is
/// missing" and "the room next door is empty" look identical on screen.
#[derive(Debug, Clone)]
pub struct VisibleSet {
    pub here: DataId,
    pub loaded: Vec<DataId>,
    pub failed: Vec<(DataId, String)>,
}

//! The CPU-side world scene: the DAT handles a render needs, the per-frame
//! scene those handles produce, and the two loaders that build one — outdoors
//! from a landblock neighbourhood, indoors from an `EnvCell` and its visible set.
//!
//! # Why this is a library module and not part of the binary (roadmap B.1c)
//!
//! It used to live in `bin/acre.rs`. **A Rust binary exports nothing**, so
//! no xtask, no test and no parity row *could* call [`load_indoor_scene`] however
//! much it wanted to — which is why the indoor draw path had no offline gate at
//! all, and why B.3 could rewrite [`CpuScene`] with a full green offline tier
//! that touched none of the code it changed.
//!
//! The general shape, worth more than this module: **in this workspace
//! `crates/*/src/**` is gatable and `crates/acre/src/bin/*` is not, and that
//! boundary is invisible at the moment a lane chooses where to put a type.**
//! `ac-world`'s `LScape` got a parity row for free because it went into a crate;
//! the same reasoning pointed at the binary would have produced an ungatable
//! change with no signal.
//!
//! `render-indoor` was the row this move bought (deleted with every stored
//! self-render by ADR 0009 §13).
//!
//! # What deliberately did NOT come with it
//!
//! **Deciding the radius.** The loaders here take `radius: i32` and read no
//! environment. B.3's `load_radius()` read `$AC_LOAD_RADIUS`, and a
//! process-global reaching into a blessed reference is contended, invisible
//! state — and because `cargo test` runs tests as threads of one process, an env
//! var one test sets is visible to another. B.5 removed it: the radius is now
//! `Render.LandscapeDrawDistance` (`world/cells.md` §3.8) off
//! [`crate::display::RenderPreferences`], decided at the binary's one call site
//! and passed down. Both gates still pass an explicit number.

use ac_dat::clothing::ObjDesc;
use ac_dat::did::{divine_type, DB_TYPE_SETUP};
use ac_dat::texture::Palette;
use ac_dat::{Container, DatSource, RegionDesc};
use ac_render::appearance::{apply_obj_desc, PartAppearance};
use ac_render::statics::{
    build_dressed_objects_scene_held, build_statics_scene_shared, merge_scene, tag_object_cells,
    tag_scene_cell, tag_scene_player, CellClip, LightMode, SceneParams, StaticsScene,
};
use ac_render::terrain::{build_terrain_gpu, build_terrain_gpu_blocks, TerrainGpu};
use ac_render::texmerge::LandSurf;
use ac_render::texture::RgbaImage;
use ac_render::{lighting, material};
use ac_types::position::Position;
use ac_types::DataId;
use ac_world::block::{
    BlockLight, LoadedBlock, MeshCache, StaticInstance, StaticKind, StaticPlacement,
};
use ac_world::envcell::CellManager;
use ac_world::lscape::LScape;

pub use crate::datfiles::DatSlot;
use crate::datfiles::{DatFile, DatFiles, DatGuard, HighresGuard};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

/// `CLCache::LoadHighResDat`'s literal file name (`dat/dataid.md` §3.3).
pub const HIGHRES_DAT_FILE: &str = "client_highres.dat";
/// The high-res DAT's file identity — `(1 PORTAL_DATFILE, 0x69466948 "HiFi")`
/// (`dat/dataid.md` §3.1) — the id `IsDatFileLoaded` is asked about.
pub const HIGHRES_DAT_FILE_ID: u64 = (1 << 32) | 0x6946_6948;

/// DAT access for the RENDER path (separate handles from the collision loader
/// so neither borrows across the other).
/// **Item PD1 — one object's dressed bake** (`dat/clothing.md` §3.8): the ObjDesc it was made
/// for and each part's baked surfaces, by `(surface DID, part)` — `CopySurfaces`' clones with
/// the modified palette applied, whose pixels change only when `InitEnd` re-runs
/// `SetTextureAndPalette`.
#[derive(Default)]
pub struct DressedBake {
    /// The Setup and ObjDesc the bake was made under (a part index is the Setup's).
    pub setup: u32,
    pub desc: Option<ObjDesc>,
    pub surfaces: HashMap<(u32, usize), Arc<ac_render::material::Material>>,
}

pub struct Dats {
    // **Item HH12a (ADR 0010 stage 1).** These were `pub` and read directly at
    // 329 sites in 71 files. They are private now so that every DAT read and
    // every cache touch goes through the accessor surface below — which is
    // what HH12b needs, because ADR 0010's lock is held **per DAT read** and a
    // caller holding `&mut dats.portal` across a whole compose cannot be given
    // one. Nothing about WHAT is read changed here; this stage is plumbing.
    //
    // **Item HH12b (ADR 0010 stage 2).** The three containers now live in
    // `files` — the ONE thing a worker thread will share, each behind its own
    // lock (`crate::datfiles`). `cell` / `portal` / `highres` here are per-read
    // HANDLES on them (a `DatSlot` holds no lock between calls), so a body
    // handed one acquires per read whatever it does in between; the accessors
    // below hand out a GUARD for one statement. Every other field is the draw
    // thread's and is not locked (HH12c's worker stages its own).
    files: Arc<DatFiles>,
    cell: DatSlot,
    portal: DatSlot,
    region: RegionDesc,
    mesh_cache: MeshCache,
    /// **The one owner of "which indoor cells are loaded"** (`world/envcell.md`
    /// §3.5). B.2's collision half takes cells handed to it and does not own the
    /// table either, so there is exactly one.
    cells: CellManager,
    /// **The SURFACE `DBOCache`** (`world/objects.md` §3.8.0, item PF8): the
    /// surface RECORDS decoded so far, by DID — §3.8's shared record, applied
    /// at draw and never baked, so a landblock's statics fragment (HH3c) names
    /// the same decoded surface every other block's does. Held by every scene
    /// that names it (its `Arc`), parked when the last drops, destroyed by the
    /// type's free list (ideal 50 / max 200, 30 s). Before PF8 it was never
    /// evicted. **Item MM5:** the texture is a record of its own — the
    /// SURFACETEXTURE store below; the material links it.
    materials: crate::records::ArcCache<Arc<ac_render::material::Material>>,
    /// **Item MM5 — the SURFACETEXTURE `DBOCache`** (`world/memory.md` §3.2 S1,
    /// 100 / 400; §3.1 steps 2–3): one texture record (its CPU copy and its
    /// device copy) per SurfaceTexture DID, linked by every surface naming it
    /// (the `Arc`), parked when the last surface lets go. [DERIVED — declared]
    /// The RENDERSURFACE has no record of its own here: retail's keeps only a
    /// pixel-less header after the fill, which nothing on our path reads.
    textures: ac_render::material::TextureStore,
    /// **Item MM8 — `ImgTex::texture_table`** (`world/memory.md` §3.1 step 5): the combined
    /// textures, one per (palette DID, image DID), refcounted by their surfaces, no FIFO.
    combined: ac_render::material::CombinedTable,
    /// The landscape merge sources, the staging buffer and
    /// `ImgTex::fLandTextureScale` (`world/cells.md` §3.5.2–§3.5.3, items
    /// WL1/WL1b): the decoded base textures and alpha maps every per-code
    /// bake reads. Opened at the registered seed (`Render.LandscapeTextureDetail`
    /// 2, Medium → a 512² surface) and set from the player's preferences by
    /// [`Self::update_from_preferences`]; an offline gate that applies none
    /// bakes at the seed.
    land_surf: LandSurf,
    /// `CLCache::m_DatFiles[3]`, the high-resolution slot (`dat/dataid.md` §3.3):
    /// the controller always exists; a FILE is opened into it only by
    /// [`Self::load_high_res_dat`], on the server's DDD say-so — and this
    /// handle exists only from then (HH12b: the file itself is in `files`).
    highres: Option<DatSlot>,
    /// `Render.EnvironmentTextureDetail` as last applied — the other half of
    /// `Render::ShouldDropHighDetail` ([`Self::surface_level`]).
    environment_texture_detail: u32,
    /// `Render.BuildingDetailTextures` as last applied ([`Self::detail_window`]).
    building_detail_textures: bool,
    /// The CELL `DBOCache`'s free list (`world/objects.md` §3.8.0, item HH7b):
    /// the interior cells a crossing released, parked whole until evicted.
    cell_cache: CellCache,
    /// **Item HH13c — `objects.md` §3.8.0's record caches for the draw
    /// thread's per-frame readers** (`crate::records`): the PALETTE cache the
    /// tick's re-dress asks. A record a live object uses is a hash hit; the
    /// DAT is read once per record. **The SETUP cache lives on
    /// [`MeshCache`] since item CR3** (the grab's instantiate is its largest
    /// reader; `Dats::setup` / `Dats::link_setups` route there).
    palettes: crate::records::RecordCache<Palette>,
    /// **Item PD1** — every object's dressed bake, by gid ([`DressedBake`]).
    pub dressed: HashMap<u32, DressedBake>,
    /// **Item MM11** — each resident landscape composite's surface link in `s_Resources`
    /// (`world/memory.md` S9, `ac_render::resources`), by cell code: linked by the bake that
    /// made the code's composite, unlinked when no live land cell names it; a re-bake of the same
    /// code keeps it (the surface stays, its image is replaced). Its restore arm is handler 3.
    composite_links: BTreeMap<u32, ac_render::resources::ResourceLink>,
}

/// **Item HH13c — one indoor crossing's load, split** (`load_indoor_scene`):
/// the stab-list load (`ensure_visible_set`: cell records read from the DAT
/// and room meshes built — `crossing.md` §1.5 step 14's own bodies), the
/// expansion of the cells neither table held (`cell_scene` per cell: the
/// materials, the object parts' light selection, the draw items — and the
/// room burn only under the eager sabotage arm), the light gather + select,
/// and the census the `cell …` line prints.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct IndoorLoadStats {
    pub ms_stab: f64,
    pub records_read: u64,
    pub meshes_built: u64,
    pub ms_expand: f64,
    /// Inside `ms_expand`: the room burns (0 in production — deferred to the
    /// first draw; the eager arm's number otherwise) and their count.
    pub ms_burn: f64,
    pub burns: u64,
    pub ms_lights: f64,
    pub kept: usize,
    pub returned: usize,
    pub expanded: usize,
    pub rooms: usize,
    pub statics: usize,
    pub released: usize,
}

/// **Item HH13c's sabotage arm** (`parity crossing-frame` [k]): an indoor
/// crossing never rescues a parked cell from the CELL free list — every
/// revisit re-expands (the pre-HH7b shape). Production never sets it.
pub static PRE_HH13C_NO_RESCUE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// ---- item HH13d: the dynamics tick's incremental plan, one body -------------------

/// **Item HH13d's sabotage arm** (`parity crossing-frame` [l]): the player
/// family's regroup / re-dress / wield refuses the incremental plan and the
/// WHOLE list rebuilds — HH1c's leftover, the dungeon lurch. Production never
/// sets it.
pub static PRE_HH13D_FAMILY_REBUILDS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Why a dynamics tick rebuilt the WHOLE list (item HH13d names every arm on
/// the `dyn:` line; before it the line named the selected object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WholeReason {
    /// No prior build (the first tick, or the store was dropped).
    NoStore,
    /// HH1c: half the renderer's slots are dead — the compaction.
    Compaction { dead: usize, total: usize },
    /// The sabotage arm: a player-family change refused (the pre-HH13d shape).
    FamilyRefused { gid: u32, what: &'static str },
}

/// The tick's plan: the objects to remove and the entries to add, applied
/// one object at a time (HH1c/HH5), or the whole-list rebuild with its reason.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    Whole(WholeReason),
    Incremental {
        removed: Vec<u32>,
        added: Vec<DynEntry>,
        /// **HH13d:** the player or one of his attached children is among the
        /// replaced / added / removed — the caller refreshes the family's slot
        /// state (the player's object index, his children's, his Setup, the
        /// pose keys) after the add, exactly as the whole rebuild sets it.
        family_changed: bool,
    },
}

/// HH1d: the object a `build_dyn_scene_in` GROUPS this entry under — its cell
/// key, VIEWER-INDEPENDENT, exactly as the scene builder's `cell_of` computes
/// it: an outdoor cell is the landscape group (0), an interior cell is its own
/// group. A survivor whose group changes genuinely MOVED cells (its own
/// `objcell` changed): a re-registration and a re-selection of its lights
/// (`lighting.md` §3.6.1/§3.6.3 — per object, per its cell).
pub fn group_of(e: &DynEntry) -> u32 {
    if ac_types::position::is_outdoor_cell(e.objcell) {
        0
    } else {
        e.objcell
    }
}

/// **The one plan** (HH1c/HH1d/HH5, restated by item HH13d): can this tick be
/// applied INCREMENTALLY — objects only leaving and entering the resident
/// store, every changed survivor (re-dressed, re-scaled, re-attached, or
/// REGROUPED) REPLACED one object, **the player and his attached children
/// like every other survivor** — or must the whole list rebuild, and why.
///
/// `old` is the uploaded list, `snap` the tick's snapshot with the player
/// family's and the movers' poses HELD to the uploaded ones (the caller's,
/// so a frame-only change never reaches here), `group_of_old` the group each
/// uploaded object was built under, `me` the player's gid, `occupancy` the
/// renderer's `(dead slots, total slots)`.
///
/// No object is a whole-list reason (`objects.md` §3.8/§3.8.1: residency is
/// per object, a crossing is zero decode; `crossing.md` §1.8: retail's draw
/// walks the changed sets and rebuilds no list on a cell change;
/// `lighting.md` §3.6.1/§3.6.3: an object's lights are selected per object per
/// its cell). Before HH13d the player family returned `None` here — in a
/// dungeon his cell changes every few metres, so the WHOLE list (40+ rooms'
/// statics, the drudges, the props) rebuilt on the frame about once a second
/// (23 times in the recorded `acre-4fadf4e-20260922-230229.log`), each stretching
/// the frame to ~90 ms and the one physics step to 0.93–1.47 m: the lurch.
/// What still rebuilds whole: no store. HH1c's compaction arm is stated
/// here as the rule (a half-dead table) but production compacts the table IN
/// PLACE before it plans (`WorldGpu::compact_dynamics`, every object index
/// kept), so it never reaches this arm; a caller that cannot compact gets
/// the reason by name.
pub fn incremental_plan(
    old_entries: &[DynEntry],
    snap: &[DynEntry],
    group_of_old: &HashMap<u32, u32>,
    me: u32,
    occupancy: (usize, usize),
) -> Plan {
    if old_entries.is_empty() {
        return Plan::Whole(WholeReason::NoStore);
    }
    let (dead, total) = occupancy;
    if total > 0 && dead * 2 > total {
        return Plan::Whole(WholeReason::Compaction { dead, total });
    }
    let sabotage = PRE_HH13D_FAMILY_REBUILDS.load(std::sync::atomic::Ordering::Relaxed);
    let is_family =
        |gid: u32, attach: Option<Attach>| gid == me || attach.is_some_and(|a| a.parent == me);
    let old: HashMap<u32, &DynEntry> = old_entries.iter().map(|e| (e.gid, e)).collect();
    let new_gids: std::collections::HashSet<u32> = snap.iter().map(|e| e.gid).collect();
    let mut family_changed = false;
    let mut replaced: Vec<DynEntry> = Vec::new();
    for e in snap {
        if let Some(old_e) = old.get(&e.gid) {
            let regrouped = group_of_old.get(&e.gid).copied() != Some(group_of(e));
            let changed = *old_e != e || regrouped;
            if changed {
                if is_family(e.gid, e.attach) {
                    if sabotage {
                        return Plan::Whole(WholeReason::FamilyRefused {
                            gid: e.gid,
                            what: if regrouped { "regrouped" } else { "re-dressed" },
                        });
                    }
                    family_changed = true;
                }
                replaced.push(e.clone());
            }
        }
    }
    let mut removed: Vec<u32> = old_entries
        .iter()
        .filter(|e| !new_gids.contains(&e.gid))
        .map(|e| e.gid)
        .collect();
    let mut added: Vec<DynEntry> = snap
        .iter()
        .filter(|e| !old.contains_key(&e.gid))
        .cloned()
        .collect();
    removed.extend(replaced.iter().map(|e| e.gid));
    added.extend(replaced);
    if removed.is_empty() && added.is_empty() {
        return Plan::Incremental {
            removed,
            added,
            family_changed: false,
        };
    }
    // A player-family object entering or leaving (a wield / unwield): the
    // child is added beside its parent (`instantiate_added`) or removed like
    // any object; the family's slot state is refreshed by the caller.
    for gid in &removed {
        if let Some(e) = old.get(gid) {
            if is_family(*gid, e.attach) {
                if sabotage {
                    return Plan::Whole(WholeReason::FamilyRefused {
                        gid: *gid,
                        what: "removed",
                    });
                }
                family_changed = true;
            }
        }
    }
    for e in &added {
        if is_family(e.gid, e.attach) {
            if sabotage {
                return Plan::Whole(WholeReason::FamilyRefused {
                    gid: e.gid,
                    what: "added",
                });
            }
            family_changed = true;
        }
    }
    Plan::Incremental {
        removed,
        added,
        family_changed,
    }
}

/// **Item HH13c** — [`Dats::record_census`]: per cache `(in memory, parked,
/// hits, misses)` since the process started, and the resident dynamics'
/// distinct Setup links.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RecordCensus {
    pub setups: (usize, usize, u64, u64),
    pub palettes: (usize, usize, u64, u64),
    pub setup_links: usize,
    /// Item PF8 — `(in memory, parked, hits, misses, destroyed)` per type.
    pub gfxobjs: (usize, usize, u64, u64, u64),
    pub surfaces: (usize, usize, u64, u64, u64),
    /// Item PF8 — `(cells in memory, cells released, environments in memory,
    /// environments parked, room meshes)`, the CELL free list's length and the
    /// pieces it keeps (the pick geometries are the GFXOBJ records', item ST7).
    pub cells: (usize, usize, usize, usize, usize),
    pub cell_free: (usize, usize),
    /// Item MM4 — `(in memory, parked)` for DEGRADEINFO, ANIM, MTABLE, SCENE.
    pub more: [(usize, usize); 4],
}

/// **Item HH12a** — several `Dats` fields borrowed at once
/// ([`Dats::parts_mut`]), for the 28 statements that hold more than one across
/// a call.
///
/// This is deliberately the ONLY way to hold two fields together, so the set
/// HH12b has to restructure is `parts_mut`'s call sites and nothing else.
///
/// The fields are public and there are **no accessor methods here on purpose**:
/// a method would borrow the whole `DatsParts`, which is exactly the borrow
/// this type exists to avoid. `d.portal` and `d.cells` are two disjoint fields
/// of a local; `d.portal()` and `d.cells()` would be two borrows of `d`.
pub struct DatsParts<'a> {
    /// **HH12b:** per-read handles, not guards — `d.cell` / `d.portal` hold
    /// no lock between reads, so a block that passes them to a whole compose
    /// (`LScape::update_loadpoint`) acquires per read by construction.
    pub cell: &'a mut DatSlot,
    pub portal: &'a mut DatSlot,
    pub region: &'a RegionDesc,
    pub mesh_cache: &'a mut MeshCache,
    pub cells: &'a mut CellManager,
    pub land_surf: &'a mut LandSurf,
    pub cell_cache: &'a mut CellCache,
    pub highres: Option<&'a mut DatSlot>,
}

impl Dats {
    // ---- item HH12a: the accessor surface (ADR 0010 stage 1) ----------------
    //
    // One method per field, `_mut` where the caller needs to mutate. The census
    // that chose this set is `docs/audits/2026-09-22-item-hh12a-consumption-map.md`
    // §1: of 262 statements that touch a `Dats` field, **234 touch exactly one**
    // and convert to a single accessor; the other 28 hold two to four fields at
    // once across a call and take [`Dats::parts_mut`], which is the escape
    // hatch and is **HH12b's list** — those are the calls that must be
    // restructured before a per-read lock can exist, because each one holds its
    // borrows for a whole compose.

    /// The PORTAL DAT (161 sites) — every Setup, GfxObj, surface, animation,
    /// motion table, script and emitter record.
    ///
    /// **HH12b:** a GUARD, locked for exactly the caller's borrow — one read or
    /// one statement at every site. `&mut self` on purpose although the lock
    /// would allow `&self`: it keeps the borrow checker's rule that one `Dats`
    /// hands out ONE guard at a time on the draw thread, so no draw-side
    /// statement can hold two files and deadlock against the worker's order.
    pub fn portal(&mut self) -> DatGuard<'_> {
        self.files.portal()
    }

    /// The CELL DAT (34 sites) — landblocks and EnvCell records. A guard, as
    /// [`Dats::portal`].
    pub fn cell(&mut self) -> DatGuard<'_> {
        self.files.cell()
    }

    /// The region record (39 sites). Immutable after `open`, so this is the one
    /// accessor that is already `&self` — and the one field HH12b will not need
    /// interior mutability for.
    pub fn region(&self) -> &RegionDesc {
        &self.region
    }

    /// The loaded-cell table (52 sites).
    pub fn cells(&mut self) -> &mut CellManager {
        &mut self.cells
    }

    /// The built-mesh cache (20 sites).
    pub fn mesh_cache(&mut self) -> &mut MeshCache {
        &mut self.mesh_cache
    }

    /// The landscape merge sources and staging buffer (11 sites).
    pub fn land_surf(&mut self) -> &mut LandSurf {
        &mut self.land_surf
    }

    /// The CELL `DBOCache`'s free list (8 sites).
    pub fn cell_cache(&mut self) -> &mut CellCache {
        &mut self.cell_cache
    }

    /// The high-resolution DAT slot (3 sites) — `None` until the server's DDD
    /// say-so opens one. A guard, as [`Dats::portal`].
    pub fn highres(&mut self) -> Option<HighresGuard<'_>> {
        self.files.highres()
    }

    /// The shared containers themselves — what HH12c's worker will be handed.
    /// Nothing else on `Dats` crosses a thread.
    pub fn files(&self) -> &Arc<DatFiles> {
        &self.files
    }

    /// The loaded-cell table, SHARED — for a caller that holds `&Dats` and only
    /// reads (`CellManager::get`, and the parked-cell test). The `&mut` form
    /// above is what a DAT read needs today; these two exist because the
    /// callers genuinely do not mutate, and HH12b wants that distinction on the
    /// record (a shared read is one a lock need not serialise).
    pub fn cells_ref(&self) -> &CellManager {
        &self.cells
    }

    /// The CELL `DBOCache`'s free list, SHARED — see [`Dats::cells_ref`].
    pub fn cell_cache_ref(&self) -> &CellCache {
        &self.cell_cache
    }

    // ---- item HH13c: `objects.md` §3.8.0's record caches ----------------------

    /// A Setup record through the SETUP `DBOCache` (`crate::records`): a hash
    /// hit for a record in memory, ONE DAT read otherwise — `DBObj::Get` +
    /// `Release` inside the call. The draw thread's per-frame readers
    /// (`shadow_cells`, `register_dynamics`, a body's creation) take this,
    /// never `portal().setup(..)`.
    pub fn setup(&mut self, did: DataId) -> Option<Arc<ac_dat::setup::SetupModel>> {
        // Item CR3: the ONE SETUP store, on the mesh cache with the GFXOBJ one.
        self.mesh_cache.setup(&mut self.portal, did).ok().flatten()
    }

    /// A Palette record through the PALETTE `DBOCache` — the tick's re-dress
    /// (`dress_instance`) asks one per part change every 250 ms.
    pub fn palette(&mut self, did: DataId) -> Option<Arc<Palette>> {
        let files = &self.files;
        self.palettes
            .get(
                did.raw(),
                || -> Result<Option<Palette>, ac_dat::DatError> {
                    let mut p = files.portal();
                    let Some(e) = p.lookup(did)? else {
                        return Ok(None);
                    };
                    Ok(Palette::parse(&p.read(&e)?).ok())
                },
            )
            .ok()
            .flatten()
    }

    /// The resident dynamics' links on their Setups, brought to `wanted`
    /// (one per object): `CPartArray::CreateSetup`'s `Get` for every object
    /// that entered, its destructor's `Release` for every one that left —
    /// a linked record never reaches the free list (§3.8.0). Answers
    /// `(links gained, links dropped)`.
    pub fn link_setups(&mut self, wanted: impl IntoIterator<Item = u32>) -> (usize, usize) {
        self.mesh_cache.link_setups(&mut self.portal, wanted)
    }

    /// `DBOCache::UseTime` on EVERY record cache (§3.8.0 *The clock*:
    /// `DBCache::UseTime` runs `DBOCache::UseTime` on every type's cache):
    /// once per frame, after the clock latch and before the crossing — the
    /// SETUP and PALETTE caches (HH13c), and since item PF8 the CELL free
    /// list (its record destroyed with it), the ENVIRONMENT, GFXOBJ (the pick
    /// geometry with it) and SURFACE caches. One eviction per type per call.
    /// Answers how many records were destroyed.
    pub fn records_use_time(&mut self, now: f64) -> usize {
        let mut n = usize::from(self.mesh_cache.setups_use_time(now).is_some())
            + usize::from(self.palettes.use_time(now).is_some());
        if let Some(id) = self.cell_cache.use_time(now) {
            self.cells.destroy(id);
            n += 1;
        }
        n += usize::from(self.cells.envs_use_time(now).is_some());
        if self.mesh_cache.use_time(now).is_some() {
            n += 1;
        }
        n += usize::from(self.materials.use_time(now).is_some());
        n += usize::from(self.textures.use_time(now).is_some());
        n
    }

    /// Item MM8's census: `(combined pairs live, paletted surfaces in memory, made, shared)`.
    pub fn combined_census(&self) -> (usize, usize, u64, u64) {
        let paletted = self
            .materials
            .iter()
            .filter(|(_, m)| {
                matches!(
                    m.kind,
                    ac_render::material::MaterialKind::Textured {
                        palette_kept: true,
                        ..
                    }
                )
            })
            .count();
        (
            self.combined.live(),
            paletted,
            self.combined.made,
            self.combined.shared,
        )
    }

    /// `flush_cells`' first loop through the CELL free list (item PF8): every
    /// cell in `cell_flush_table` released on its record, the ones whose last
    /// link went parked in the table's walk order at this frame's stamp, the
    /// maximum arm's victims destroyed. See `CellCache::flush`.
    pub fn flush_cells(&mut self) -> FlushReport {
        let r = self.cell_cache.flush(&mut self.cells);
        for id in &r.destroyed {
            self.cells.destroy(*id);
        }
        r
    }

    /// A holder's `DBObj::Get` of a CELL record (item PF8): loaded if absent,
    /// unlinked from the free list if parked, one more link. The holder owes
    /// a `CellManager::release` (through a demote + flush).
    pub fn acquire_cell(
        &mut self,
        did: DataId,
    ) -> Result<Arc<ac_world::envcell::LoadedCell>, ac_world::WorldError> {
        let rec =
            self.cells
                .acquire(&mut self.cell, &mut self.portal, did, &mut self.mesh_cache)?;
        self.cell_cache.unlink(did.raw());
        Ok(rec)
    }

    /// A transient `DBObj::Get` + `Release` of a CELL record (`PreFetchCells`'
    /// shape, item PF8): a held record is untouched; a new or parked one ends
    /// parked at the young end with this frame's stamp.
    pub fn touch_cell(
        &mut self,
        did: DataId,
    ) -> Result<Arc<ac_world::envcell::LoadedCell>, ac_world::WorldError> {
        let rec = self.acquire_cell(did)?;
        if self.cells.release(did.raw()) == 0 {
            if let Some(v) = self.cell_cache.repark(did.raw()) {
                self.cells.destroy(v);
            }
        }
        Ok(rec)
    }

    /// `CellManager::Reset`'s release (`set_mid_radius`, item PF8): every
    /// holder's link on every cell record let go — the building fragments'
    /// and the visible set's — and the records demoted into `cell_flush_table`
    /// for the flush that follows. The visible set's pieces are the caller's
    /// to demote first (`demote_cells`).
    pub fn release_all_cells(&mut self) -> FlushReport {
        for id in self.cells.release_all() {
            self.cell_cache.demote(id, None);
        }
        // The demotes above released nothing themselves (the links are already
        // 0); the flush parks what is not held.
        self.flush_cells()
    }

    /// The record caches' census — the crossing line's and the gate's numbers.
    pub fn record_census(&self) -> RecordCensus {
        RecordCensus {
            setups: (
                self.mesh_cache.setup_cache().len(),
                self.mesh_cache.setup_cache().free_len(),
                self.mesh_cache.setup_cache().hits,
                self.mesh_cache.setup_cache().misses,
            ),
            palettes: (
                self.palettes.len(),
                self.palettes.free_len(),
                self.palettes.hits,
                self.palettes.misses,
            ),
            setup_links: self.mesh_cache.setup_links_len(),
            gfxobjs: self.mesh_cache.census(),
            surfaces: (
                self.materials.len(),
                self.materials.free_len(),
                self.materials.hits,
                self.materials.misses,
                self.materials.destroyed,
            ),
            cells: self.cells.census(),
            cell_free: (self.cell_cache.len(), self.cell_cache.pieces_len()),
            more: self.mesh_cache.record_stores_census(),
        }
    }

    /// The SETUP cache itself, for a gate's witness (parked order, links).
    pub fn setup_cache(&self) -> &crate::records::RecordCache<ac_dat::setup::SetupModel> {
        self.mesh_cache.setup_cache()
    }

    /// Several fields borrowed at once, for a call that holds them across a
    /// whole compose — `LScape::update_loadpoint` is 15 of the 28 and takes
    /// `(cell, portal, region, mesh_cache)` together.
    ///
    /// **HH12b:** ADR 0010's lock is held **per DAT read, never across a whole
    /// compose**, and this is where that is kept: the container fields handed
    /// out here are [`DatSlot`]s, which hold no lock between reads. The caches
    /// are the draw thread's plain `&mut`. No block that calls this holds a
    /// lock across more than one read, whatever it does with them.
    pub fn parts_mut(&mut self) -> DatsParts<'_> {
        DatsParts {
            cell: &mut self.cell,
            portal: &mut self.portal,
            region: &self.region,
            mesh_cache: &mut self.mesh_cache,
            cells: &mut self.cells,
            land_surf: &mut self.land_surf,
            cell_cache: &mut self.cell_cache,
            highres: self.highres.as_mut(),
        }
    }

    pub fn open(install: &Path) -> Result<Dats, String> {
        let mut portal = Container::open(&install.join("client_portal.dat"))
            .map_err(|e| format!("client_portal.dat: {e}"))?;
        let cell = Container::open(&install.join("client_cell_1.dat"))
            .map_err(|e| format!("client_cell_1.dat: {e}"))?;
        let entry = portal
            .lookup(DataId::new(0x1300_0000))
            .map_err(|e| e.to_string())?
            .ok_or("portal has no region record 0x13000000")?;
        let bytes = portal.read(&entry).map_err(|e| e.to_string())?;
        let region = RegionDesc::parse(&bytes).map_err(|e| format!("region: {e}"))?;
        let files = DatFiles::new(cell, portal);
        // Item MM11 — what a lost texture's RenderSurface is re-read from at its next draw
        // (`ImgTex::RestoreResource`, `dat/texture.md` §3.6.1 (j) item 5): the portal pool, one
        // lock per read.
        let source = Arc::clone(&files);
        ac_render::material::set_texture_source(Arc::new(move |did| {
            let mut portal = source.slot(DatFile::Portal);
            let mut highres = source.slot(DatFile::Highres);
            ac_render::texture::PortalPool {
                portal: &mut portal,
                highres: Some(&mut highres),
            }
            .read(did)
            .ok()
            .flatten()
        }));
        Ok(Dats {
            cell: files.slot(DatFile::Cell),
            portal: files.slot(DatFile::Portal),
            files,
            region,
            mesh_cache: MeshCache::new(),
            cells: CellManager::new(),
            materials: crate::records::ArcCache::new(crate::records::SURFACE),
            textures: ac_render::material::texture_store(),
            combined: ac_render::material::CombinedTable::default(),
            land_surf: LandSurf::new(
                crate::display::RenderPreferences::default().land_texture_scale(),
            ),
            highres: None,
            environment_texture_detail: crate::display::ENVIRONMENT_TEXTURE_DETAIL_DEFAULT,
            building_detail_textures: crate::display::BUILDING_DETAIL_TEXTURES_DEFAULT,
            cell_cache: CellCache::default(),
            palettes: crate::records::RecordCache::new(crate::records::PALETTE),
            dressed: HashMap::new(),
            composite_links: BTreeMap::new(),
        })
    }

    /// `Render::UpdateFromPreferences`' write of `ImgTex::fLandTextureScale`
    /// (`render/pipeline.md` §3.7.2, `world/cells.md` §3.5.3): the player's
    /// `Render.LandscapeTextureDetail` applied to the landscape bake — every
    /// registered value bakes (WL1b); a change flags the re-bake in place
    /// (`LandSurf::bake_gen`, read by [`compose_landscape`]).
    pub fn update_from_preferences(&mut self, prefs: &crate::display::RenderPreferences) {
        self.environment_texture_detail = prefs.environment_texture_detail;
        self.building_detail_textures = prefs.building_detail_textures;
        // `Render.MultiPassAlpha` — the live variable `DrawMesh` reads (item LG4).
        ac_render::material::set_multipass_alpha(prefs.multipass_alpha);
        // Item MM11 — `dat/texture.md` §3.6.1 (j): the environment preference stores the
        // clipmap / RGBA / indexed scales; no preference writes `fCurrentTextureScale`.
        ac_render::material::set_environment_scales(prefs.texture_prefs().env_scale);
        // `Render::ShouldDropHighDetail` (`world/cells.md` §3.5.9): the high-res
        // DAT's residency AND the environment preference.
        self.land_surf.set_level(
            self.is_dat_file_loaded(HIGHRES_DAT_FILE_ID),
            prefs.environment_texture_detail,
        );
        self.land_surf.set_scale(prefs.land_texture_scale());
    }

    /// Item OP3 — `Render::UpdateFromPreferences` steps 2 and 3 (`render/pipeline.md`
    /// §3.10.5.1(b)), **item MM11** (`dat/texture.md` §3.6.1 (j)): the only store to the four
    /// scales — a moved landscape preference writes `fLandTextureScale` alone, a moved
    /// environment preference its one value into the clipmap, RGBA and indexed scales. Nothing
    /// resident is rebuilt here (that is the flush's), and no texture's high-res level is
    /// re-picked (item 7: `ShouldDropHighDetail` is read at a load).
    pub fn apply_texture_detail(
        &mut self,
        prefs: &crate::display::RenderPreferences,
        landscape_moved: bool,
        environment_moved: bool,
    ) {
        if landscape_moved {
            self.land_surf.set_scale(prefs.land_texture_scale());
        }
        if environment_moved {
            self.environment_texture_detail = prefs.environment_texture_detail;
            ac_render::material::set_environment_scales(prefs.texture_prefs().env_scale);
            self.land_surf.set_level(
                self.is_dat_file_loaded(HIGHRES_DAT_FILE_ID),
                prefs.environment_texture_detail,
            );
        }
    }

    /// Item OP3 — step 7's `SmartBox::SetDetailTexturing(0, pref)`: the building and
    /// environment detail preference, read by every compose from here on.
    pub fn set_detail_texturing(&mut self, on: bool) {
        self.building_detail_textures = on;
    }

    /// **Item PF8 — the end-of-frame release scan** (`dbocache::ArcCache::
    /// park_released`): every GFXOBJ and SURFACE record whose last holder
    /// dropped during this frame is parked at the frame's latched time — the
    /// stamp retail's `FreelistAdd` writes for a release made in this pass.
    /// The maximum arm's victims are destroyed here (their pick geometry with
    /// them). Answers `(gfxobjs parked, surfaces parked)`.
    pub fn park_released(&mut self, now: f64) -> (usize, usize) {
        let (g, _) = self.mesh_cache.park_released(now);
        let (m, _) = self.materials.park_released(now);
        // Item MM5: a texture whose last surface went this frame parks with it.
        self.textures.park_released(now);
        (g, m)
    }

    /// `LandSurf::SelectTerrain`'s miss arm (`world/cells.md` §3.5.2):
    /// `TexMerge::MakeNewSurface` for one cell code word — the composited
    /// surface, baked from the region's tables and the portal's textures. The
    /// caller keys it on the code (the landscape's texture map, the device).
    ///
    /// **Item MM11** (`dat/texture.md` §3.6.1 (j)): a code with no composite surface links one
    /// (the `CSurface` before its texture); `CreateLScapeTexture` stores `FULL_RES` into
    /// `fCurrentTextureScale` before every bake — the flush's re-bake (`TexMerge::RestoreSurface`)
    /// goes through here too.
    pub fn bake_surface(&mut self, code: u32) -> Result<RgbaImage, String> {
        let linked = self.composite_links.contains_key(&code);
        if !linked {
            let link = ac_render::resources::ResourceLink::surface();
            link.set_restore(ac_render::resources::SurfaceRestore::TexMerge { code });
            self.composite_links.insert(code, link);
        }
        let mut pool = ac_render::texture::PortalPool {
            portal: &mut self.portal,
            highres: self.highres.as_mut(),
        };
        ac_render::material::set_texture_scale(0);
        // HH12b: the pool's handles lock per read — the bake never holds a
        // file across its merge.
        let baked = self
            .land_surf
            .make_new_surface_routed(&mut pool, &self.region, code)
            .map_err(|e| format!("terrain surface code 0x{code:08X}: {e}"));
        if baked.is_err() && !linked {
            self.composite_links.remove(&code);
        }
        baked
    }

    /// **Item MM11** — the flush's restore walk re-baked the resident composites: a new bake
    /// generation, answered for the scene's `textures_gen` (the device re-uploads them).
    pub fn composites_rebaked(&mut self) -> u64 {
        self.land_surf.rebaked();
        self.land_surf.bake_gen()
    }

    /// **Item MM11** — the composite surfaces whose code no live land cell names any more are
    /// destroyed: each unlinked from `s_Resources` (`UnlinkResource` moves the last entry into
    /// its slot), in ascending code.
    pub fn retain_composite_links(&mut self, keep: impl Fn(u32) -> bool) {
        let gone: Vec<u32> = self
            .composite_links
            .keys()
            .copied()
            .filter(|&c| !keep(c))
            .collect();
        for c in gone {
            self.composite_links.remove(&c);
        }
    }

    /// **Item PD1** — every object's dressed bake, by gid. The dynamics rebuild keeps an
    /// object's bake across a replace while its ObjDesc is unchanged, re-bakes on a change and
    /// drops the bake of an object that left ([`Self::retain_dressed`]).
    pub fn retain_dressed(&mut self, live: impl Fn(u32) -> bool) {
        self.dressed.retain(|g, _| live(*g));
    }

    /// One shared surface record for `did` — decoded on first use, then the
    /// same `Arc` for every caller (the plain world-statics path; a dressed
    /// part's override goes through `material::load_material_with` and is
    /// never cached here).
    pub fn material(
        &mut self,
        did: DataId,
    ) -> Result<Arc<ac_render::material::Material>, ac_render::material::MaterialError> {
        // Item PF8: `DBObj::Get` of a SURFACE — a hash hit for a record in
        // memory (held or parked), one decode otherwise; the caller's `Arc` is
        // its link.
        let level = self.surface_level();
        let mut pool = ac_render::texture::PortalPool {
            portal: &mut self.portal,
            highres: self.highres.as_mut(),
        };
        let textures = &mut self.textures;
        let combined = &mut self.combined;
        let m = self.materials.get_or_load(did.raw(), || {
            material::load_material_stored(
                &mut pool,
                level,
                did,
                material::SurfaceOverride::default(),
                Some(textures),
                Some(combined),
            )
            .map(|m| {
                // Item CN1 (tooling): an instrument — one line per
                // LUMINOUS surface, on the store's decode (the miss arm: once per
                // record in memory, never per frame). A surface that prints no
                // line here carries `luminosity = 0` (`material.md` §3.1).
                if m.luminosity != 0.0 {
                    println!(
                        "surface {:#010x}: luminosity {} (word {:#010x})",
                        did.raw(),
                        m.luminosity,
                        m.luminosity.to_bits()
                    );
                }
                Some(Arc::new(m))
            })
        })?;
        Ok(m.cloned().expect("a decoded surface is Some"))
    }

    /// The portal POOL (`dat/dataid.md` §3.3): the portal and the high-res slot.
    pub fn portal_pool(&mut self) -> ac_render::texture::PortalPool<'_, DatSlot> {
        ac_render::texture::PortalPool {
            portal: &mut self.portal,
            highres: self.highres.as_mut(),
        }
    }

    /// `Render::ShouldDropHighDetail` (`ui/prefs.md`, `dat/texture.md` §3.6): the
    /// high level is kept only when `IsDatFileLoaded(0x1_69466948)` AND
    /// `Render.EnvironmentTextureDetail == 0`.
    pub fn surface_level(&self) -> ac_render::texture::SurfaceLevel {
        if self.is_dat_file_loaded(HIGHRES_DAT_FILE_ID) && self.environment_texture_detail == 0 {
            ac_render::texture::SurfaceLevel::HighDetail
        } else {
            ac_render::texture::SurfaceLevel::Standard
        }
    }

    /// `CLCache::IsDatFileLoaded(id)` (`dat/dataid.md` §3.3): the file registered
    /// under `id` — its own header's `GetDatFileID` — by `LoadHighResDat`.
    pub fn is_dat_file_loaded(&self, id: u64) -> bool {
        self.files.highres_file_id() == Some(id)
    }

    /// `CLCache::LoadHighResDat` (`dat/dataid.md` §3.3): the literal
    /// `client_highres.dat` in the DAT directory; not there → nothing at all; an
    /// open that fails → nothing registered. Then the level rule is re-applied to
    /// the landscape sources; a surface already decoded keeps its level. Answers
    /// whether a file was opened into the slot.
    pub fn load_high_res_dat(&mut self, dat_dir: &Path) -> bool {
        let path = dat_dir.join(HIGHRES_DAT_FILE);
        if !path.is_file() {
            return false;
        }
        match Container::open(&path) {
            Ok(c) => {
                self.files.open_highres(c);
                self.highres = Some(self.files.slot(DatFile::Highres));
                self.land_surf.set_level(
                    self.is_dat_file_loaded(HIGHRES_DAT_FILE_ID),
                    self.environment_texture_detail,
                );
                true
            }
            Err(_) => false,
        }
    }

    /// `LScape::SetDetailTexturing(0, pref, pref, 0)` → `GenerateDetailSurface(i)`
    /// (`render/material.md` §3.7(a)–(c)): the detail surface for region terrain-tex
    /// POSITION `i` (1 building, 2 environment) exists when the preference is on and
    /// that position's `detail_tex` names a SurfaceTexture `DBObj::Get` finds.
    pub fn detail_window(&mut self, position: usize) -> bool {
        if !self.building_detail_textures {
            return false;
        }
        let Some(t) = self.region.land_surf.terrain_tex.get(position) else {
            return false;
        };
        let did = t.tex.detail_tex;
        if did.raw() == 0 {
            return false;
        }
        matches!(self.portal_pool().read(did),
            Ok(Some(b)) if ac_dat::texture::SurfaceTexture::parse(&b).is_ok())
    }
}

/// ONE resident landblock's composed landscape piece (item HH3c —
/// `world/cells.md` §3.8 step 4 applied to the composed scene): its terrain
/// expansion and its own statics (the LandBlockInfo objects and the scenery
/// `scenery.md` generated for it), built once when the block is fetched or
/// regenerated and kept across every seam the block survives.
///
/// The statics fragment is a function of the block alone: every landscape
/// object is [`LightMode::OutdoorObject`] (`render/lighting.md` §3.6.1 —
/// `useSunlight == 1`, no per-mesh light selection, nothing of the frame's
/// light list reaches it), so nothing about the viewer or the seam can change
/// it. `source` is the [`LoadedBlock::load_id`] it was composed from: a block
/// the table regenerated (a slot whose LOD band changed and gained statics) is
/// a new load, and the piece is recomposed for it; a block shifted in place or
/// relabelled keeps its load and its piece. (The piece holds no `Arc` to the
/// block: `LScape::update_loadpoint` relabels a band in place through
/// `Arc::make_mut`, and a second holder would turn that into a copy.)
pub struct LandPiece {
    /// Fresh per compose — a device diffs its uploaded pieces on it.
    pub id: u64,
    pub source: u64,
    /// **Item BC1** — the [`LoadedBlock::lattice`] the terrain's vertex POSITIONS are
    /// from. A direction-only `generate` (`cells.md` §3.8.1(a)) moves it and nothing
    /// else: the piece keeps its id, its positions are rewritten in place and the
    /// device rewrites the slot's positions (`WorldGpu::sync_landscape`).
    pub lattice: u64,
    /// The block's `LoadedBlock::registration` its statics were filed under:
    /// a grab's re-registration (`cells.md` §3.10(i)) re-files them.
    pub registration: u64,
    /// **Item HH10** — the id the STATICS scene was composed under. A
    /// direction-only regenerate (`cells.md` §3.8.1(a)'s arm 2, which
    /// *"allocates nothing and frees nothing"*) moves `source` and rebuilds
    /// the terrain half only; the statics keep this id, so the device keeps
    /// their upload. It moves when the statics themselves do — a fetch,
    /// `notify_change_size`, `init_static_objs`, a shadow re-file — which is
    /// exactly when `registration` moves.
    pub statics_id: u64,
    /// [`build_terrain_gpu`] over the block: one row, block-local.
    pub terrain: TerrainGpu,
    /// [`build_statics_scene_shared`] over the block's statics.
    pub statics: StaticsScene,
}
/// **Item HH8 — what the last landscape compose actually did**, so a crossing
/// can be read against `world/cells.md` §3.8.1's closed census (A·R192) instead
/// of guessed at. Counts only; the cost of each class is the probe's to time.
#[derive(Debug, Default, Clone, Copy)]
pub struct ComposeStats {
    /// Pieces carried through untouched — §3.8.1's early-out and
    /// direction-only arms together, which for retail is 444 + 28 of 529.
    pub kept: usize,
    /// **Item BC1** — of [`Self::kept`], the direction-only arm: the piece kept, its
    /// positions rewritten in place (retail: 28 of 529 at radius 11).
    pub lattice_rewritten: usize,
    /// Pieces rebuilt — retail's arm 3, which is 57 of 529 at radius 11.
    pub composed: usize,
    /// Of [`Self::composed`], the ones that are newly resident (retail: 23).
    /// The rest are survivors whose LOD band moved.
    pub composed_new: usize,
    /// Of [`Self::composed`], the ones that carried at least one static — the
    /// half of a piece §3.8.1 says a shift never rebuilds, because retail
    /// destroys a block's statics only through `notify_change_size` (3 blocks).
    pub composed_with_statics: usize,
    /// Terrain surfaces baked this compose (`MakeNewSurface`). §3.8.1(c): a
    /// block that changes LOD hits a REGION-wide cache keyed by the code word,
    /// so in steady state a crossing bakes little or nothing.
    pub surfaces_baked: usize,
    /// Surfaces already in hand and reused.
    pub surfaces_kept: usize,
    /// Surfaces dropped because no resident piece names them any more.
    pub surfaces_dropped: usize,
    /// Milliseconds in the per-piece loop, and in the bake loop.
    pub ms_pieces: f64,
    /// **Item HH10** — of `ms_pieces`, the part spent on blocks that carry
    /// statics (the statics scene build: mesh instantiation + materials).
    pub ms_pieces_statics: f64,
    /// **Item HH10** — pieces whose terrain was rebuilt while their statics
    /// scene was carried (a direction-only or LOD regenerate that left the
    /// block's objects alone), and the time those terrain rebuilds took.
    pub terrain_only: usize,
    pub ms_terrain_only: f64,
    pub ms_bake: f64,
    /// **Item HH10** — the light gather + selection (`interior_cell_lights`
    /// over the full-detail blocks' buildings, `select_static_lights`), ms.
    pub ms_lights: f64,
    /// **Item HH10** — `load_building_interiors_cached` (the doorway walk's
    /// per-block fragments, cached by block), ms.
    pub ms_buildings: f64,
    /// **Item HH11's STEP 1** — what `ms_buildings` was spent ON. The building
    /// cache keeps a surviving block's built fragment and composes only a new
    /// one, BUT `load_building_interiors_cached` clears the whole cache when
    /// the block's static-light COUNT changes (*"retail keys the room burn on
    /// the static-light count: a change re-burns every block"*), and a seam
    /// that changes the full-detail set usually changes that count. These
    /// three say which happened, and they were computed and read by nothing
    /// until HH11 measured this phase.
    pub buildings_kept: usize,
    pub buildings_composed: usize,
    pub buildings_cache_cleared: bool,
}

/// Everything CPU-side for the resident landscape.
///
/// **Was one block; is now the ring** (roadmap B.3 / board defect 35). The
/// residency table is `ac_world::lscape::LScape` — `portals.md` §4's `LScape`,
/// the thing `CellManager` holds at +0x00 — and the GPU-side fields below are
/// the merged upload built from every block it holds. `block_word` is the load
/// point, kept here so the seam test is a field compare and not a map lookup.
///
/// Every field is `pub` ahead of B.1c's move into `acre`'s lib: this type
/// is binary-local today, which is *why* nothing gates it, and an xtask row
/// reaching it after the move needs the fields reachable. Public now so the
/// move is a lift rather than a lift plus an API change.
pub struct CpuScene {
    pub lscape: LScape,
    pub block_word: u32,
    /// **Item BC1** — the residency surface's cell-static registration
    /// (`envcell.md` §3.6), set by the App before each compose: what an OUTDOOR
    /// frame's building interiors are tagged with (`world/objects.md` §3.8.2(b)).
    pub cell_regs: crate::residency::CellRegistration,
    /// **Item EM4** — the block events this build's `update_loadpoint` produced
    /// (`crossing.md` §1.4 step 10 / §1.5 step 15: `init_static_objs` on the blocks
    /// that entered the core, `notify_change_size` on the ones that left — the SAME
    /// body at login's first load as at a crossing). Taken by the App when it adopts
    /// the scene ([`CpuScene::take_block_statics`]) into the one static-event queue.
    pub block_statics: BlockStatics,
    /// **The LANDSCAPE half, per block** (HH3c): every resident block's
    /// terrain expansion and its own statics/scenery, keyed by block word —
    /// `world/cells.md` §3.8 step 4's table, composed. A seam keeps the
    /// surviving blocks' pieces, drops the released, composes the new and the
    /// regenerated ([`CpuScene::recompose_landscape`]); the building
    /// interiors behind the full-detail blocks' doorways are the per-block
    /// fragments of [`Self::building_cache`] (HH3b). It is a function of the
    /// load point alone, and `cells.md` §3.8 step 3 is why it is kept apart
    /// from [`Self::cells_scene`]: a cell crossing whose load point does not
    /// move loads nothing, so this half — and its GPU upload — survives the
    /// crossing untouched. [`Self::gpu_mesh`] and [`Self::statics_scene`] are
    /// the merged views a batch path or a gate reads.
    pub pieces: BTreeMap<u32, LandPiece>,
    /// **The CELLS half, per cell** (HH7): every resident interior cell's room
    /// and props (`envcell.md` §3.11), expanded ONCE and tagged with its cell.
    /// Empty outdoors. A crossing keeps the piece of every cell both positions
    /// want (`world/objects.md` §3.8.1: `grab_visible_cells` rescues it from
    /// `cell_flush_table` — no reload, no mesh, no material binding), expands
    /// only a newly wanted cell and drops the rest. [`Self::cells_scene`] is
    /// the merged view.
    pub cell_pieces: BTreeMap<u32, CellPiece>,
    /// The visible set's order — the cell, then its stab list (`envcell.md`
    /// §3.5) — which is the merged view's order.
    pub cell_order: Vec<u32>,
    /// Which static-light list [`IndoorFrame::lights`] is: moved when a
    /// crossing hands back a different list, kept when it hands back the same.
    pub lights_gen: u64,
    /// Which landscape half this is: bumped by every writer of the landscape
    /// half and by nothing else, so a device can tell "same landscape, new
    /// cells" from "new landscape" and skip the re-upload of 289 blocks the
    /// first case does not need. See [`next_landscape_gen`].
    pub landscape_gen: u64,
    /// The composited terrain surfaces the resident pieces name, keyed by cell
    /// CODE word (`world/cells.md` §3.5.2's cache; item WL1) — the device
    /// uploads one texture per key.
    pub textures: HashMap<u32, Arc<RgbaImage>>,
    /// The `LandSurf::bake_gen` the surfaces were baked under (§3.5.3's
    /// re-bake in place on a preference change, WL1b): the device re-uploads
    /// every surface when it moves.
    pub textures_gen: u64,
    /// **Item HH8**: what the last `compose_landscape` did, for the probe and
    /// the cost guard. Purely a record; nothing reads it to decide anything.
    pub last_compose: ComposeStats,
    /// **Item HH13c** — what the last `load_indoor_scene` spent, split
    /// (`IndoorLoadStats`): the crossing line's and the dungeon gate's numbers.
    pub last_indoor_load: IndoorLoadStats,
    /// `Some` exactly when this scene is an INDOOR one — [`IndoorFrame`] is
    /// what the object pass needs and the landscape has no equivalent of.
    pub indoor: Option<IndoorFrame>,
    /// `world/portals.md` §4.3 (i): the doorways of every building standing in
    /// the frame's full-detail blocks, and the rooms behind them (the geometry
    /// is the per-block fragments of [`Self::building_cache`], tagged per
    /// cell), so the per-frame walk (`crate::buildings::building_clip`)
    /// decides which of them a viewer standing outside can actually see. Empty
    /// for a scene with no buildings, which is most blocks.
    pub buildings: crate::buildings::BuildingScene,
    /// HH3b: the per-block building fragments (interiors + room burns +
    /// doorways), carried across a seam so a surviving block is not re-composed.
    /// A function of the load point and the static-light count, like
    /// [`Self::buildings`]; empty for a scene with no buildings.
    pub building_cache: crate::buildings::BuildingCache,
    /// **Item HL1b — the placed OBJECTS' own registered lights**
    /// (`render/lighting.md` §3.1: `CPartArray::InitLights` clones a CSetup's
    /// `LIGHTINFO`s and *registers them with the object's cell*, and the cell
    /// contributes them to the world lists while visible). A portal, a lamp, a
    /// wielded torch — anything whose Setup carries a light — lands here, and
    /// the next scene load folds it into the §3.2 selection beside the cells'
    /// own statics.
    ///
    /// It is carried ACROSS a load rather than gathered inside one because
    /// §3.6.1 fixes the cadence and it is not the object's: *"the world lists
    /// it reads are rebuilt by the CROSSING, not by the object"* —
    /// `CellManager::ChangePosition` zeroes the two counters and `flush_cells`
    /// refills them. A scene load is our `ChangePosition`, so a light that
    /// arrives with a new object joins the list at the next crossing, exactly
    /// as retail's does. The writer is the dynamics rebuild
    /// (`play::world`), which is the only body that knows what is placed.
    pub object_lights: Vec<BlockLight>,
    /// **Item TP1b — the DYNAMIC half of the same registration**
    /// (`render/lighting.md` §3.4.2(b)): `CPartArray::InitLights` copies the
    /// owning `CPhysicsObj`'s `PhysicsState` **bit 0 = `STATIC_PS`** into
    /// `LIGHTOBJ+0x44`, `add_static_to_global_lights` offers the entries whose
    /// bit is SET and `add_dynamic_to_global_lights` tests *"the exact
    /// complement"* — **bit 0 is the static/dynamic discriminator and nothing
    /// else**. So a placed object that is lit (`LIGHTING_ON_PS`) and NOT
    /// `STATIC_PS` — a town portal is `0x0c0c`: lit, not static — belongs on
    /// the DYNAMIC list, which is the list §3.6.5's
    /// `minimize_envcell_lighting` arms for a cell's own room mesh (*"it adds
    /// no static lights — indoors the statics are in the cell's burned
    /// vertices, and the hardware slots carry only the dynamic ones"*).
    /// Until TP1b every placed object's light went on the STATIC list
    /// (item HL1b) whatever its state, so a portal's light could only reach a
    /// room through the burn — and the burn is scoped by §3.4.2(c) to the
    /// entered cell's PVS. Its pink never reached the alcove.
    pub object_dyn_lights: Vec<BlockLight>,
    /// For an INDOOR scene: `CObjCell::seen_outside` on the cell the character
    /// stands in (`portals.md` §4.2). `true` for every outdoor scene, because
    /// outdoors is the case §4.2's `outdoor || cell->seen_outside` arm is named
    /// after. It is what picks the world ambient — the region's, or a sealed
    /// interior's flat `DUNGEON_LIGHT_MINIMUM`.
    pub seen_outside: bool,
}

/// What an indoor frame keeps beyond its drawable geometry: which cells it
/// draws, and the light list those cells placed.
///
/// Both exist for `world/envcell.md` §3.11's **third** pass. Passes 1 and 2
/// draw the cell itself; pass 3 sets `Render::PortalList` and calls the
/// device's slot 0x64 `DrawObjCellForDummies` — "the objects-in-the-room pass",
/// per cell, over the objects standing in it. So the objects a frame draws are
/// a function of the cells it draws, and nothing else: no distance from the
/// eye, no radius.
#[derive(Debug, Clone, Default)]
pub struct IndoorFrame {
    /// Every cell the frame MAY draw — every cell the visible-set walk
    /// resolved (`envcell.md` §3.5's stab list). It is the population, not the
    /// draw list: since B.7 `portals.md` §5.6's `PView` walk narrows it per
    /// frame ([`crate::scene::portal_clip`]), and §5.8 is why they are
    /// different things — the stab list is a hard bound the walk cannot
    /// exceed, and the walk decides which of it actually reaches the screen.
    /// An object is admitted on THIS set, so it is drawn exactly when retail
    /// would have had the chance to draw it.
    ///
    /// **It is resolved per SCENE, and B.8 made that stop meaning "once".**
    /// B.6 wrote that the set is fixed for the whole stay indoors because
    /// `rebuild_block_if_crossed` returned early indoors; `App::change_position`
    /// now rebuilds the scene whenever the `objcell_id` changes
    /// (`portals.md` §4.1 step 3), so walking into another cell re-resolves the
    /// visible set and the room and its objects arrive together — which is what
    /// B.6 said whoever wired the cell→cell hand-off would get.
    ///
    pub cells: BTreeSet<u32>,
    /// `render/lighting.md` §3.2's world static-light list for this frame,
    /// nearest-first from the eye and capped at `max_static_lights` — the same
    /// list the room meshes burned against, and the one §3.6.3 walks per object
    /// mesh to fill the eight hardware slots.
    pub lights: Vec<BlockLight>,
}

/// One resident interior cell's expansion (HH7) — the unit a crossing keeps,
/// expands or drops. `id` is fresh per expansion (the device diffs its upload
/// on it). `burn_gen` is the light list the room was burned under at expansion:
/// `render/lighting.md` §3.4's FIRST draw burns against the list then in force,
/// and the device skips that burn when the list has not moved since. `lights_gen`
/// is the list the props' hardware lights were last selected from (§3.6.3).
#[derive(Clone)]
pub struct CellPiece {
    pub id: u64,
    pub scene: StaticsScene,
    pub burn_gen: u64,
    pub lights_gen: u64,
}

/// `world/objects.md` §3.8.0's CELL cache (DB type 0x03): the free list's ideal
/// size and its maximum (A·R155, both builds).
pub const CELL_FREELIST_IDEAL: usize = crate::records::CELL.ideal;
pub const CELL_FREELIST_MAX: usize = crate::records::CELL.max;
/// §3.8.0: `DBOCache::UseTime`'s dwell, an `.rdata` double.
pub const FREELIST_DWELL_S: f64 = crate::records::DWELL_S;
/// `world/objects.md` §3.8.1 *The order one flush parks its cells* (A·R156):
/// `cell_flush_table`'s bucket count — the constructor's request 128, lowered
/// onto the prime table — fixed for the life of the process (it never grows).
pub const CELL_FLUSH_TABLE_BUCKETS: u32 = 191;

/// **The CELL `DBOCache`'s free list** (`world/objects.md` §3.8.0 and §3.8.1's
/// *A released cell's reprieve*, A·R155 — item HH7b). A cell a crossing releases
/// is parked WHOLE — its expansion, its built statics, its room burn — because
/// `FreeObject` → `FreelistAdd` unloads nothing for a `CEnvCell` (its unload hook
/// is `mov al,1 / ret`). Oldest release first. A cell wanted again leaves the list
/// with everything it had (`GetIfInMemory` → `FreelistRemove`); a later release
/// restamps it at the young end. Destroyed at once past [`CELL_FREELIST_MAX`];
/// otherwise one per frame, the oldest, once the list holds more than
/// [`CELL_FREELIST_IDEAL`] and that cell was released more than
/// [`FREELIST_DWELL_S`] ago ([`Self::use_time`]).
///
/// It also holds `CEnvCell::cell_flush_table` (§3.8.1, A·R156), the only road
/// onto the list: a crossing [`Self::demote`]s the cells it leaves, the promote
/// [`Self::rescue`]s the ones still wanted, and [`Self::flush`] parks the rest in
/// the table's walk order, all at one stamp. A cell demoted and not yet flushed
/// waits in the table for the next flush — its stamp, the same walk.
///
/// **Item PF8 — the record and its links.** The RECORD (`CellManager`'s
/// `LoadedCell`) is held by links (`CellManager::acquire` / `release`); this
/// list holds the ids of the records whose links are all gone, and the PIECE
/// (the cell's expansion on the device) of every cell not in the visible set
/// — parked or still held by a building fragment. Both the indoor visible set
/// and the 3×3 core's building interiors demote here: the interiors with no
/// piece (`crossing.md` §1.5 step 10, `release_visible`). A destroy by this
/// list (`use_time`, the maximum arm) hands the id back for `CellManager::
/// destroy`, and drops the piece — `WorldGpu::sync_cells` then releases the
/// upload.
#[derive(Default)]
pub struct CellCache {
    /// `Timer::cur_time` as this frame latched it: a release carries it.
    now: f64,
    fifo: std::collections::VecDeque<ParkedCell>,
    /// The pieces of the cells not in the visible set, by cell id.
    pieces: HashMap<u32, CellPiece>,
    /// `cell_flush_table`: [`CELL_FLUSH_TABLE_BUCKETS`] chains (allocated at the
    /// first demote), bucket `id mod 191`, each front first. A cell demoted by
    /// two holders in one crossing (the indoor set and a fragment) is one node
    /// whose flush releases both links.
    flush_table: Vec<Vec<FlushNode>>,
    /// Cells handed back by [`Self::take`] and destroyed, since the start.
    pub returned: u64,
    pub destroyed: u64,
}

struct ParkedCell {
    id: u32,
    stamp: f64,
}

struct FlushNode {
    id: u32,
    piece: Option<CellPiece>,
    /// Links this node's flush releases (one per demote of this id).
    demotes: u32,
}

/// What one [`CellCache::flush`] did: cells parked (released to 0 links) and
/// the cells the maximum arm destroyed as it parked them.
#[derive(Default, Debug)]
pub struct FlushReport {
    pub walked: usize,
    pub parked: usize,
    pub destroyed: Vec<u32>,
}

impl CellCache {
    /// `DBOCache::UseTime` for the CELL cache — once per frame, after the clock
    /// latch and before the crossing runs (§3.8.0 *The clock*): if the list
    /// holds more than the ideal and its OLDEST was released strictly more than
    /// 30.0 s ago, that one is destroyed. At most one per call. Answers the cell
    /// destroyed — the caller destroys its record (`CellManager::destroy`).
    pub fn use_time(&mut self, now: f64) -> Option<u32> {
        self.now = now;
        let due = self.fifo.len() > CELL_FREELIST_IDEAL
            && self
                .fifo
                .front()
                .is_some_and(|p| p.stamp + FREELIST_DWELL_S < now);
        if !due {
            return None;
        }
        let p = self.fifo.pop_front()?;
        self.pieces.remove(&p.id);
        self.destroyed += 1;
        Some(p.id)
    }

    /// A demote into `cell_flush_table` (§3.8.1): the cell goes on the FRONT of
    /// bucket `id mod 191`; a cell the chain already holds is not inserted again
    /// — its node counts one more link to release, and takes a piece it lacks.
    /// `piece` is the cell's expansion (the indoor visible set's demote) or
    /// `None` (a building interior's, `release_visible`).
    pub fn demote(&mut self, id: u32, piece: Option<CellPiece>) {
        if self.flush_table.is_empty() {
            self.flush_table
                .resize_with(CELL_FLUSH_TABLE_BUCKETS as usize, Vec::new);
        }
        let chain = &mut self.flush_table[(id % CELL_FLUSH_TABLE_BUCKETS) as usize];
        if let Some(n) = chain.iter_mut().find(|n| n.id == id) {
            n.demotes += 1;
            if n.piece.is_none() {
                n.piece = piece;
            }
            return;
        }
        chain.insert(
            0,
            FlushNode {
                id,
                piece,
                demotes: 1,
            },
        );
    }

    /// `add_visible_cell`'s rescue (§3.8.1 (b)): a still-wanted cell unlinked
    /// from `cell_flush_table` and handed back; the others keep their order.
    /// `Some(piece)` when the cell was in the table (the piece is `None` for a
    /// building interior's node); `None` when it was not.
    pub fn rescue(&mut self, id: u32) -> Option<Option<CellPiece>> {
        let chain = self
            .flush_table
            .get_mut((id % CELL_FLUSH_TABLE_BUCKETS) as usize)?;
        let i = chain.iter().position(|n| n.id == id)?;
        let n = chain.remove(i);
        // The rescued node's other demotes (a fragment's) still owe their
        // release at the next flush: put them back without the piece.
        if n.demotes > 1 {
            chain.insert(
                i.min(chain.len()),
                FlushNode {
                    id,
                    piece: None,
                    demotes: n.demotes - 1,
                },
            );
        }
        Some(n.piece)
    }

    /// `flush_cells`' first loop (§3.8.1 *The order one flush parks its
    /// cells*): walk buckets 0 → 190, each chain front to back, and release
    /// every cell still there — `DBObj::Release` on the record (one per demote
    /// of that id); a record whose last link went is parked on the free list
    /// at this frame's stamp — so ascending `id mod 191`, the later-demoted
    /// first within a bucket. Past the maximum the flush eats its own first
    /// cells (§3.8.0). A record another holder still links (a building
    /// fragment's cell the player walked out of) keeps its piece here and is
    /// not parked. The destroyed records are the caller's to drop from the
    /// `CellManager`.
    pub fn flush(&mut self, cells: &mut ac_world::envcell::CellManager) -> FlushReport {
        let mut out = FlushReport::default();
        for b in 0..self.flush_table.len() {
            for n in std::mem::take(&mut self.flush_table[b]) {
                out.walked += 1;
                if let Some(p) = n.piece {
                    self.pieces.insert(n.id, p);
                }
                let mut left = cells.links(n.id);
                for _ in 0..n.demotes {
                    left = cells.release(n.id);
                }
                if left == 0 && !self.fifo.iter().any(|p| p.id == n.id) {
                    out.parked += 1;
                    if let Some(v) = self.park_id(n.id) {
                        out.destroyed.push(v);
                    }
                }
            }
        }
        out
    }

    /// `FreelistAdd`: stamp with the frame's time, link at the young end, and
    /// past the maximum destroy the oldest now — no clock test on that arm.
    /// Answers the cell the maximum arm destroyed (its piece dropped).
    fn park_id(&mut self, id: u32) -> Option<u32> {
        self.fifo.push_back(ParkedCell {
            id,
            stamp: self.now,
        });
        if self.fifo.len() > CELL_FREELIST_MAX {
            let p = self.fifo.pop_front()?;
            self.pieces.remove(&p.id);
            self.destroyed += 1;
            return Some(p.id);
        }
        None
    }

    /// A transient `Get` + `Release` on a record with no other link
    /// (`PreFetchCells`' shape): re-parked at the young end with this frame's
    /// stamp (§3.8.0 *Re-promotion*: "a second release restamps the record
    /// and puts it at the young end again"). Answers the maximum arm's victim.
    pub fn repark(&mut self, id: u32) -> Option<u32> {
        self.unlink(id);
        self.park_id(id)
    }

    /// `FreelistRemove` (`GetIfInMemory` on a parked record): unlinked from the
    /// free list — a no-op when it is not on it. The piece stays here until
    /// [`Self::take`].
    pub fn unlink(&mut self, id: u32) -> bool {
        if let Some(i) = self.fifo.iter().position(|p| p.id == id) {
            self.fifo.remove(i);
            true
        } else {
            false
        }
    }

    /// The parked cells, oldest first (a gate's witness — item HH13c).
    pub fn parked_ids(&self) -> Vec<u32> {
        self.fifo.iter().map(|p| p.id).collect()
    }

    /// `GetIfInMemory` on a cell not in the visible set: its piece handed back
    /// with everything it had — nothing reloaded, re-unpacked or rebuilt — and
    /// the cell unlinked from the free list if it was parked.
    pub fn take(&mut self, id: u32) -> Option<CellPiece> {
        let p = self.pieces.remove(&id)?;
        self.unlink(id);
        self.returned += 1;
        Some(p)
    }

    /// A record the CELL free list destroyed elsewhere — drop its piece.
    pub fn drop_piece(&mut self, id: u32) -> bool {
        self.unlink(id);
        self.pieces.remove(&id).is_some()
    }

    /// Whether the piece `piece` is kept here as cell `cell` (parked, or held
    /// by another link), or demoted and awaiting the next flush (still held,
    /// `cell_flush_table`).
    pub fn holds(&self, cell: u32, piece: u64) -> bool {
        self.pieces.get(&cell).is_some_and(|p| p.id == piece)
            || self
                .flush_table
                .iter()
                .flatten()
                .any(|n| n.id == cell && n.piece.as_ref().is_some_and(|p| p.id == piece))
    }

    /// Parked records (on the free list).
    pub fn len(&self) -> usize {
        self.fifo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.fifo.is_empty()
    }

    /// Pieces kept for cells not in the visible set (parked or held).
    pub fn pieces_len(&self) -> usize {
        self.pieces.len()
    }

    /// The parked cells, oldest first: `(cell, release stamp)`.
    pub fn parked(&self) -> Vec<(u32, f64)> {
        self.fifo.iter().map(|p| (p.id, p.stamp)).collect()
    }
}

#[cfg(test)]
mod cell_cache_tests {
    //! `world/objects.md` §3.8.0's model row T3, transcribed: the CELL cache's
    //! reprieve at ideal 20 / max 144 / 30.0 s.
    use super::*;

    fn piece(id: u64) -> CellPiece {
        CellPiece {
            id,
            scene: StaticsScene::default(),
            burn_gen: 0,
            lights_gen: 0,
        }
    }

    fn park(c: &mut CellCache, n: u32) {
        for i in 0..n {
            c.pieces.insert(0x0007_0100 + i, piece(u64::from(i)));
            c.park_id(0x0007_0100 + i);
        }
    }

    #[test]
    fn twenty_parked_cells_survive_600_s() {
        let mut c = CellCache::default();
        c.use_time(0.0);
        park(&mut c, 20);
        for s in 1..=600 {
            assert_eq!(c.use_time(f64::from(s)), None);
        }
        assert_eq!(c.len(), 20);
    }

    #[test]
    fn a_21st_takes_the_oldest_on_the_first_tick_past_its_stamp_and_nothing_more() {
        let mut c = CellCache::default();
        c.use_time(0.0);
        park(&mut c, 21);
        assert_eq!(c.use_time(30.0), None, "strict: stamp + 30.0 < cur_time");
        assert_eq!(c.use_time(30.001), Some(0x0007_0100));
        for t in 0..600 {
            assert_eq!(c.use_time(31.0 + f64::from(t)), None);
        }
        assert_eq!(c.len(), 20);
    }

    #[test]
    fn past_the_maximum_the_oldest_goes_at_once_then_one_per_tick_down_to_twenty() {
        let mut c = CellCache::default();
        c.use_time(0.0);
        park(&mut c, 145);
        assert_eq!(c.len(), 144);
        assert!(!c.holds(0x0007_0100, 0), "the oldest destroyed at once");
        assert_eq!(c.destroyed, 1);
        let (mut ticks, mut t) = (0, 30.5);
        while c.use_time(t).is_some() {
            ticks += 1;
            t += 1.0 / 60.0;
        }
        assert_eq!((c.len(), ticks), (20, 124));
    }

    #[test]
    fn eviction_is_release_order_and_a_re_release_moves_to_the_young_end() {
        let mut c = CellCache::default();
        c.use_time(0.0);
        park(&mut c, 21);
        c.use_time(10.0);
        let p = c.take(0x0007_0100).expect("parked");
        assert_eq!(p.id, 0, "a re-promotion hands back the same piece");
        c.pieces.insert(0x0007_0100, p);
        c.park_id(0x0007_0100);
        assert_eq!(c.use_time(30.5), Some(0x0007_0101));
        assert_eq!(c.use_time(31.0), None, "twenty left");
        assert!(c.holds(0x0007_0100, 0));
    }

    /// §3.8.1 *The order one flush parks its cells*, the worked example (row
    /// O7): old cell 0xA9B40122 with the visible list 0120/0121/0123/0124/01E1,
    /// the new cell 0121 wanting only 0120.
    #[test]
    fn one_flush_parks_in_the_flush_tables_walk_order_at_one_stamp() {
        let mut c = CellCache::default();
        let mut cells = ac_world::envcell::CellManager::new();
        c.use_time(7.0);
        // `release_cells`: the departing cell, then its visible list in order.
        let departing = [
            0xA9B4_0122,
            0xA9B4_0120,
            0xA9B4_0121,
            0xA9B4_0123,
            0xA9B4_0124,
            0xA9B4_01E1,
        ];
        for (i, id) in (0u64..).zip(departing) {
            c.demote(id, Some(piece(i)));
        }
        // The promote rescues what 0121 wants: itself and 0120.
        assert_eq!(
            c.rescue(0xA9B4_0121).map(|p| p.map(|p| p.id)),
            Some(Some(2))
        );
        assert_eq!(
            c.rescue(0xA9B4_0120).map(|p| p.map(|p| p.id)),
            Some(Some(1))
        );
        assert_eq!(c.flush(&mut cells).parked, 4);
        assert_eq!(
            c.parked(),
            vec![
                (0xA9B4_0123, 7.0),
                (0xA9B4_0124, 7.0),
                (0xA9B4_01E1, 7.0),
                (0xA9B4_0122, 7.0),
            ]
        );
    }

    /// §3.8.1: a cell demoted and not flushed waits in the table, still held,
    /// and the next flush parks it at that flush's stamp in the same walk.
    #[test]
    fn a_cell_demoted_between_flushes_takes_the_next_flushs_stamp_and_walk() {
        let mut c = CellCache::default();
        let mut cells = ac_world::envcell::CellManager::new();
        c.use_time(1.0);
        c.demote(0xA9B4_0122, Some(piece(1)));
        assert!(c.holds(0xA9B4_0122, 1), "held in cell_flush_table");
        assert!(c.parked().is_empty());
        c.use_time(9.0);
        c.demote(0xA9B4_0123, Some(piece(2)));
        assert_eq!(c.flush(&mut cells).parked, 2);
        assert_eq!(c.parked(), vec![(0xA9B4_0123, 9.0), (0xA9B4_0122, 9.0)]);
        assert_eq!(
            c.flush(&mut cells).walked,
            0,
            "the table is empty after a flush"
        );
    }
}

impl CpuScene {
    /// **Item EM4** — the block events this scene's build produced, emptied: the App
    /// pushes them into its static-event queue once, where it adopts the scene.
    pub fn take_block_statics(&mut self) -> BlockStatics {
        std::mem::take(&mut self.block_statics)
    }

    /// **Item TC1** — `cells.md` §3.5.2.1 after LAND_BLOCK's free list destroyed a parked
    /// block: every composite no live land cell (resident or parked) names goes now.
    /// Answers how many.
    pub fn sweep_composites(&mut self) -> usize {
        let mut named = self.lscape.parked_codes();
        for p in self.pieces.values() {
            for b in &p.terrain.batches {
                named.insert(b.code);
            }
        }
        let before = self.textures.len();
        self.textures.retain(|c, _| named.contains(c));
        before - self.textures.len()
    }

    /// Statics across every resident block, for a count or a walk.
    pub fn statics(&self) -> impl Iterator<Item = &StaticInstance> {
        self.lscape.loaded().flat_map(|(_, b)| b.statics.iter())
    }

    /// The full-detail blocks' building fragments, in the order HH3b's loader
    /// walks them (`full_detail_blocks`: residency order) — the second half of
    /// the landscape list.
    pub fn building_fragments(
        &self,
    ) -> impl Iterator<Item = (u32, &crate::buildings::BuildingBlock)> {
        let load = self.block_word;
        self.lscape
            .loaded()
            .map(|(b, _)| b)
            .filter(move |b| ac_world::lscape::block_detail_of(load, *b).is_full())
            .filter_map(|b| self.building_cache.blocks.get(&b).map(|f| (b, f)))
    }

    /// The landscape half's statics as ONE merged scene, in the batch order a
    /// fresh compose lays it out: every block's fragment in block-word order,
    /// then the full-detail blocks' building fragments. For a gate or a batch
    /// upload; production's `WorldGpu` takes the pieces one by one.
    pub fn statics_scene(&self) -> StaticsScene {
        let mut out = StaticsScene::default();
        for p in self.pieces.values() {
            merge_scene(&mut out, p.statics.clone());
        }
        for (_, f) in self.building_fragments() {
            merge_scene(&mut out, f.scene.clone());
        }
        out
    }

    /// The resident terrain as ONE merged upload
    /// ([`build_terrain_gpu_blocks`] over the pieces' blocks in block-word
    /// order) — the batch path a gate or a probe takes.
    pub fn gpu_mesh(&self) -> TerrainGpu {
        let meshes: Vec<(&ac_world::terrain::TerrainMesh, u32)> = self
            .pieces
            .keys()
            .filter_map(|b| self.lscape.get(*b))
            .map(|b| (&b.terrain, b.did.raw()))
            .collect();
        build_terrain_gpu_blocks(&meshes)
    }

    /// How many terrain vertices the resident pieces hold.
    pub fn terrain_vertex_count(&self) -> usize {
        self.pieces.values().map(|p| p.terrain.vertices.len()).sum()
    }

    /// Every draw item of both halves, in draw order — the landscape half's
    /// lists (per block, then the building fragments), then the cells half's.
    pub fn draw_items(&self) -> impl Iterator<Item = &ac_render::statics::DrawItem> {
        fn lists(s: &StaticsScene) -> impl Iterator<Item = &ac_render::statics::DrawItem> {
            s.opaque.iter().chain(&s.clip).chain(&s.alpha)
        }
        self.pieces
            .values()
            .flat_map(|p| lists(&p.statics))
            .chain(self.building_fragments().flat_map(|(_, f)| lists(&f.scene)))
            .chain(
                self.cell_order
                    .iter()
                    .filter_map(|c| self.cell_pieces.get(c))
                    .flat_map(|p| lists(&p.scene)),
            )
    }

    /// The cells half as ONE merged scene, in the visible set's order — the
    /// layout a whole-set expansion produced. For a gate, a probe or a batch
    /// upload; production's `WorldGpu` takes the pieces one by one (HH7).
    pub fn cells_scene(&self) -> StaticsScene {
        let mut out = StaticsScene::default();
        for c in &self.cell_order {
            if let Some(p) = self.cell_pieces.get(c) {
                merge_scene(&mut out, p.scene.clone());
            }
        }
        out
    }

    /// How many meshes both halves carry (per fragment; a mesh two blocks
    /// share counts twice here and uploads once).
    pub fn mesh_count(&self) -> usize {
        self.pieces
            .values()
            .map(|p| p.statics.meshes.len())
            .sum::<usize>()
            + self
                .building_fragments()
                .map(|(_, f)| f.scene.meshes.len())
                .sum::<usize>()
            + self
                .cell_pieces
                .values()
                .map(|p| p.scene.meshes.len())
                .sum::<usize>()
    }

    /// Both halves as ONE list, landscape first then cells — the list the
    /// device draws in that order. For a gate that uploads a scene by hand;
    /// production goes through `WorldGpu`, which keeps the halves apart so a
    /// crossing re-uploads only the cells.
    pub fn merged_statics(&self) -> StaticsScene {
        let mut out = self.statics_scene();
        merge_scene(&mut out, self.cells_scene());
        out
    }

    /// `cells.md` §3.8 step 4 applied to the composed landscape, after
    /// `LScape::update_loadpoint` moved the table (item HH3c): every block
    /// still resident from the same [`LoadedBlock`] keeps its piece; a block
    /// that fell off loses it; a fetched or regenerated block is composed now.
    /// Textures, the static-light list and the building fragments (HH3b's
    /// cache) follow the same rule, and the generation moves so the device
    /// diffs its upload against the pieces.
    /// `SmartBox::set_mid_radius` (`world/cells.md` §3.8) — the path
    /// `Render::UpdateFromPreferences` takes when `Render.LandscapeDrawDistance`
    /// CHANGES (only once past the first frame): reset the cell manager first —
    /// the landscape table released with its composed half, the resident
    /// interior cells dropped — then `LScape::SetMidRadius(r)` on the now-null
    /// table. Answers whether the manager had been blocking: retail re-enters
    /// the player's position at once in that case; otherwise the next
    /// `ChangePosition` does, and `update_loadpoint` on a null table builds it
    /// whole (`App::rebuild_block_if_crossed`'s null-table arm). A radius
    /// `SetMidRadius` refuses is an error, the table left released.
    pub fn set_mid_radius(&mut self, dats: &mut Dats, radius: i32) -> Result<bool, String> {
        let was_blocking = self.lscape.blocking_for_cells();
        self.lscape.release_all();
        self.pieces.clear();
        self.textures.clear();
        self.buildings = crate::buildings::BuildingScene::default();
        self.building_cache = crate::buildings::BuildingCache::default();
        self.landscape_gen = next_landscape_gen();
        // Item PF8: `CellManager::Reset` — the visible set demoted with its
        // pieces, every other link let go, and one flush parks them all
        // (§3.8.1's reprieve; nothing is destroyed but past the maximum).
        demote_cells(dats, self);
        dats.release_all_cells();
        if !self.lscape.set_mid_radius(radius) {
            return Err(format!(
                "LScape::SetMidRadius refused {radius} (world/cells.md §3.8: r >= 1 on a null table)"
            ));
        }
        Ok(was_blocking)
    }

    /// The scene a world has BEFORE its first `ChangePosition` (`ui/frontend.md`
    /// §3.2.2, item PS3): `SmartBox` reset, the landscape table null at the
    /// region's radius, nothing composed. It is what the gameplay frames between
    /// the swap and the player's own `ObjectCreate` draw over — an opaque clear
    /// and the HUD — and what `App::object_create_arm` hands the loaders as
    /// `prior` so the first load is the same body a crossing runs.
    pub fn unloaded(draw_distance: i32) -> CpuScene {
        CpuScene {
            cell_regs: Default::default(),
            block_statics: BlockStatics::default(),
            last_compose: ComposeStats::default(),
            last_indoor_load: IndoorLoadStats::default(),
            lscape: region_lscape(draw_distance),
            block_word: 0,
            pieces: BTreeMap::new(),
            cell_pieces: BTreeMap::new(),
            cell_order: Vec::new(),
            object_lights: Vec::new(),
            object_dyn_lights: Vec::new(),
            lights_gen: 0,
            landscape_gen: next_landscape_gen(),
            textures: HashMap::new(),
            textures_gen: 0,
            indoor: None,
            seen_outside: true,
            buildings: crate::buildings::BuildingScene::default(),
            building_cache: crate::buildings::BuildingCache::default(),
        }
    }

    /// Item OP3: every landscape piece and building composed afresh — nothing carried —
    /// so each statics scene takes the routing preferences (`MultiPassAlpha`, the detail
    /// windows) as they stand now. See `client/docs/04-DERIVED.md` (OP3).
    pub fn recompose_all_statics(&mut self, dats: &mut Dats, eye: &Position) -> Result<(), String> {
        self.pieces.clear();
        self.buildings = crate::buildings::BuildingScene::default();
        // Item PF8: the fragments dropped here release their cells' links —
        // demoted into `cell_flush_table`; the recompose's flush parks them.
        for f in std::mem::take(&mut self.building_cache)
            .blocks
            .into_values()
        {
            crate::buildings::demote_fragment_cells(dats, &f);
        }
        self.recompose_landscape_with(dats, eye, false)
    }

    pub fn recompose_landscape(&mut self, dats: &mut Dats, eye: &Position) -> Result<(), String> {
        self.recompose_landscape_with(dats, eye, true)
    }

    /// [`Self::recompose_landscape`] with item HH10's terrain-only arm
    /// switchable — `false` is the pre-HH10 shape, for `parity
    /// crossing-statics`' sabotage arm only.
    pub fn recompose_landscape_with(
        &mut self,
        dats: &mut Dats,
        eye: &Position,
        keep_statics: bool,
    ) -> Result<(), String> {
        // Item DC1 — `render/lighting.md` §3.2.1(b): a dynamic light is offered
        // only through a cell of the visible cell table, and a static one only
        // through the resident cells; a light whose block is not resident in the
        // table this compose is FOR (a teleport's departed world, whose objects
        // the next dynamics fold has not yet dropped) can reach no mesh. Both
        // object-light halves keep only the resident blocks' lights, here, before
        // the rooms are armed with them and before any dynamics build reads them.
        let lscape = &self.lscape;
        let resident = |l: &BlockLight| lscape.contains(l.cell >> 16);
        self.object_lights.retain(resident);
        self.object_dyn_lights.retain(resident);
        let carry = LandscapeCarry {
            regs: self.cell_regs.clone(),
            pieces: std::mem::take(&mut self.pieces),
            textures: std::mem::take(&mut self.textures),
            textures_gen: self.textures_gen,
            building_cache: std::mem::take(&mut self.building_cache),
            object_lights: self.object_lights.clone(),
            object_dyn_lights: self.object_dyn_lights.clone(),
        };
        let l = compose_landscape_with(dats, &self.lscape, eye, carry, keep_statics)?;
        self.pieces = l.pieces;
        self.last_compose = l.stats;
        self.textures = l.textures;
        self.textures_gen = l.textures_gen;
        self.buildings = l.buildings;
        self.building_cache = l.building_cache;
        self.landscape_gen = next_landscape_gen();
        // `ChangePosition`'s `flush_cells` (item PF8): the interiors the
        // landblock arm demoted (`release_visible`, the fragments not carried)
        // are parked now, at this crossing's stamp, in the table's walk order.
        dats.flush_cells();
        Ok(())
    }
}

/// `Render::max_static_lights` as `CalcDegLevel` last left it (`world/envcell.md`
/// §3.13.2.2(b), item OP4): the `.data` 40 until an adaptive step moves it (60 at bias +1).
/// Read at the compose that selects a scene's static lights. [DERIVED — a composed scene keeps
/// the cap it was selected under until its next compose; §3.13.2.2(b) states the global, not
/// when the selection re-reads it.]
fn static_light_cap() -> usize {
    crate::degrade::lod().max_static_lights.max(0) as usize
}

/// `SmartBox::SetRegion`'s radius arm (`world/cells.md` §3.8, the first of
/// `LScape::SetMidRadius`'s two callers): the landscape a region is entered
/// with — `LScape`'s constructor (radius 5) then `SetMidRadius(r)` on the
/// still-null table, `r` the `Render.LandscapeDrawDistance` preference. Every
/// new table in this client is born here, so `SetMidRadius` stays the only
/// writer of the radius. A radius it refuses (`< 1`, which the preference
/// store never holds) leaves the constructor's 5.
pub fn region_lscape(draw_distance: i32) -> LScape {
    let mut lscape = LScape::default();
    let applied = lscape.set_mid_radius(draw_distance);
    debug_assert!(
        applied,
        "a null table and a registered radius are never refused"
    );
    lscape
}

/// `CEnvCell::release_cells` (`world/objects.md` §3.8.1): the departing cell's
/// whole set demoted into `cell_flush_table` — the cell itself first, then its
/// visible list in list order, which is `cell_order` (the visible set's order,
/// the departing cell at its head). A piece the order does not name — none;
/// the two are built together — follows it.
fn demote_cells(dats: &mut Dats, scene: &mut CpuScene) {
    let mut pieces = std::mem::take(&mut scene.cell_pieces);
    for id in std::mem::take(&mut scene.cell_order) {
        if let Some(p) = pieces.remove(&id) {
            dats.cell_cache.demote(id, Some(p));
        }
    }
    for (id, p) in pieces {
        dats.cell_cache.demote(id, Some(p));
    }
}

/// Stepping out of an interior: `release_cells` on the old cell, then
/// `flush_cells` — nothing outdoors rescues an interior cell, so its whole
/// cells half parks on the CELL free list (§3.8.0) in the table's walk order.
fn release_cells(dats: &mut Dats, scene: &mut CpuScene) {
    demote_cells(dats, scene);
    dats.flush_cells();
}

/// A fresh [`LandPiece::id`]. Monotonic for the process; never 0.
fn next_piece_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

/// A fresh [`CpuScene::landscape_gen`]. Monotonic for the process; never 0,
/// so a device that starts at 0 uploads the first landscape it is handed.
pub fn next_landscape_gen() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static GEN: AtomicU64 = AtomicU64::new(1);
    GEN.fetch_add(1, Ordering::Relaxed)
}

/// **Item EM4** — the two block lists of one `update_loadpoint`'s report
/// (`ac_world::lscape::LoadReport::{statics_destroyed, statics_inited}`).
#[derive(Debug, Clone, Default)]
pub struct BlockStatics {
    pub destroyed: Vec<u32>,
    pub inited: Vec<u32>,
    /// **Item W1** — `LScape::release_all` ran (`load_indoor_scene`'s sealed arm,
    /// `portals.md` §4.2(a)): every block's `destroy_static_objects`
    /// (`world/crossing.md` §1.4 step 10), the one `StaticEvent::LandReleased`.
    pub land_released: bool,
}

/// The landscape half of a scene, as one thing — what [`carry_landscape`]
/// hands back, either carried from the previous scene or freshly composed.
struct LandscapeHalf {
    lscape: LScape,
    pieces: BTreeMap<u32, LandPiece>,
    textures: HashMap<u32, Arc<RgbaImage>>,
    textures_gen: u64,
    buildings: crate::buildings::BuildingScene,
    /// HH3b: the per-block building fragments to carry across the next seam.
    building_cache: crate::buildings::BuildingCache,
    gen: u64,
    /// Item EM4: the load's block events, handed on to the scene.
    block_statics: BlockStatics,
}

/// What a seam CARRIES into [`compose_landscape`] (HH3/HH3b/HH3c): the
/// surviving blocks' pieces, the decoded terrain textures, and the building
/// fragments. Empty for a fresh compose.
#[derive(Default)]
pub struct LandscapeCarry {
    /// **Item BC1** — the registration the building interiors are tagged with.
    pub regs: crate::residency::CellRegistration,
    pub pieces: BTreeMap<u32, LandPiece>,
    pub textures: HashMap<u32, Arc<RgbaImage>>,
    /// The generation the carried surfaces were baked under (0 = none).
    pub textures_gen: u64,
    pub building_cache: crate::buildings::BuildingCache,
    /// TP1b: the placed objects' DYNAMIC registered lights (§3.4.2(b)).
    pub object_dyn_lights: Vec<BlockLight>,
    /// HL1b: the placed objects' registered lights this crossing carries into
    /// the §3.2 gather — [`CpuScene::object_lights`].
    pub object_lights: Vec<BlockLight>,
}

/// What [`compose_landscape`] answers: the landscape half, per block.
pub struct Landscape {
    pub pieces: BTreeMap<u32, LandPiece>,
    /// Item HH8: what this compose did, per §3.8.1's classes.
    pub stats: ComposeStats,
    pub textures: HashMap<u32, Arc<RgbaImage>>,
    pub textures_gen: u64,
    pub buildings: crate::buildings::BuildingScene,
    pub building_cache: crate::buildings::BuildingCache,
}

/// `portals.md` §4.1 step 7 and `cells.md` §3.8 steps 2–4, applied to the
/// scene: **move the load point, and load only what the move needs.**
///
/// `LScape::update_loadpoint` already does that for the block table — a move
/// of zero blocks with no empty slot loads nothing — but until now every
/// crossing built a NEW `LScape`, so every crossing was §3.8's *forced* arm:
/// all 289 blocks fetched again, every static re-expanded, every texture
/// re-read, and the whole of it re-uploaded. Measured on 2026-09-10 in a
/// Holtburg house (`0xa9b4016e`): 278–312 ms of load and 101 ms of upload per
/// cell crossing, on a frame that otherwise takes 6 ms.
///
/// So the previous scene's landscape half is CARRIED: its table is moved to
/// the new load point, and when the report says nothing changed, its composed
/// scene, textures and buildings come with it under the same generation, so
/// the device keeps its upload too. When the move did load or release
/// something — a block seam crossed indoors, or no previous landscape at all
/// — it is composed afresh under a new generation, exactly as before.
///
/// `prior` is gutted of its landscape half either way; the caller replaces it
/// with the scene this builds. (A compose that fails leaves the caller with
/// the previous scene's cells and no landscape — a DAT read error, which
/// before this also left the picture broken until the next crossing.)
fn carry_landscape(
    dats: &mut Dats,
    prior: Option<&mut CpuScene>,
    block_word: u32,
    eye: &Position,
    radius: i32,
    // HL1b: the placed objects' registered lights this crossing carries into
    // the §3.2 gather (`CpuScene::object_lights`).
    object_lights: Vec<BlockLight>,
    // TP1b: the DYNAMIC half of the same registration (§3.4.2(b)).
    object_dyn_lights: Vec<BlockLight>,
) -> Result<LandscapeHalf, String> {
    // Item BC1: the registration the prior scene was handed.
    let regs = prior
        .as_deref()
        .map(|p| p.cell_regs.clone())
        .unwrap_or_default();
    // Item TC1: an EMPTY prior table (an interior's `release_all`) is carried too — its
    // LAND_BLOCK free list and the composites its parked cells name are `LScape`'s live
    // state (`world/cells.md` §3.5.2.1 / §3.5.2.2), not nothing.
    let (mut lscape, carried) = match prior {
        Some(p) => (
            std::mem::replace(&mut p.lscape, region_lscape(radius)),
            Some((
                std::mem::take(&mut p.pieces),
                std::mem::take(&mut p.textures),
                p.textures_gen,
                std::mem::take(&mut p.buildings),
                std::mem::take(&mut p.building_cache),
                p.landscape_gen,
            )),
        ),
        _ => (region_lscape(radius), None),
    };
    if lscape.is_empty() {
        lscape.set_mid_radius(radius);
    }
    let report = lscape.update_loadpoint(
        &mut dats.cell,
        &mut dats.portal,
        &dats.region,
        block_word,
        &mut dats.mesh_cache,
    );
    for (b, e) in &report.failed {
        println!("   block {b:#06x}: {e}");
    }
    // Item EM4: the report's block events go out with the scene, never dropped.
    let block_statics = BlockStatics {
        destroyed: report.statics_destroyed.clone(),
        inited: report.statics_inited.clone(),
        land_released: false,
    };
    if let Some((pieces, textures, textures_gen, buildings, building_cache, gen)) = carried {
        if !report.changed() && textures_gen == dats.land_surf.bake_gen() {
            return Ok(LandscapeHalf {
                lscape,
                pieces,
                textures,
                textures_gen,
                buildings,
                building_cache,
                gen,
                block_statics,
            });
        }
        // HH3c: the seam moved the resident set, so the pieces are shifted —
        // the surviving blocks' kept, the new ones composed (HH3: the decoded
        // terrain textures carried; HH3b: the building fragments carried).
        let l = compose_landscape(
            dats,
            &lscape,
            eye,
            LandscapeCarry {
                regs: regs.clone(),
                pieces,
                textures,
                textures_gen,
                building_cache,
                object_lights,
                object_dyn_lights,
            },
        )?;
        return Ok(LandscapeHalf {
            lscape,
            pieces: l.pieces,
            textures: l.textures,
            textures_gen: l.textures_gen,
            buildings: l.buildings,
            building_cache: l.building_cache,
            gen: next_landscape_gen(),
            block_statics,
        });
    }
    let l = compose_landscape(
        dats,
        &lscape,
        eye,
        LandscapeCarry {
            regs,
            ..LandscapeCarry::default()
        },
    )?;
    Ok(LandscapeHalf {
        lscape,
        pieces: l.pieces,
        textures: l.textures,
        textures_gen: l.textures_gen,
        buildings: l.buildings,
        building_cache: l.building_cache,
        gen: next_landscape_gen(),
        block_statics,
    })
}
/// Compose ONE block's piece: its terrain expansion (block-local, one row)
/// and its own statics fragment. `SceneParams::default()` on purpose: a
/// landscape object is [`LightMode::OutdoorObject`] and reads no light list
/// (`render/lighting.md` §3.6.1), so the piece is the block's alone.
fn compose_piece(dats: &mut Dats, block: &Arc<LoadedBlock>) -> Result<LandPiece, String> {
    let terrain = build_terrain_gpu(&block.terrain, block.did.raw());
    // `render/material.md` §3.7(j): the block's building shells draw under
    // `DrawBuilding`'s window when the building detail surface is armed.
    let params = SceneParams {
        building_window: dats.detail_window(1),
        ..SceneParams::default()
    };
    let mut statics = build_statics_scene_shared(&block.statics, &params, |did| dats.material(did))
        .map_err(|e| format!("material: {e}"))?;
    // Item DOOR3 — `collision.md` §3.8.1(d″): a landblock or scenery static whose part
    // reaches through a building's doorway is registered in the interior cell, and
    // `world/objects.md` §3.8.2(b) makes every registered cell one that may draw the part.
    // The builder numbers the block's statics in list order, the index the registration
    // is keyed by (as `buildings.rs` tags a cell static).
    for (&index, cells) in &block.static_env_cells {
        tag_object_cells(&mut statics, index, cells);
    }
    let id = next_piece_id();
    Ok(LandPiece {
        id,
        source: block.load_id,
        lattice: block.lattice,
        registration: block.registration,
        terrain,
        statics,
        statics_id: id,
    })
}

/// **The landscape half, composed per block** (item HH3c — `world/cells.md`
/// §3.8 step 4 and `world/portals.md` §4.3.2's per-block draw): for every
/// resident block, keep the carried piece when it was composed from this very
/// [`LoadedBlock`] (the table shifted it in place), else compose it (a fetched
/// slot, or a slot the table regenerated at its new LOD band); a carried piece
/// whose block is no longer resident is dropped. Every vertex stays
/// **block-local**, tagged with its block (`camera.md` §3.13.1 item 15: the
/// block delta is the draw's, per frame).
///
/// The terrain surfaces are the composites the pieces' batches name, one per
/// cell CODE word (`world/cells.md` §3.5.2 — `LandSurf::surf_info`, keyed on
/// the code alone; item WL1): a carried bake is reused (a cache hit), one new
/// to the set is baked (`MakeNewSurface`), one nothing names any more is
/// dropped (`RemoveSurfaces`: the last block that carried it left) — HH3's
/// retain-by-named-set is that refcount at block granularity. Lights are
/// selected across the whole
/// resident set, not per block (`render/lighting.md` §3.2's world list is not
/// block-scoped), and feed only the building interiors (HH3b's per-block
/// fragments, re-burned on a static-light COUNT change); `eye` is the
/// character's `Position`; the sort is `Position::get_offset`.
/// **Item TP1d, the sabotage arm** — the client's own pre-TP1d seed behind a
/// name: every loaded block's LBI lights poured into the frame's static list.
///
/// That is what `compose_landscape` did until TP1d, and it is why two torches
/// standing on the terrain outside the second town's portal building lit its
/// alcove (reported 2026-09-22). `render/lighting.md` §3.4.2(c) admits a light
/// only when its OWNER cell is an EnvCell of the entered cell's visible set,
/// and an LBI static's owner cell is the LANDBLOCK's own id (`0xNNNNFFFF`) —
/// in no visible set, ever. Not a hypothetical: it is the build the
/// report captured.
pub static PRE_TP1D_EVERY_BLOCK: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn compose_landscape(
    dats: &mut Dats,
    lscape: &LScape,
    eye: &Position,
    carry: LandscapeCarry,
) -> Result<Landscape, String> {
    compose_landscape_with(dats, lscape, eye, carry, true)
}

/// [`compose_landscape`] with item HH10's terrain-only arm switchable:
/// `keep_statics = false` is the pre-HH10 shape — a block whose terrain was
/// regenerated has its whole piece, statics scene included, composed again —
/// kept ONLY for `parity crossing-statics`' sabotage arm. Production passes
/// `true`.
pub fn compose_landscape_with(
    dats: &mut Dats,
    lscape: &LScape,
    eye: &Position,
    carry: LandscapeCarry,
    keep_statics: bool,
) -> Result<Landscape, String> {
    let LandscapeCarry {
        regs,
        mut pieces,
        mut textures,
        textures_gen,
        building_cache,
        object_lights,
        object_dyn_lights,
    } = carry;
    // Item DC1: only the lights of blocks resident in THIS landscape.
    let object_lights = resident_lights(&object_lights, |b| lscape.contains(b));
    let object_dyn_lights = resident_lights(&object_dyn_lights, |b| lscape.contains(b));
    // §3.5.3: a landscape-detail change re-bakes every surface in place —
    // same keys, the edge recomputed from the current preference and the
    // scale nibble. Nothing carried survives an older generation.
    let bake_gen = dats.land_surf.bake_gen();
    if textures_gen != bake_gen {
        textures.clear();
    }
    let mut stats = ComposeStats::default();
    let t_pieces = std::time::Instant::now();
    let mut out: BTreeMap<u32, LandPiece> = BTreeMap::new();
    for (b, block) in lscape.loaded() {
        let carried = pieces.remove(&b);
        let piece = match carried {
            Some(mut p) if p.source == block.load_id && p.registration == block.registration => {
                stats.kept += 1;
                // **Item BC1 — `cells.md` §3.8.1(a)'s direction-only arm.** The block's
                // vertices were rewritten in place on the same lattice; the polygons,
                // the UVs and the lighting stand (`generate` returned 0: no
                // `calc_lighting`). The piece keeps its id and only its positions move.
                if p.lattice != block.lattice {
                    let fresh = build_terrain_gpu(&block.terrain, block.did.raw());
                    for (v, f) in p.terrain.vertices.iter_mut().zip(&fresh.vertices) {
                        v.pos = f.pos;
                    }
                    p.lattice = block.lattice;
                    stats.lattice_rewritten += 1;
                }
                p
            }
            // **Item HH10 — `cells.md` §3.8.1(a) arm 2 / (b).** The block's
            // terrain was regenerated (its `load_id` moved) but its statics
            // were not touched (`registration` stands: no fetch, no
            // `notify_change_size`, no `init_static_objs`, no shadow
            // re-file). Retail's direction-only and LOD arms rewrite the
            // lattice and leave the block's objects alone; so does this arm:
            // the terrain half is rebuilt, the statics scene is CARRIED with
            // its device id, and nothing of it is composed or re-uploaded.
            Some(p) if keep_statics && p.registration == block.registration => {
                stats.composed += 1;
                stats.terrain_only += 1;
                let t_one = std::time::Instant::now();
                let terrain = build_terrain_gpu(&block.terrain, block.did.raw());
                stats.ms_terrain_only += t_one.elapsed().as_secs_f64() * 1000.0;
                LandPiece {
                    id: next_piece_id(),
                    source: block.load_id,
                    lattice: block.lattice,
                    registration: block.registration,
                    terrain,
                    statics: p.statics,
                    statics_id: p.statics_id,
                }
            }
            other => {
                stats.composed += 1;
                if other.is_none() {
                    stats.composed_new += 1;
                }
                if !block.statics.is_empty() {
                    stats.composed_with_statics += 1;
                }
                let t_one = std::time::Instant::now();
                let piece = compose_piece(dats, block)?;
                if !block.statics.is_empty() {
                    stats.ms_pieces_statics += t_one.elapsed().as_secs_f64() * 1000.0;
                }
                piece
            }
        };
        out.insert(b, piece);
    }
    drop(pieces);
    stats.ms_pieces = t_pieces.elapsed().as_secs_f64() * 1000.0;
    // The surface codes the resident pieces name — bake only one not carried
    // (§3.5.2's cache miss), keep exactly the named set.
    let mut named: BTreeSet<u32> = BTreeSet::new();
    for p in out.values() {
        for b in &p.terrain.batches {
            named.insert(b.code);
        }
    }
    // **Item TC1 — a composite lives by its land-cell refcount** (`world/cells.md`
    // §3.5.2.1, A·R366; HH8's "the region's" reading retired). The live land cells
    // are the resident blocks' AND the parked ones' (`LScape`'s LAND_BLOCK free list
    // keeps a released block with its cells), so a one-block shift drops nothing a
    // parked neighbour still names; a code no live cell names is gone in the same step,
    // its device texture with it (`WorldGpu::sync_landscape`).
    let parked_codes = lscape.parked_codes();
    let before = textures.len();
    textures.retain(|c, _| named.contains(c) || parked_codes.contains(c));
    stats.surfaces_dropped = before - textures.len();
    // Item MM11: a dropped composite's surface leaves `s_Resources` with it.
    dats.retain_composite_links(|c| named.contains(&c) || parked_codes.contains(&c));
    let t_bake = std::time::Instant::now();
    for &code in &named {
        match textures.entry(code) {
            std::collections::hash_map::Entry::Vacant(e) => {
                stats.surfaces_baked += 1;
                e.insert(Arc::new(dats.bake_surface(code)?));
            }
            std::collections::hash_map::Entry::Occupied(_) => stats.surfaces_kept += 1,
        }
    }
    stats.ms_bake = t_bake.elapsed().as_secs_f64() * 1000.0;
    let t_lights = std::time::Instant::now();
    // **`render/lighting.md` §3.1/§3.2/§3.6.1, one gather (HL1b).** The world
    // static list is every light REGISTERED IN EVERY CELL THE FRAME HOLDS —
    // `flush_cells` calls `add_static_to_global_lights` on every entry of
    // `visible_cell_table`, and outdoors that is the land cells (the landblock
    // statics, scenery included) AND the building interiors behind the frame's
    // doorways. Before HL1b only the first was gathered, so 109 of Holtburg's
    // 152 interior rooms burned completely black and a lit alcove seen through
    // its own doorway was dark (item HL1b's measurement).
    //
    // **CORRECTED 2026-09-22 (item TP1d).** The paragraph above read
    // `visible_cell_table` as holding *"the land cells (the landblock statics,
    // scenery included) AND the building interiors"*. §3.4.2(c) is closed on
    // the point and says the opposite: `add_visible_cell` resolves each id as
    // **type 3 = CELL**, so the table *"holds EnvCell records and nothing
    // else: an outdoor `CLandCell` can never enter it, and therefore an
    // outdoor static's light can never reach either global list."* This used
    // to seed the list with **every loaded block's** LBI lights — 529 blocks'
    // worth at radius 11 — and a landblock static's light carries its owner's
    // placement cell, which for an LBI static is the LANDBLOCK's own id
    // (`0xNNNNFFFF`), never an EnvCell. So two torches standing on the terrain
    // outside a building lit its alcove (reported 2026-09-22: the two small blue
    // lights stand OUTSIDE the room), and §3.6.5 arms every
    // OFFERED dynamic light with no reach test — the scope is the only thing
    // that bounds it.
    //
    // The walk `interior_cell_lights_in` makes IS the outdoor table
    // (`CLandCell::grab_visible_cells` → … → `CEnvCell::grab_visible`), so the
    // ids it visits are the frame's visible set and the predicate below is
    // §3.4.2(c) verbatim.
    let load_point = lscape.load_point().unwrap_or(0);
    let (mut all_lights, visible): (Vec<_>, _) =
        crate::buildings::interior_cell_lights_in(dats, lscape, load_point);
    if PRE_TP1D_EVERY_BLOCK.load(std::sync::atomic::Ordering::Relaxed) {
        all_lights.extend(lscape.loaded().flat_map(|(_, b)| b.lights.iter().copied()));
    }
    // §3.1: a placed OBJECT's Setup lights register with its cell too, so they
    // are candidates on the same list. §3.6.1 fixes the cadence — "the world
    // lists it reads are rebuilt by the crossing, not by the object" — which is
    // this call: a scene load is our `CellManager::ChangePosition`.
    //
    // Item TP1d: registered with ITS OWN cell, so
    // the same §3.4.2(c) predicate admits them — a lit object standing on
    // terrain is registered in a land cell and reaches neither list.
    all_lights.extend(
        object_lights
            .iter()
            .copied()
            .filter(|l| visible.contains(&l.cell)),
    );
    let lights = lighting::select_static_lights(&all_lights, eye, static_light_cap());
    stats.ms_lights = t_lights.elapsed().as_secs_f64() * 1000.0;
    let t_buildings = std::time::Instant::now();
    // B.11: the rooms behind the holes in the buildings' walls
    // (`portals.md` §4.3 (i)). HH3b: keep every surviving full-detail block's
    // building fragment across the seam, compose only the new blocks', re-burn
    // only on a static-light count change. `building_cache` is empty on a
    // fresh compose, so every block is composed then.
    // **Item BC1 (U49 retired).** The interiors behind an OUTDOOR frame's doorways
    // are tagged with the residency surface's cell-static registration
    // (`envcell.md` §3.6, `world/objects.md` §3.8.2(b)): the App hands the scene
    // `Landscapes::registration` before the compose, and a fragment the worker
    // built is re-tagged at the swap (`buildings::retag_fragment`).
    // Item TP1b: the viewer light plus every LIT, non-`STATIC_PS` placed
    // object's (§3.4.2(b)) — the list §3.6.5's cell pass arms whole.
    let mut building_dyn: Vec<BlockLight> =
        vec![crate::dynlight::viewer_light(eye.objcell.raw(), &eye.frame)];
    building_dyn.extend_from_slice(&object_dyn_lights);
    let (buildings, building_cache) = crate::buildings::load_building_interiors_cached(
        dats,
        lscape,
        load_point,
        &lights,
        &building_dyn,
        building_cache,
        &regs,
    )?;
    stats.ms_buildings = t_buildings.elapsed().as_secs_f64() * 1000.0;
    stats.buildings_kept = buildings.kept_blocks;
    stats.buildings_composed = buildings.composed_blocks;
    stats.buildings_cache_cleared = buildings.cache_cleared;
    if buildings.failed > 0 {
        println!(
            "   {} building cell(s) would not load — their rooms draw as holes",
            buildings.failed
        );
    }
    Ok(Landscape {
        pieces: out,
        stats,
        textures,
        textures_gen: bake_gen,
        buildings,
        building_cache,
    })
}

/// **Item DC1 — a carried object light reaches a new scene only if its cell can.**
/// `render/lighting.md` §3.2.1(b): a dynamic light is offered to the frame only by
/// a cell of the visible cell table (`CEnvCell::add_dynamic_lights`), and a static
/// one only through the resident cells (§3.4.2(c)) — a light registered with a
/// cell of a block that is NOT resident in the scene being built (a teleport's
/// departed world, whose objects the next dynamics fold has not yet dropped)
/// reaches no mesh. The carried object-light halves (HL1b / TP1b) are filtered by
/// the new scene's residency where it is known: `resident(block_word)`.
pub fn resident_lights(lights: &[BlockLight], resident: impl Fn(u32) -> bool) -> Vec<BlockLight> {
    lights
        .iter()
        .copied()
        .filter(|l| resident(l.cell >> 16))
        .collect()
}

/// [`compose_landscape`] with nothing carried, merged into the batch shapes
/// (one terrain upload, one statics scene) — for a gate or a probe that
/// uploads the landscape by hand.
#[allow(clippy::type_complexity)] // the five composed halves; a struct would
                                  // buy nothing over the named destructures.
pub fn compose_scene(
    dats: &mut Dats,
    lscape: &LScape,
    eye: &Position,
) -> Result<
    (
        TerrainGpu,
        ac_render::statics::StaticsScene,
        HashMap<u32, Arc<RgbaImage>>,
        crate::buildings::BuildingScene,
        crate::buildings::BuildingCache,
    ),
    String,
> {
    compose_scene_reusing(
        dats,
        lscape,
        eye,
        HashMap::new(),
        crate::buildings::BuildingCache::default(),
    )
}

/// [`compose_scene`] carrying decoded terrain textures and building fragments
/// (HH3/HH3b) — the merged batch shapes over [`compose_landscape`]. A gate's
/// path; production carries the pieces too ([`CpuScene::recompose_landscape`]).
#[allow(clippy::type_complexity)] // the five composed halves (see compose_scene).
pub fn compose_scene_reusing(
    dats: &mut Dats,
    lscape: &LScape,
    eye: &Position,
    pool: HashMap<u32, Arc<RgbaImage>>,
    building_cache: crate::buildings::BuildingCache,
) -> Result<
    (
        TerrainGpu,
        ac_render::statics::StaticsScene,
        HashMap<u32, Arc<RgbaImage>>,
        crate::buildings::BuildingScene,
        crate::buildings::BuildingCache,
    ),
    String,
> {
    let l = compose_landscape(
        dats,
        lscape,
        eye,
        LandscapeCarry {
            regs: Default::default(),
            pieces: BTreeMap::new(),
            textures: pool,
            textures_gen: dats.land_surf.bake_gen(),
            building_cache,
            object_lights: Vec::new(),
            object_dyn_lights: Vec::new(),
        },
    )?;
    let meshes: Vec<(&ac_world::terrain::TerrainMesh, u32)> = l
        .pieces
        .keys()
        .filter_map(|b| lscape.get(*b))
        .map(|b| (&b.terrain, b.did.raw()))
        .collect();
    let gpu_mesh = build_terrain_gpu_blocks(&meshes);
    let mut statics_scene = StaticsScene::default();
    for p in l.pieces.values() {
        merge_scene(&mut statics_scene, p.statics.clone());
    }
    let load_point = lscape.load_point().unwrap_or(0);
    for b in lscape.loaded().map(|(b, _)| b) {
        if !ac_world::lscape::block_detail_of(load_point, b).is_full() {
            continue;
        }
        if let Some(f) = l.building_cache.blocks.get(&b) {
            merge_scene(&mut statics_scene, f.scene.clone());
        }
    }
    Ok((
        gpu_mesh,
        statics_scene,
        l.textures,
        l.buildings,
        l.building_cache,
    ))
}
/// `CellManager::ChangePosition`'s outdoor arm (`portals.md` §4.1 step 7):
/// move the load point, load the ring around it, release what left it, and
/// recompose. `LScape::update_loadpoint` is the residency half; this is the
/// upload half.
pub fn load_scene(
    dats: &mut Dats,
    block_word: u32,
    eye: &Position,
    radius: i32,
    prior: Option<&mut CpuScene>,
) -> Result<CpuScene, String> {
    // HH7b: stepping out of an interior releases its cells — parked on the
    // CELL free list, not dropped (`world/objects.md` §3.8.1's reprieve).
    let mut prior = prior;
    if let Some(p) = prior.as_deref_mut() {
        release_cells(dats, p);
    }
    // HL1b: the placed objects' own registered lights, carried across the
    // crossing — see the gather below and [`CpuScene::object_lights`].
    let object_lights = prior
        .as_deref()
        .map(|p| p.object_lights.clone())
        .unwrap_or_default();
    // Item TP1b: the DYNAMIC half is carried the same way (§3.4.2(b)).
    let carried_dyn: Vec<BlockLight> = prior
        .as_deref()
        .map(|p| p.object_dyn_lights.clone())
        .unwrap_or_default();
    let object_dyn_lights: &[BlockLight] = &carried_dyn;
    // A block that refuses is named once and skipped — the map edge and the
    // handful of blocks with no record must not take the ring down.
    let LandscapeHalf {
        lscape,
        pieces,
        textures,
        textures_gen,
        buildings,
        building_cache,
        gen,
        block_statics,
    } = carry_landscape(
        dats,
        prior,
        block_word,
        eye,
        radius,
        object_lights.clone(),
        object_dyn_lights.to_vec(),
    )?;
    if lscape.get(block_word).is_none() {
        return Err(format!(
            "block {block_word:#06x}: the block the player is standing in did not load"
        ));
    }
    // One line saying what the landscape actually IS, because "289 blocks
    // resident" and "289 blocks with trees on them" are different facts and
    // `cells.md` §3.8 says the second is nine. A live run that cannot tell
    // them apart cannot report on the generator at all.
    let (core, scenery, statics) = lscape.loaded().fold((0, 0, 0), |(c, s, t), (b, lb)| {
        let full = ac_world::lscape::block_detail_of(block_word, b).is_full();
        (
            c + usize::from(full),
            s + lb.scenery.objects.len(),
            t + lb.statics.len(),
        )
    });
    println!(
        "== landscape at {block_word:#06x}: {} blocks resident (radius {radius}), {core} at full \
         detail, {statics} statics of which {scenery} generated scenery",
        lscape.len()
    );
    println!(
        "   {} building doorway(s) over {} interior cell(s) in the full-detail blocks",
        buildings.portals.len(),
        buildings.cells.len()
    );
    // Item DC1: what the scene keeps for the next crossing is what this landscape
    // holds.
    let object_lights = resident_lights(&object_lights, |b| lscape.contains(b));
    let object_dyn_lights = resident_lights(object_dyn_lights, |b| lscape.contains(b));
    Ok(CpuScene {
        cell_regs: Default::default(),
        block_statics,
        object_dyn_lights,
        last_compose: ComposeStats::default(),
        last_indoor_load: IndoorLoadStats::default(),
        lscape,
        block_word,
        pieces,
        cell_pieces: BTreeMap::new(),
        cell_order: Vec::new(),
        // HL1b: kept across the load, so the next crossing still has them.
        object_lights,
        // TP1b: the dynamic half of the same registration, carried alike.
        lights_gen: 0,
        landscape_gen: gen,
        textures,
        textures_gen,
        indoor: None,
        seen_outside: true,
        buildings,
        building_cache,
    })
}
/// Load the indoor cell the character stands in and everything visible from it,
/// as one drawable scene (`world/envcell.md` §3.11, `render/lighting.md`
/// §3.4/§3.6 — roadmap B.1b).
///
/// **The scene is the CELLS and nothing else.** No terrain, no landblock statics:
/// §3.11 draws the cell, and what a cell shows of the world *outside* it is the
/// portal/outside-view machinery — `num_view` / `portal_view`, which §5 records as
/// runtime state fed by the portal-visibility system, and B.R2's item. Loading the
/// landblock here would put terrain and trees in the frame on no authority at all,
/// so the empty terrain in the returned scene is a statement, not an omission.
///
/// Two per-cell decisions come straight out of the spec and are the reason this is
/// not just "build_statics_scene over some more instances":
///
/// * a cell whose cellstruct has **no drawing BSP** contributes its statics and no
///   room — `PView::DrawCells` skips the per-cell body in all three passes and
///   `DrawEnvCell` would dereference the null (§3.11/§4). 8,236 cells of the 2015
///   set point at one of the three such cellstructs;
/// * the room mesh is **burned** and the statics are **not** (`lighting.md` §3.4
///   vs §3.6): two mechanisms, and `build_indoor_scene` is where they part.
///
/// The static-light list is §3.2's — every light every loaded cell places, sorted
/// nearest-first from the eye and capped at `max_static_lights`. It is built over
/// the whole visible set rather than per cell because that is what
/// `world_lights` is: one list for the frame, which §3.6.3 then walks per mesh.
///
/// `regs` is `envcell.md` §3.6's `calc_cross_cells_static` answer per cell
/// static — see [`crate::buildings::cell_scene`]. Production hands it the
/// residency surface that already performed that registration for collision;
/// there is one walk and the draw joins on it (item B1).
pub fn load_indoor_scene(
    dats: &mut Dats,
    cell_did: DataId,
    eye: &Position,
    radius: i32,
    prior: Option<&mut CpuScene>,
    regs: &dyn crate::residency::CellStaticCells,
) -> Result<CpuScene, String> {
    // HH13c: the split — the stab load (records + meshes) apart from the
    // expansion apart from the lights.
    let mut stats = IndoorLoadStats::default();
    let (r0, m0) = (dats.cells.records_read, dats.cells.meshes_built);
    let t_stab = std::time::Instant::now();
    let set = dats
        .cells
        .ensure_visible_set(
            &mut dats.cell,
            &mut dats.portal,
            cell_did,
            &mut dats.mesh_cache,
        )
        .map_err(|e| format!("cell {:#010X}: {e}", cell_did.raw()))?;
    stats.ms_stab = t_stab.elapsed().as_secs_f64() * 1000.0;
    stats.records_read = dats.cells.records_read - r0;
    stats.meshes_built = dats.cells.meshes_built - m0;
    let t_lights = std::time::Instant::now();
    for (did, why) in &set.failed {
        println!(
            "  cell {:#010X}: visible neighbour did not load: {why}",
            did.raw()
        );
    }

    // §3.2's world light list over the whole resident set, nearest-first.
    let mut all_lights = Vec::new();
    for did in &set.loaded {
        if let Some(c) = dats.cells.get(*did) {
            all_lights.extend_from_slice(&c.lights);
        }
    }
    // HL1b, §3.1: a placed OBJECT's Setup lights are registered with its cell
    // and reach the same list — see [`CpuScene::object_lights`] for why they
    // are carried across the crossing rather than gathered here.
    // Item DC1: only lights within the square this cell's load point keeps
    // resident (`world/cells.md` §3.8, radius `radius` about the entered block)
    // — a teleport's departed world is none of it.
    let here = cell_did.raw() >> 16;
    let near = |b: u32| {
        let dx = ((b >> 8) & 0xFF) as i32 - ((here >> 8) & 0xFF) as i32;
        let dy = (b & 0xFF) as i32 - (here & 0xFF) as i32;
        dx.abs().max(dy.abs()) <= radius
    };
    let object_lights = prior
        .as_deref()
        .map(|p| resident_lights(&p.object_lights, near))
        .unwrap_or_default();
    // Item TP1b: the DYNAMIC half is carried the same way (§3.4.2(b)).
    let carried_dyn: Vec<BlockLight> = prior
        .as_deref()
        .map(|p| resident_lights(&p.object_dyn_lights, near))
        .unwrap_or_default();
    let object_dyn_lights: &[BlockLight] = &carried_dyn;
    // **Item TP1d — §3.4.2(c)**: the same predicate indoors. `set.loaded` IS
    // this frame's visible set (the entered cell plus its `stab_list`), so an
    // object whose own cell is not in it — one standing on the terrain
    // outside, or in a room this cell cannot see — reaches neither list.
    let visible: std::collections::BTreeSet<u32> = set.loaded.iter().map(|d| d.raw()).collect();
    all_lights.extend(
        object_lights
            .iter()
            .copied()
            .filter(|l| visible.contains(&l.cell)),
    );
    let lights = lighting::select_static_lights(&all_lights, eye, static_light_cap());
    // **Item LT2c — `render/lighting.md` §3.2.1(a): the player's own light.** The cell
    // mesh (the floor) arms every DYNAMIC light with no test (§3.6.5), and the dominant
    // dynamic light indoors is `viewer_light` — a POINT at the PLAYER's cell + frame +
    // (0,0,2), intensity 2.25, falloff 10. `eye` is the player's position here
    // (`App::player_position`), so the floor around him is lit by it. This is the near
    // light LT2b proved was missing. (Lit-object dynamic lights are the object path's,
    // fed by `build_dyn_scene_in`; a lit object's contribution to the floor is a
    // documented follow-up — the reported dungeon carries none.)
    // **Item TP1b — §3.6.5 / §3.2.1: the cell pass arms EVERY dynamic light.**
    // `minimize_envcell_lighting` *"marks every dynamic light used, adds all of
    // them as class 2 with no cap test"* and adds no statics. Until TP1b this
    // list held the viewer light ALONE, so a lit object in the room — a town
    // portal, a lit prop — contributed nothing to the room's own floor and
    // walls: they showed the ambient and whatever the burn had reached them
    // with. That is item TP1's blue/green alcove.
    let mut dyn_lights = vec![crate::dynlight::viewer_light(eye.objcell.raw(), &eye.frame)];
    dyn_lights.extend_from_slice(object_dyn_lights);
    let eager = crate::buildings::PRE_HH13C_EAGER_BURN.load(std::sync::atomic::Ordering::Relaxed);
    let params = SceneParams {
        lights: &lights,
        dynamic_lights: &dyn_lights,
        environment_window: dats.detail_window(2),
        building_window: dats.detail_window(1),
        // **Item HH13c — `crossing.md` §2 row 3:** a promoted cell's room
        // burns on its FIRST DRAW (`WorldGpu::burn_drawn_rooms`), drawn cells
        // only; the expansion builds the mesh and burns nothing.
        defer_room_burn: !eager,
        ..Default::default()
    };
    stats.ms_lights = t_lights.elapsed().as_secs_f64() * 1000.0;

    // **HH7 — `world/objects.md` §3.8.1, the crossing itself.** `release_cells`
    // demotes the old visible set into `cell_flush_table`; `grab_visible_cells`
    // promotes every cell the new position wants, RESCUING one already held
    // with its built mesh, its materials and its burn ("a cell wanted on both
    // sides … never reaches `release_objects` … no reload"); `flush_cells`
    // releases only the remainder. So only a cell neither position held is
    // expanded — the cost table's "mesh construction: zero" and "surface /
    // material binding: zero, per crossing" for every kept cell. A kept prop is
    // NOT re-lit here (item FX3): `render/lighting.md` §3.2.2 — the per-mesh
    // selection runs once per mesh DRAWN in the cell pass and keeps nothing per
    // object, which `WorldGpu::reselect_object_lights` is, every frame. A kept
    // room is NOT re-burned here either — §3.4 re-burns it at its next draw when
    // the list's count differs from the one it last burned at (`WorldGpu`'s).
    let mut prior = prior;
    let lights_gen = match prior.as_deref_mut() {
        Some(p) => {
            let same = p.indoor.as_ref().is_some_and(|f| f.lights == lights);
            let gen = if same { p.lights_gen } else { next_piece_id() };
            demote_cells(dats, p);
            gen
        }
        None => next_piece_id(),
    };
    let mut cell_pieces: BTreeMap<u32, CellPiece> = BTreeMap::new();
    let mut cell_order: Vec<u32> = Vec::with_capacity(set.loaded.len());
    let (mut promoted, mut returned, mut expanded, mut rooms, mut objects) =
        (0usize, 0usize, 0usize, 0usize, 0usize);
    for did in &set.loaded {
        let id = did.raw();
        // `visible_cell_table` is a hash: a cell is held once — the second
        // link `ensure_visible_set` took for a repeated id is released (PF8).
        if cell_pieces.contains_key(&id) {
            dats.cells.release(id);
            continue;
        }
        // `add_visible_cell`: (a)/(b) a cell the old position held is rescued
        // from `cell_flush_table`; (c) else `DBObj::Get` — which, for a cell
        // PARKED on the CELL free list, is `GetIfInMemory` handing the record
        // back with everything it had (§3.8.0, item HH7b): the same piece,
        // nothing reloaded, re-unpacked or rebuilt. Its statics take
        // `init_static_objects`' re-visit arm (`envcell.md` §3.6): nothing is
        // made, re-added or re-framed.
        // PF8: a rescue found the cell still linked by the old set — the
        // link `ensure_visible_set` took just now is one too many; a take
        // from the free list is the record's re-promotion (its piece back, the
        // record unlinked from the list — the link is `ensure_visible_set`'s).
        let held = match dats.cell_cache.rescue(id) {
            Some(Some(p)) => {
                dats.cells.release(id);
                Some((p, false))
            }
            // A building interior's node (no piece): the fragment's link is
            // owed by that node's flush; the visible set's own is the one
            // just taken. Its piece, if any, is kept aside.
            Some(None) => {
                dats.cell_cache.demote(id, None);
                dats.cells.release(id);
                dats.cell_cache.take(id).map(|p| (p, true))
            }
            None if PRE_HH13C_NO_RESCUE.load(std::sync::atomic::Ordering::Relaxed) => None,
            None => dats.cell_cache.take(id).map(|p| (p, true)),
        };
        let piece = match held {
            Some((p, from_free_list)) => {
                if from_free_list {
                    returned += 1;
                } else {
                    promoted += 1;
                }
                p
            }
            None => {
                // B.11: the per-cell expansion is `crate::buildings::cell_scene`
                // — the SAME one a building's rooms take, so the room you walk
                // into and the room you look into through a window cannot be
                // built two ways.
                let t_one = std::time::Instant::now();
                let (part, drew_room, n) = crate::buildings::cell_scene(dats, *did, &params, regs)?;
                stats.ms_expand += t_one.elapsed().as_secs_f64() * 1000.0;
                expanded += 1;
                rooms += usize::from(drew_room);
                objects += n;
                CellPiece {
                    id: next_piece_id(),
                    scene: part,
                    // HH13c: 0 = "never burned" — the device burns the room at
                    // its first draw (`burn_drawn_rooms`); the eager arm's
                    // bytes are the list's already.
                    burn_gen: if eager { lights_gen } else { 0 },
                    lights_gen,
                }
            }
        };
        cell_order.push(id);
        cell_pieces.insert(id, piece);
    }
    // `flush_cells`' first loop: every cell still in `cell_flush_table` is
    // released — `DBObj::Release` → `FreelistAdd`, parked WHOLE on the CELL free
    // list (§3.8.1's reprieve, item HH7b) in the table's walk order at one
    // stamp (§3.8.1 *The order one flush parks its cells*, item HH7c).
    let released = dats.flush_cells().parked;
    let burn = ac_render::statics::take_burn_census();
    stats.burns = burn.0;
    stats.ms_burn = burn.1;
    stats.kept = promoted;
    stats.returned = returned;
    stats.expanded = expanded;
    stats.rooms = rooms;
    stats.statics = objects;
    stats.released = released;
    println!(
        "cell {:#010X}: {} cells resident — {promoted} kept, {returned} back from the free list, {expanded} expanded ({rooms} rooms, {objects} statics), {released} released ({} parked); {} lights placed / {} selected | stab load {:.1} ms ({} records read, {} meshes built) + expand {:.1} ms ({}) + lights {:.1} ms",
        cell_did.raw(),
        cell_order.len(),
        dats.cell_cache.len(),
        all_lights.len(),
        lights.len(),
        stats.ms_stab,
        stats.records_read,
        stats.meshes_built,
        stats.ms_expand,
        if eager {
            format!("{} room burns {:.2} ms, EAGER", stats.burns, stats.ms_burn)
        } else {
            "room burns deferred to the first draw".to_string()
        },
        stats.ms_lights,
    );
    // Item PF8: the world's stores after an indoor crossing, the outdoor line's twin.
    {
        let rc = dats.record_census();
        println!(
            "   record caches (PF8): gfxobjs {} in memory ({} parked, {} destroyed; {} hits / {} misses), surfaces {} in memory ({} parked, {} destroyed; {} hits / {} misses); cells {} in memory ({} released, {} on the free list, {} pieces kept, {} destroyed), environments {} in memory ({} parked), room meshes {}",
            rc.gfxobjs.0, rc.gfxobjs.1, rc.gfxobjs.4, rc.gfxobjs.2, rc.gfxobjs.3,
            rc.surfaces.0, rc.surfaces.1, rc.surfaces.4, rc.surfaces.2, rc.surfaces.3,
            rc.cells.0, rc.cells.1, rc.cell_free.0, rc.cell_free.1, dats.cells.destroyed,
            rc.cells.2, rc.cells.3, rc.cells.4
        );
    }

    // **`portals.md` §4.2(a), both arms** (B.8; B.1b and B.3 had only the
    // sealed one). The cell's own `seen_outside` bit decides whether the
    // landscape survives the boundary:
    //
    // ```
    // if (cell->seen_outside == 0 && keep_lscape_loaded == 0)
    //         LScape::release_all()
    // else
    //         LScape::update_loadpoint(Position::get_outside_cell_id(pos))
    // ```
    //
    // So a dungeon hands back an EMPTY `LScape` — every landblock released,
    // which is what the returned scene used to be unconditionally — and a house
    // you can look out of keeps the ring, re-anchored on the block underneath
    // the interior. `keep_lscape_loaded` is `CellManager`'s +0x70 and this
    // client never sets it, so the `&& 0` half is structurally true here.
    //
    // The terrain that comes with the second arm is LOADING, not drawing:
    // §4.3's `PView::DrawCells` draws the landscape only where the portal walk
    // delivered a region to the outside, "and they are different mechanisms and
    // a client should implement both". The walk is B.7. Until it lands, a
    // `seen_outside` interior draws its terrain unclipped — which is right at a
    // doorway and wrong deeper in, exactly as the unclipped stab list already
    // is (B.7's own row).
    let block_word = cell_did.raw() >> 16;
    // §3.11's third pass needs both of these and neither is derivable from the
    // drawable scene afterwards: the cell ids are gone once the meshes are
    // merged, and the light list was consumed by the burn (roadmap B.6).
    let frame = IndoorFrame {
        cells: set.loaded.iter().map(|d| d.raw()).collect(),
        lights,
    };
    let seen_outside = dats
        .cells
        .get(cell_did)
        .map(|c| c.seen_outside())
        .unwrap_or(false);
    if !seen_outside {
        // `LScape::release_all()` — and a landscape that was already empty is
        // the same landscape, so the device need not re-upload nothing.
        // **Item FX13:** "already empty" is what the DEVICE holds, never the CPU table
        // alone: the residency's `ChangePosition` runs first and its `release_all_held`
        // empties the one table (item BP1), so an empty table can still stand behind a
        // device holding every terrain block, static and building of the prior scene
        // (its `pieces` / building fragments are what `sync_landscape` mirrored at its
        // generation). A held release, or a prior with any landscape upload, is a new
        // generation: `sync_landscape` then removes every block, releases the outdoor
        // statics and buildings, and drops every composite no parked block names, CPU and
        // device together (`world/portals.md` §4.2(a), `world/cells.md` §3.5.2.1).
        let gen = match prior.as_deref() {
            Some(p)
                if p.lscape.is_empty()
                    && !p.lscape.has_held_move()
                    && p.pieces.is_empty()
                    && p.building_cache.blocks.is_empty() =>
            {
                p.landscape_gen
            }
            _ => next_landscape_gen(),
        };
        // Item TC1: `release_all` parks the carried table's blocks on LAND_BLOCK's
        // free list with their cells, and the composites those cells name stay
        // (`world/cells.md` §3.5.2.1); a composite only the released (destroyed past
        // 144) blocks named goes now.
        let bake_gen = dats.land_surf.bake_gen();
        // Item W1: the release below runs on a carried table only.
        let land_released = prior.is_some();
        // Item SC4: the blocks the park pushed past LAND_BLOCK's maximum — destroyed.
        let mut evicted: Vec<u32> = Vec::new();
        let (lscape, textures) = match prior.as_deref_mut() {
            Some(p) => {
                let mut l = std::mem::replace(&mut p.lscape, region_lscape(radius));
                l.release_all();
                evicted = l.take_evicted_statics();
                l.set_mid_radius(radius);
                let keep = l.parked_codes();
                let mut t = std::mem::take(&mut p.textures);
                if p.textures_gen != bake_gen {
                    t.clear();
                }
                t.retain(|c, _| keep.contains(c));
                // Item MM11: a dropped composite's surface leaves `s_Resources` with it.
                dats.retain_composite_links(|c| keep.contains(&c));
                (l, t)
            }
            None => (region_lscape(radius), HashMap::new()),
        };
        return Ok(CpuScene {
            cell_regs: Default::default(),
            block_statics: BlockStatics {
                land_released,
                destroyed: evicted,
                ..BlockStatics::default()
            },
            object_dyn_lights: object_dyn_lights.to_vec(),
            last_compose: ComposeStats::default(),
            last_indoor_load: stats,
            lscape,
            block_word,
            pieces: BTreeMap::new(),
            cell_pieces,
            cell_order,
            object_lights,
            lights_gen,
            landscape_gen: gen,
            textures,
            // Item PB1: the surface cache is the REGION's (`cells.md` §3.5.2 —
            // `LandSurf::surf_info`, one bitmap per code shared by every land
            // cell in the world), and `release_all` releases blocks, not it
            // (§4.4.8: what survives is the cache). A scene with no landscape
            // holds no surfaces of its own, but it is baked under the region's
            // current generation like any other; claiming generation 0 here
            // read as a detail change to the device, which then re-baked the
            // region's composites from THIS scene's empty map, refused, and
            // never reached the cells — the hall black through the portal.
            textures_gen: dats.land_surf.bake_gen(),
            seen_outside,
            indoor: Some(frame),
            // A sealed interior released every landblock, so there is no
            // building standing in this frame to look into.
            buildings: crate::buildings::BuildingScene::default(),
            building_cache: crate::buildings::BuildingCache::default(),
        });
    }
    // `LScape::update_loadpoint(get_outside_cell_id(pos))` — on the carried
    // table, so a crossing that does not move the load point loads nothing
    // (`cells.md` §3.8 step 3) and keeps its upload.
    let LandscapeHalf {
        lscape,
        pieces,
        textures,
        textures_gen,
        buildings,
        building_cache,
        gen,
        block_statics,
    } = carry_landscape(
        dats,
        prior,
        block_word,
        eye,
        radius,
        object_lights.clone(),
        object_dyn_lights.to_vec(),
    )?;
    // The cells are drawn OVER the landscape: the device records the landscape
    // half first and the cells half after, which is the order one merged list
    // used to have.
    println!(
        "cell {:#010X}: seen_outside — {} landblocks kept, load point {block_word:#06x}",
        cell_did.raw(),
        lscape.len()
    );
    Ok(CpuScene {
        cell_regs: Default::default(),
        block_statics,
        object_dyn_lights: object_dyn_lights.to_vec(),
        last_compose: ComposeStats::default(),
        last_indoor_load: stats,
        lscape,
        block_word,
        pieces,
        cell_pieces,
        cell_order,
        object_lights,
        lights_gen,
        landscape_gen: gen,
        textures,
        textures_gen,
        seen_outside,
        indoor: Some(frame),
        // §4.3 (j): from inside, the landscape pass runs clipped to the
        // doorway, and (i)'s chain runs with it — the other buildings, and the
        // one you are standing in. So a `seen_outside` interior carries the
        // same building set an outdoor frame does.
        buildings,
        building_cache,
    })
}

// ---- the objects standing in the world (roadmap B.6) ----------------------

/// How far from the player an OUTDOOR dynamic is still drawn.
///
/// [DERIVED] A client-side cut with no spec behind it: retail draws what the landscape
/// traversal reaches, which is the resident ring and the view frustum. It is
/// deliberately not applied indoors — see [`dyn_snapshot`].
pub const DYN_RANGE: f32 = 384.0;

/// A wire position as the `Position` it is: the cell, and the frame
/// VERBATIM ([w,x,y,z] both sides), block-local to that cell's landblock.
///
/// **This one function is correct for BOTH regimes, and that is a finding, not
/// a convenience.** `world/envcell.md` §3.6 (corrected by A·R91) says a placed
/// object's frame "composes with NOTHING" — `add_obj_to_cell` is `enter_cell`,
/// which sets `m_Position.objcell_id` and nothing else, plus a verbatim 0x40-byte
/// `Frame::operator=` into `m_Position.frame`. `Position::get_offset` names the
/// space: `LandDefs::get_block_offset` compares the two ids' HIGH WORDS and
/// returns zero when they match, so the cell selector never reaches the
/// arithmetic. An indoor object's origin is therefore landblock-local exactly as
/// an outdoor one's is — and neither is ever turned into an absolute
/// (`camera.md` §3.13): the draw adds the block delta to the viewer per frame.
pub fn placed_frame(p: &ac_proto::objects::Position) -> (u32, ac_dat::setup::Frame) {
    (
        p.objcell_id,
        ac_dat::setup::Frame {
            origin: p.origin,
            quat: p.quat,
        },
    )
}

/// [`placed_frame`] as an `ac_types` `Position`, for the distance and bearing
/// algebra (`Position::get_offset` / `heading`).
pub fn placed_position(p: &ac_proto::objects::Position) -> Position {
    let [w, x, y, z] = p.quat;
    Position::new(
        ac_types::LandcellId(p.objcell_id),
        ac_types::frame::Frame::new(
            glam::Vec3::from(p.origin),
            ac_types::frame::Quat::new(w, x, y, z),
        )
        .unwrap_or_else(|| ac_types::frame::Frame::from_origin(glam::Vec3::from(p.origin))),
    )
}

/// One drawable dynamic object, as the session currently knows it.
#[derive(Clone, PartialEq, Debug)]
pub struct DynEntry {
    pub gid: u32,
    pub setup: u32,
    /// The placement KEY the object's parts pose at (`dat/setup.md` §3.4) —
    /// `world/inventory.md` §3.9: `set_description` installs
    /// `SetPlacementFrameInternal(animframe_id)` on a create, so a create's
    /// `ANIMFRAME_ID` slot (or a `0xF748`'s `placement_id`, §3.7.6) is the
    /// key, **0 when the flag is absent**; a create on the `MOVEMENT` arm
    /// makes no such call and keeps `CPartArray::CreateSetup`'s **0x65**
    /// (`physics/animation.md` §3.10's fallback pose under the animation;
    /// `objects.md` §3.9.1). `assemble_at` supplies retail's own key-0
    /// fallback for a Setup that lacks the key. Item PL1 (2026-09-16): every
    /// free-standing object posed at a hard-coded 0 before this — the Holtburg
    /// sign's Setup `0x020006EF` puts its one part 4.66 m higher at 0x65 than
    /// at 0, and retail's create names 0x65: the sign was buried by exactly
    /// that.
    pub placement: u32,
    /// The placement frame, **block-local** to [`Self::objcell`]'s landblock
    /// — the wire frame verbatim (`placed_frame`).
    pub frame: ac_dat::setup::Frame,
    pub scale: f32,
    /// The `objcell_id` the object's Position names. It decides the object's
    /// *regime*: an EnvCell id means the object stands in a room and is drawn
    /// by that cell's object pass (§3.11), an outdoor id means the landscape
    /// traversal draws it — and its landblock is the space [`Self::frame`]
    /// is measured in.
    pub objcell: u32,
    /// **The cells the object is REGISTERED in** — `collision.md` §3.8.1(h)'s
    /// `add_shadows_to_cells` list, the sorting sphere's portal closure from
    /// [`Self::objcell`] ([`register_dynamics`]); every one of them draws the
    /// body (`world/portals.md` §5.6.2). `[objcell]` until registered, and
    /// always outdoors.
    pub cells: Vec<u32>,
    /// The object's `ObjDesc` as the §3.5 runtime model — what it is WEARING
    /// (`dat/clothing.md`). `None` is an object the wire gave no descriptor,
    /// which draws as its base setup; for a creature that is underwear, which
    /// is roadmap B.10's whole observation.
    pub desc: Option<ObjDesc>,
    /// **A·R110.** `Some` when this object is a CHILD hanging off another —
    /// a wielded weapon in a hand. Its `frame` above is then a PLACEHOLDER
    /// (the parent's), because a child has no frame of its own: `physics/
    /// animation.md` §3.14 writes it from the parent's POSED part every tick,
    /// and [`instantiate_dynamics`] is where that composition happens.
    pub attach: Option<Attach>,
    /// The create's physics state word (`PhysicsDesc.state`): its `HAS_PHYSICS_BSP_PS`
    /// bit picks `collision.md` §3.8.1(b)'s registration arm — the box for a door, the
    /// sorting sphere for everything else (item BW2).
    pub state: u32,
}

/// The setup's `sorting_sphere`, placed by an object's frame into its block:
/// centre through the frame, radius verbatim (`collision.md` §3.8.1(h) point 1
/// — the setup's sphere, which §3.1's scaling of the COLLISION spheres does not
/// name; the player's scale is 1).
pub fn sorting_sphere_at(
    setup: &ac_dat::setup::SetupModel,
    frame: &ac_dat::setup::Frame,
) -> ac_physics::collide::Sphere {
    let q = frame.quat;
    let rot = glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]);
    let c = glam::Vec3::from(setup.sorting_sphere.center);
    ac_physics::collide::Sphere {
        center: glam::Vec3::from(frame.origin) + rot * c,
        radius: setup.sorting_sphere.radius,
    }
}

/// **The spheres `collision.md` §3.8.1(b)'s DYNAMIC entry registers a non-BSP
/// object by — rows 2 and 4, item QM3 (§3.8.1(b′) steps 2–3).** The Setup has
/// cylspheres → ONE sphere per cylsphere: its **low point** through the object's
/// frame (`Position::localtoglobal`, a rotate-and-translate) and its own
/// **radius** copied verbatim, at most ten (`find_cell_list`'s clamp; retail
/// Setups carry 0–7). Otherwise the one sorting sphere ([`sorting_sphere_at`]).
/// **No scale enters either row** (§3.8.1(b), A·R129: the cylspheres are the
/// shared `CSetup`'s own array, read straight out of the DAT; Q3: the sorting
/// sphere too). No per-Setup special case: the human `0x02000001` has no
/// cylspheres and lands on row 4 by the count alone.
pub fn registration_spheres(
    setup: &ac_dat::setup::SetupModel,
    frame: &ac_dat::setup::Frame,
) -> Vec<ac_physics::collide::Sphere> {
    if setup.cylspheres.is_empty() {
        return vec![sorting_sphere_at(setup, frame)];
    }
    cylsphere_spheres(&setup.cylspheres, frame)
}

/// (b) row 2's sphere array — one per cylsphere, its low point through `frame`, its own
/// radius, at most ten — shared by a dynamic ([`registration_spheres`]) and a landblock
/// static (`residency`, item DOOR3: §3.8.1(d″) step 3, the same `find_cell_list`).
pub fn cylsphere_spheres(
    cylspheres: &[ac_dat::setup::CylSphere],
    frame: &ac_dat::setup::Frame,
) -> Vec<ac_physics::collide::Sphere> {
    let q = frame.quat;
    let rot = glam::Quat::from_xyzw(q[1], q[2], q[3], q[0]);
    let origin = glam::Vec3::from(frame.origin);
    cylspheres
        .iter()
        .take(10)
        .map(|c| ac_physics::collide::Sphere {
            center: origin + rot * glam::Vec3::from(c.low_pt),
            radius: c.radius,
        })
        .collect()
}

/// `collision.md` §3.8.1(b) rows 2 / 4 for a dynamic at `frame` in `objcell`:
/// [`registration_spheres`] through the sphere-array `find_cell_list`
/// (`ac_physics::collide::dynamic_cells_of`). The ONE body the draw registration
/// ([`register_dynamics`]), the collision shadow list ([`shadow_cells`]) and the
/// player's per-move registration ([`body_cells`]) share — §3.8.1(h) is one array.
pub fn setup_cells(
    land: &dyn ac_physics::collide::Landscape,
    objcell: u32,
    setup: &ac_dat::setup::SetupModel,
    frame: &ac_dat::setup::Frame,
) -> Vec<u32> {
    ac_physics::collide::dynamic_cells_of(land, objcell, &registration_spheres(setup, frame))
}

/// **Item QM2 — which cells a COLLISION shadow is registered in**
/// (`collision.md` §3.8.1(g): *"`add_shadows_to_cells(array)` … for every
/// entry whose cell pointer is non-NULL: `CObjCell::add_shadow_object` appends
/// it to the cell's `shadow_object_list`"* — and §3.9's collision loop reads
/// exactly that list). The array is §3.8.1(h)'s, the same one the draw side
/// takes through [`register_dynamics`]: [`setup_cells`] — the closure over one
/// sphere per cylsphere (row 2, item QM3) or the SORTING sphere (row 4), not a
/// collision sphere's and not the objcell alone. A setup that will not load
/// keeps its own cell.
///
/// Until QM2 the collision list registered every body in its `objcell` only,
/// so indoors — where a room is a few metres across — two bodies either side
/// of a cell boundary were invisible to each other's walk.
pub fn shadow_cells(
    dats: &mut Dats,
    land: &dyn ac_physics::collide::Landscape,
    sh: &crate::shadows::Shadow,
    pre_qm2_single_cell: bool,
) -> Vec<u32> {
    // The pre-QM2 reading, kept only so `parity no-penetration` can show it by
    // name: the body registered in its `objcell` alone.
    if pre_qm2_single_cell {
        return vec![sh.cell];
    }
    let Some(setup) = sh.setup else {
        return vec![sh.cell];
    };
    // **Item HH13c:** the SETUP `DBOCache` — this runs per creature per
    // FRAME (the shadow list is rebuilt every tick), and before the cache it
    // was the draw thread's largest DAT reader by two orders of magnitude.
    match dats.setup(DataId::new(setup)) {
        Some(setup) => setup_cells(land, sh.cell, &setup, &sh.frame),
        None => vec![sh.cell],
    }
}

/// `collision.md` §3.8.1(b) row 1, (c), (d), (d′), (e) — the BSP object's registration,
/// `find_bbox_cell_list` (items BW2, DOOR1): the ONE body a cell static registers by,
/// `collide::registration::bbox_cell_list`, over the parts instantiated at the object's
/// frame and scale — each part's `reg_frame` (`part->pos`, the scaled composition) with
/// its UNSCALED box and GfxObj physics (else drawing) sphere (A·R415). Its own cell
/// seeds the worklist; a land cell adds `add_all_outside_cells(parts)`' ONE rectangle
/// and offers its building's interiors through the box arm of (d); an interior cell
/// walks its portals by (d′), and a part crossing an exterior doorway adds the same
/// rectangle once — so a door whose `objcell` is an INTERIOR cell is registered in that
/// cell, the interiors it reaches AND the land cells (the "(d′) consequence", A·R492),
/// and a land cell's object pass can draw a part the doorway cell's view rejected.
/// `None` when the setup will not instantiate (the caller falls back to the sphere arm).
///
/// Before BW2 every dynamic registered by its sorting sphere: Asheron's Castle's front
/// door (sorting radius > 1.88 m, 1.9 m from the block seam) joined the north block's
/// land cell, whose object pass — walked BEFORE the door's own block in §4.3.2's
/// far → near order — drew the leaf ahead of the doorway stamp, which then punched it
/// (`world/portals.md` §4.3 (k): the leaf must draw after the stamp). Before DOOR1 the
/// dynamic walked the sphere overloads (§3.12(d)/(e), a moving body's) and dropped an
/// interior-celled door's reached-outside answer: no land cell ever held such a door.
fn bsp_cells(
    dats: &mut Dats,
    land: &dyn ac_physics::collide::Landscape,
    e: &DynEntry,
) -> Option<Vec<u32>> {
    use ac_physics::collide::registration::{bbox_cell_list, PartBox};
    let kind = if divine_type(DataId::new(e.setup)) == DB_TYPE_SETUP {
        StaticKind::Setup
    } else {
        StaticKind::GfxObj
    };
    let placement = StaticPlacement {
        did: DataId::new(e.setup),
        kind,
        cell: e.objcell,
        frame: e.frame,
    };
    let inst = dats
        .mesh_cache
        .instantiate_scaled_at(&mut dats.portal, &placement, [e.scale; 3], e.placement)
        .ok()?;
    // §3.8.1(e) / A·R415: `part->pos` is the scaled composition (`reg_frame`); the box and
    // the sphere are the GfxObj's own, unscaled — `PartBox::from` reads exactly that.
    let parts: Vec<PartBox> = inst.parts.iter().map(PartBox::from).collect();
    // (e)'s rectangle over the parts, the first part's own position its base
    // (`adjust_to_outside` accepts an env-cell low word — the block-local origin's square).
    let rect = ac_world::registration::outside_rectangle(&inst.parts);
    let mut trace = Vec::new();
    let (cells, _) = bbox_cell_list(land, e.objcell, &parts, &rect, &mut trace);
    Some(cells)
}

/// `collision.md` §3.8.1(h): fill [`DynEntry::cells`] for every entry —
/// §3.8.1(b)'s dispatch in order: the box arm for a `HAS_PHYSICS_BSP_PS` object
/// ([`bsp_cells`], item BW2, row 1); else one sphere per cylsphere (row 2, item
/// QM3); else the sorting sphere (row 4) — the last two [`setup_cells`]' portal
/// closure over the physics surface's resident cells. An entry whose setup will
/// not load keeps its own cell alone.
pub fn register_dynamics(
    dats: &mut Dats,
    land: &dyn ac_physics::collide::Landscape,
    entries: &mut [DynEntry],
) {
    register_dynamics_held(dats, land, entries, None);
}

/// **Item FX7** — one dynamic's registration inputs: what [`register_dynamics`] reads
/// from the entry (the arm, the Setup, the cell and frame it stands at, its scale).
#[derive(Debug, Clone, PartialEq)]
pub struct DynRegKey {
    setup: u32,
    bsp: bool,
    objcell: u32,
    frame: ac_dat::setup::Frame,
    scale: f32,
}

impl DynRegKey {
    fn of(e: &DynEntry) -> DynRegKey {
        DynRegKey {
            setup: e.setup,
            bsp: e.state & ac_physics::collide::dyn_state::HAS_PHYSICS_BSP != 0,
            objcell: e.objcell,
            frame: e.frame,
            scale: e.scale,
        }
    }
}

/// **Item FX7 — the draw registration kept between re-plans** (`world/cells.md` §3.8.3: "the
/// per-cell object lists are persistent", `add_shadows_to_cells` reached from
/// `calc_cross_cells` once per accepted move — SC3 (1)'s law for the physics lists): each
/// body's registration by gid, with the residency generation it was made under.
#[derive(Debug, Default)]
pub struct DynRegMemo {
    by_gid: HashMap<u32, (DynRegKey, Vec<u32>)>,
    residency_gen: u64,
}

/// The memo, the residency generation now, and the surface's residency test.
pub type HeldRegs<'a> = (&'a mut DynRegMemo, u64, &'a dyn Fn(u32) -> bool);

/// [`register_dynamics`] with the registrations held ([`DynRegMemo`]): a body is registered
/// again only when its inputs changed, or — after a residency change — when its last
/// registration holds a cell not resident now (`cells.md` §3.10 (i)'s NULL entry, SC3's
/// `residency_gen` rule). `resident` answers the surface's residency.
pub fn register_dynamics_held(
    dats: &mut Dats,
    land: &dyn ac_physics::collide::Landscape,
    entries: &mut [DynEntry],
    mut held: Option<HeldRegs<'_>>,
) {
    for e in entries.iter_mut() {
        if e.attach.is_some() {
            continue;
        }
        let key = DynRegKey::of(e);
        if let Some((memo, gen, resident)) = held.as_mut() {
            if let Some((k, cells)) = memo.by_gid.get(&e.gid) {
                if *k == key && (memo.residency_gen == *gen || cells.iter().all(|c| resident(*c))) {
                    e.cells = cells.clone();
                    continue;
                }
            }
        }
        register_one(dats, land, e);
        if let Some((memo, _, _)) = held.as_mut() {
            memo.by_gid.insert(e.gid, (key, e.cells.clone()));
        }
    }
    if let Some((memo, gen, _)) = held {
        memo.residency_gen = gen;
    }
    attach_children_cells(entries);
}

impl DynRegMemo {
    /// The residency generation the held registrations were last checked under.
    pub fn residency_gen(&self) -> u64 {
        self.residency_gen
    }
}

/// [`register_dynamics_held`] over a FULL re-plan: the registrations of bodies no longer
/// listed go (their object left).
pub fn retain_dyn_regs(memo: &mut DynRegMemo, entries: &[DynEntry]) {
    let live: std::collections::HashSet<u32> = entries.iter().map(|e| e.gid).collect();
    memo.by_gid.retain(|g, _| live.contains(g));
}

fn register_one(dats: &mut Dats, land: &dyn ac_physics::collide::Landscape, e: &mut DynEntry) {
    'one: {
        // **Item HH13c:** the SETUP `DBOCache` (`objects.md` §3.8.0) — a hash
        // hit for every resident object's Setup; before it, one DAT read per
        // object per 250 ms tick.
        // `collision.md` §3.8.1(b), tested in order: the create's `HAS_PHYSICS_BSP_PS`
        // → the box (a door: every retail door create carries it, §3.13); else the
        // Setup's cylsphere count → one sphere per cylsphere; else the sorting sphere.
        if e.state & ac_physics::collide::dyn_state::HAS_PHYSICS_BSP != 0 {
            if let Some(cells) = bsp_cells(dats, land, e) {
                e.cells = cells;
                break 'one;
            }
        }
        e.cells = match dats.setup(DataId::new(e.setup)) {
            Some(setup) => setup_cells(land, e.objcell, &setup, &e.frame),
            None => vec![e.objcell],
        };
    }
}

fn attach_children_cells(entries: &mut [DynEntry]) {
    // A·R110's children hang off their parent's parts, so they are held where
    // the parent is held.
    let parents: std::collections::HashMap<u32, Vec<u32>> = entries
        .iter()
        .filter(|e| e.attach.is_none())
        .map(|e| (e.gid, e.cells.clone()))
        .collect();
    for e in entries.iter_mut() {
        if let Some(a) = e.attach {
            if let Some(c) = parents.get(&a.parent) {
                e.cells = c.clone();
            }
        }
    }
}

/// A registration's cells with every NULL entry dropped: an outdoor land cell
/// is kept only where `LScape::get_landcell` answers it (its block resident at
/// full detail, `cells.md` §3.10(i) point 1); an interior cell is not the
/// landscape's to refuse. `add_shadows_to_cells` stores a NULL shadow and adds
/// nothing to any cell, so the draw never files the object there.
pub fn live_cells(lscape: &LScape, cells: Vec<u32>) -> Vec<u32> {
    cells
        .into_iter()
        .filter(|&c| !ac_world::lscape::is_outdoor_cell(c) || lscape.get_landcell(c).is_some())
        .collect()
}

/// [`live_cells`] over every entry [`register_dynamics`] filled: the
/// registration's NULL entries (`cells.md` §3.10(i) point 3) hold nothing.
pub fn null_cells(entries: &mut [DynEntry], lscape: &LScape) {
    for e in entries.iter_mut() {
        e.cells = live_cells(lscape, std::mem::take(&mut e.cells));
    }
}

/// `CPhysicsObj::SetPositionInternal`'s no-cell arm, as the draw sees it
/// (`cells.md` §3.10(i) point 3): an object whose Position names a land cell
/// the table refuses — its block not resident, or not at full detail — gets no
/// cell, is parked in the lost-cell table and is NOT drawn. Removes those
/// entries, and every child hanging off one of them. (The lost-cell table's
/// 25 s delete and its drain on a re-grab are the UNBUILT ledger's U20.)
///
/// **Item ARRIVE1 — never the local player (`me`).** His far teleport's no-cell arm
/// (`physics/collision.md` §3.10 (3)) parks the SAME `CPhysicsObj` (`store_position` +
/// `GotoLostCell`, no destroy), so its `PS_Hidden` script, emitters and translucency
/// survive S3 to `PS_UnHide` (`world/portalspace.md` §4.2, §8.1.2). His entry stays —
/// no `object_left` — and [`null_cells`] gives it no cell until the destination loads.
pub fn park_lost(entries: &mut Vec<DynEntry>, lscape: &LScape, me: u32) {
    let lost: std::collections::HashSet<u32> = entries
        .iter()
        .filter(|e| {
            e.gid != me
                && e.attach.is_none()
                && ac_world::lscape::is_outdoor_cell(e.objcell)
                && lscape.get_landcell(e.objcell).is_none()
        })
        .map(|e| e.gid)
        .collect();
    if lost.is_empty() {
        return;
    }
    entries
        .retain(|e| !lost.contains(&e.gid) && !e.attach.is_some_and(|a| lost.contains(&a.parent)));
}

/// [`register_dynamics`] for ONE body at a fresh `Position` — the player's,
/// per accepted move, without a snapshot rebuild (`collision.md` §3.8.1(h)
/// point 6: the registration is replaced wholesale on every accepted move).
/// The same rows 2 / 4 dispatch ([`setup_cells`]): every player Setup lands on
/// row 4 by its cylsphere count (§3.8.1(b′): none carries one), not by name.
pub fn body_cells(
    land: &dyn ac_physics::collide::Landscape,
    setup: &ac_dat::setup::SetupModel,
    pos: &Position,
) -> Vec<u32> {
    let q = pos.frame.quat();
    let frame = ac_dat::setup::Frame {
        origin: pos.frame.origin.to_array(),
        quat: [q.w, q.x, q.y, q.z],
    };
    setup_cells(land, pos.objcell.raw(), setup, &frame)
}

/// One `CHILDLIST` row as the draw side needs it (`world/inventory.md` §3.8):
/// the parent, the holding-location key on the PARENT's Setup, and the
/// placement key applied to the CHILD's own Setup (falling back to 0).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Attach {
    pub parent: u32,
    pub location_id: u32,
    pub placement_id: u32,
    /// The row's index in the parent's `CHILDLIST` — `world/envcell.md`
    /// §3.13.2.1(j): a wielder's children register in CHILDLIST order, each
    /// child's parts after every one of the wielder's.
    pub slot: u32,
}

/// Is this object's cell one the frame draws?
///
/// `portals.md` §4.1 is the boundary that files an object into a cell: a
/// Position's `objcell_id` names the `CObjCell`, `enter_cell` puts the object in
/// that cell's `object_list` (`physics/collision.md` §3.8), and `envcell.md`
/// §3.11's third pass draws that list **per cell in the draw list**. So indoors
/// the membership test is the whole visibility rule and distance plays no part;
/// outdoors it is the landscape traversal's, which this client approximates with
/// [`DYN_RANGE`].
///
/// An indoor object whose cell is not resident draws nothing — which is the same
/// answer retail gives, by never walking that cell.
pub fn object_is_drawn(indoor: Option<&IndoorFrame>, objcell: u32, dist_sq: f32) -> bool {
    object_is_drawn_in(indoor, &std::collections::BTreeSet::new(), objcell, dist_sq)
}

/// [`object_is_drawn`] with the OUTDOOR frame's building rooms named: an
/// indoor object standing in one of `buildings` — the cells the frame's
/// building walk can reach from outside — is drawn by that room's object
/// pass (`portals.md` §4.3 (i): `DrawBuilding`'s portal pass runs the cell
/// walk and `DrawCells(1)`, whose pass 3 `DrawObjCellForDummies` "does run
/// every time" — §4.3 (c)'s correction; `envcell.md` §3.11.3). Item CC2: the
/// expansion house's door is filed in an INTERIOR cell of the house and was
/// refused here while the body stood outside.
pub fn object_is_drawn_in(
    indoor: Option<&IndoorFrame>,
    buildings: &std::collections::BTreeSet<u32>,
    objcell: u32,
    dist_sq: f32,
) -> bool {
    match (indoor, ac_types::position::is_outdoor_cell(objcell)) {
        // Indoors, in a cell this frame draws.
        (Some(f), false) => f.cells.contains(&objcell),
        // An OUTDOOR object while the frame is indoors — a building's door,
        // which is a dynamic CREATED IN THE OUTDOOR CELL and standing in the
        // doorway. `portals.md` §4.3 (c)/(d)/(i): from inside, when the walk
        // delivers an outside region, the whole landscape pass runs through it
        // — `LScape::draw` → `DrawBlock` → `DrawSortCell` → `DrawObjCell`, the
        // land cell's OBJECTS included — so the object is admitted here on the
        // same range cut the outdoor frame uses, filed in the LANDSCAPE group
        // by [`build_dyn_scene`], and drawn by the device only when the
        // frame's outside guard is open (`StaticsRenderer::room_objects`' cell 0) or not
        // at all. Before 2026-09-10 this arm was `false` (written when §4.2(a)'s
        // sealed arm released every landblock), which is why a player could open a
        // door from outside and then, from INSIDE, see no door at all: it was
        // never in the list, so it could not be drawn or targeted.
        (Some(_), true) => dist_sq <= DYN_RANGE * DYN_RANGE,
        // Outdoors: the landscape traversal, approximated by range.
        (None, true) => dist_sq <= DYN_RANGE * DYN_RANGE,
        // An indoor object while the frame is outdoors: retail draws the
        // building's cells through `DrawBuilding`'s portal pass — the cell walk
        // and `DrawCells(1)`, passes 2 and 3 — so an object in one of the rooms
        // the walk can reach is in that room's object list and drawn by it
        // (`portals.md` §4.3 (i), §5.5; `envcell.md` §3.11 pass 3). Only the
        // membership decides; the room's pass has no range.
        (None, false) => buildings.contains(&objcell),
    }
}

/// **HH1d: is this object RESIDENT** — kept in the expanded store regardless of
/// whether the viewer's current regime draws it this frame? `world/objects.md`
/// §3.8.1: nothing removes an object because the viewer moved; a crossing edits
/// which cells DRAW it, not whether it exists. So residency must be
/// viewer-regime-INDEPENDENT and a SUPERSET of [`object_is_drawn_in`] in both
/// regimes, or a doorway would drop and re-expand the rooms it reveals: an
/// object within `DYN_RANGE`, or standing in one of the frame's building cells
/// (a room reachable from outside — the +58 the doorway reveals, resident while
/// the viewer is inside too). The per-frame cell clip (`portals.md` §5.6) still
/// decides which of the resident set actually draws; this only decides what the
/// store keeps expanded.
pub fn object_is_resident(
    buildings: &std::collections::BTreeSet<u32>,
    objcell: u32,
    dist_sq: f32,
) -> bool {
    dist_sq <= DYN_RANGE * DYN_RANGE || buildings.contains(&objcell)
}

/// Snapshot the drawable dynamics: everything **in the 3D view** whose cell the
/// frame draws, with a model — plus the player's own body at the DRIVER's
/// position (the one place the local sim is ahead of the wire by design).
///
/// *In the 3D view* is `world/inventory.md` §3.7's `PositionState`, not "has a
/// position": an object that is `IN_CONTAINER` or `WIELDED` is not in the world
/// even though its last create still carries the place it was standing. That is
/// board defect 28(b) — a picked-up item left a **remnant in the 3D view**,
/// because the wire never clears `PhysicsDesc.pos` and nothing else asked. §3.8
/// is the mechanism on retail's side: `set_parent` runs `leave_world()` on the
/// child, so an object that gains a container leaves the drawn scene.
///
/// **B.6: an indoor object used to be dropped outright here** (`if
/// !is_outdoor_cell(p.objcell_id) { continue }`), which is why the first
/// walk inside had no NPCs, no items and no doors — doors are objects. The
/// filter is now [`object_is_drawn`]'s and the placement is `world_frame`'s,
/// which §3.6 makes correct in both regimes.
pub fn dyn_snapshot(
    session: &crate::Session,
    driver: &crate::movement::MoveDriver,
    indoor: Option<&IndoorFrame>,
) -> Vec<DynEntry> {
    dyn_snapshot_in(
        session,
        driver,
        indoor,
        &std::collections::BTreeSet::new(),
        false,
    )
}

/// [`dyn_snapshot`] with the OUTDOOR frame's building rooms named
/// ([`object_is_drawn_in`]) — production's form; the frame's
/// `BuildingScene::cells`.
pub fn dyn_snapshot_in(
    session: &crate::Session,
    driver: &crate::movement::MoveDriver,
    indoor: Option<&IndoorFrame>,
    buildings: &std::collections::BTreeSet<u32>,
    resident: bool,
) -> Vec<DynEntry> {
    let me = session.player_id().map(|i| i.0).unwrap_or(0);
    let my = driver.position();
    let mut out = Vec::new();
    for o in session.objects() {
        if o.gid.0 == me {
            continue;
        }
        let (Some(p), Some(setup)) = (&o.position, o.setup_id) else {
            continue;
        };
        // §3.7's three-way state. An object the tree has never seen is drawn:
        // the create-driven directory is what `objects()` walks, so a missing
        // node means "not filed", never "filed away".
        //
        // **A·R110:** a CHILD of the physical tree (§3.8) is never placed by
        // its own wire position — "a parented child's wire position is never
        // used" (§3.9) — so it is left to the child pass below, which hangs it
        // off its parent whether or not a position ever arrived.
        if session.inventory().get(o.gid.0).is_some_and(|n| {
            n.parent.is_some() || n.position_state() != ac_inventory::PositionState::In3dView
        }) {
            continue;
        }
        // Item PU1 (`inventory.md` §3.3): taken — a STRANGER's pickup sets no
        // container on our copy, so only the tree's `leave_world` says so.
        if session.left_world(o.gid.0) {
            continue;
        }
        let (cell, f) = placed_frame(p);
        // `inventory.md` §3.9: the MOVEMENT arm keeps `CreateSetup`'s 0x65;
        // the other arm poses at the `ANIMFRAME_ID` slot (a later `0xF748`'s
        // `placement_id` overwrites it on the node), or 0 without the flag.
        let placement = if o.movement_arm {
            ac_world::assembly::PLACEMENT_MEASURE
        } else {
            session
                .inventory()
                .get(o.gid.0)
                .and_then(|n| n.placement_id)
                .unwrap_or(0)
        };
        // The range cut on `Position::get_offset` — the block delta and two
        // block-local origins, never two absolutes.
        let d = my.get_offset(&placed_position(p));
        let dist_sq = d.x * d.x + d.y * d.y;
        // HH1d: the RESIDENT store keeps every object a crossing might reveal
        // (viewer-independent), and the per-frame cell clip draws the subset;
        // the drawn snapshot keeps only what this frame draws.
        let keep = if resident {
            object_is_resident(buildings, cell, dist_sq)
        } else {
            object_is_drawn_in(indoor, buildings, cell, dist_sq)
        };
        if !keep {
            continue;
        }
        out.push(DynEntry {
            gid: o.gid.0,
            setup,
            placement,
            frame: f,
            scale: o.scale.unwrap_or(1.0),
            objcell: p.objcell_id,
            cells: vec![p.objcell_id],
            desc: o
                .obj_desc
                .as_ref()
                .map(crate::appearance::obj_desc_from_wire),
            attach: None,
            state: o.state,
        });
    }
    // The local player's body, where the simulation has it this frame — ALWAYS:
    // `render/camera.md` §3.7's fade is a translucency on its parts (item CF1,
    // `App::set_translucency_hierarchical`), 1.0 being each part's NoDraw arm,
    // never an absence from the list.
    //
    // It is NOT put through `object_is_drawn`: the viewer's own cell is the cell
    // the frame is built around, so the test could only ever answer yes, and a
    // frame that lost its own body to a residency question would be a worse
    // failure than the one the test is for.
    if let Some(o) = session.objects().find(|o| o.gid.0 == me) {
        if let Some(setup) = o.setup_id {
            let q = my.frame.quat();
            out.push(DynEntry {
                gid: me,
                setup,
                // The player's create rides the MOVEMENT arm (every captured
                // one does): `CreateSetup`'s 0x65, which the human Setup
                // lacks, so retail's fallback lands on 0 (`objects.md` §3.9.1:
                // 4 of 306 humanoid setups carry 0x65 at all).
                placement: ac_world::assembly::PLACEMENT_MEASURE,
                frame: ac_dat::setup::Frame {
                    origin: my.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                },
                scale: o.scale.unwrap_or(1.0),
                objcell: my.objcell.raw(),
                cells: vec![my.objcell.raw()],
                // The viewer's own body wears its ObjDesc through the SAME
                // field as everyone else's — B.10 found no special case to
                // remove, because there was never a dressed path here at all.
                desc: o
                    .obj_desc
                    .as_ref()
                    .map(crate::appearance::obj_desc_from_wire),
                attach: None,
                state: o.state,
            });
        }
    }
    // **A·R110 — the children.** A wielded item is a child of the physical tree
    // (`world/inventory.md` §3.8), drawn *in its own right* through its own
    // parts (`physics/animation.md` §3.14) but placed by its PARENT: it has no
    // position of its own to test and no cell but the parent's. So a child is
    // admitted exactly when its parent is, and never otherwise — a child whose
    // parent is not in the list has no posed part to hang from. The frame here
    // is a placeholder; `instantiate_dynamics` composes the real one.
    //
    // `NODRAW_PS` on the child is the tree's — set on attach from the parent's
    // `HIDDEN_PS`, cleared on detach, walked on a HIDDEN change (§3.8 step 4) —
    // and it is honoured here, where the part array's draw bit would be tested.
    // The loop repeats until nothing is added so a child's own children (§3.14:
    // `UpdateChild` recurses) hang off it in turn.
    loop {
        let mut added = 0;
        for o in session.objects() {
            let Some(setup) = o.setup_id else { continue };
            if out.iter().any(|e| e.gid == o.gid.0) {
                continue;
            }
            let Some(node) = session.inventory().get(o.gid.0) else {
                continue;
            };
            let Some(parent) = node.parent else { continue };
            if node.state & ac_inventory::NODRAW_PS != 0 {
                continue;
            }
            let Some(pe) = out.iter().find(|e| e.gid == parent) else {
                continue;
            };
            let Some((slot, link)) = session
                .inventory()
                .get(parent)
                .and_then(|p| p.children.iter().enumerate().find(|(_, c)| c.id == o.gid.0))
            else {
                continue;
            };
            let (frame, objcell) = (pe.frame, pe.objcell);
            out.push(DynEntry {
                gid: o.gid.0,
                setup,
                // A child poses at `Attach::placement_id` (`instantiate_dynamics`);
                // this field is the free-standing key and is not read for it.
                placement: node.placement_id.unwrap_or(0),
                frame,
                scale: o.scale.unwrap_or(1.0),
                objcell,
                // A child is registered where its parent is: it is placed by
                // the parent's frame and has no sorting sphere of its own to
                // walk (`register_dynamics` overwrites this with the parent's).
                cells: vec![objcell],
                desc: o
                    .obj_desc
                    .as_ref()
                    .map(crate::appearance::obj_desc_from_wire),
                attach: Some(Attach {
                    parent,
                    location_id: link.location_id,
                    placement_id: node.placement_id.unwrap_or(0),
                    slot: slot as u32,
                }),
                state: o.state,
            });
            added += 1;
        }
        if added == 0 {
            break;
        }
    }
    out.sort_by_key(|e| e.gid);
    out
}

/// One instantiated dynamic: the gid that owns it, its model, and what that
/// model is WEARING — one [`PartAppearance`] per part, empty for an object
/// with no `ObjDesc`.
#[derive(Debug, Clone)]
pub struct DynInstance {
    pub gid: u32,
    pub inst: StaticInstance,
    /// `clothing.md` §3.7's outcome. Empty means "draws its base setup".
    pub parts: Vec<PartAppearance>,
}

/// Apply an `ObjDesc` to an instantiated model — `dat/clothing.md` §3.7's
/// **parts, then textures, then palettes**, and the ONE place this client does
/// it. The palette and texture halves come back as the per-part
/// [`PartAppearance`] a dressed material load consults; the PART half is
/// applied here, to the instance, because swapping a part means re-instantiating
/// a different GfxObj at that part's own placement.
///
/// §3.7's law for a bad entry is *fail the entry, not the loop* — `SetPart`
/// bounds-checks against the setup and an unloadable model simply does not
/// swap. A part that fails keeps the base model rather than taking the whole
/// figure down with it.
///
/// The restore-before-apply half of §3.7 (`DoObjDescChangesFromDefault`) is
/// structural: every call starts from a freshly instantiated model and a
/// default `PartAppearance`, so overrides can never stack across updates.
pub fn dress_instance(
    dats: &mut Dats,
    inst: &mut StaticInstance,
    desc: &ObjDesc,
) -> Result<Vec<PartAppearance>, String> {
    // **Item HH13c:** the PALETTE `DBOCache` — the tick re-dresses every
    // object every 250 ms, and each part change asked the DAT for its
    // palette again (13–40 thousand lookups between two recorded crossing
    // lines). A hit hands back the shared record.
    let mut fetch = |did: DataId| -> Option<Palette> { dats.palette(did).map(|p| (*p).clone()) };
    let apps = apply_obj_desc(inst.parts.len(), desc, &mut fetch)
        .map_err(|e| format!("appearance: {e}"))?;
    // §3.7 step 1, the part swaps: an AnimPartChange re-points the part's
    // model; the part keeps its placement and its scale.
    for (i, a) in apps.iter().enumerate() {
        let Some(g) = a.gfx else { continue };
        let placement = StaticPlacement {
            did: g,
            kind: StaticKind::GfxObj,
            cell: inst.parts[i].cell,
            frame: inst.parts[i].frame,
        };
        let Ok(swapped) = dats.mesh_cache.instantiate(&mut dats.portal, &placement) else {
            continue;
        };
        if let Some(np) = swapped.parts.into_iter().next() {
            // `CPhysicsPart::SetPart` → `LoadGfxObjArray` (`dat/clothing.md`):
            // the swapped-in model brings its OWN degrade-aware array — its
            // LOD table, its level meshes and its level-0 `sort_center`
            // (`world/envcell.md` §3.13.2.1(a)/§3.13.3) — not the default
            // part's.
            inst.parts[i].gfx = np.gfx;
            inst.parts[i].mesh = np.mesh;
            inst.parts[i].degrade = np.degrade;
            inst.parts[i].lods = np.lods;
            inst.parts[i].sort_center = np.sort_center;
            // `physics/collision.md` §3.8.1 (item ST2): the registration reads the
            // PART's GfxObj box and spheres — the swapped-in model's, not the default's.
            inst.parts[i].bbox = np.bbox;
            inst.parts[i].physics_radius = np.physics_radius;
            inst.parts[i].has_physics_bsp = np.has_physics_bsp;
            inst.parts[i].physics_sphere = np.physics_sphere;
            inst.parts[i].drawing_sphere = np.drawing_sphere;
        }
    }
    Ok(apps)
}

/// One entry entering the list on its own (`App::rebuild_dynamics`'s
/// incremental add — *"one object at a time"*, `world/objects.md`'s create →
/// `InitObject` → `add_to_cell`), built through [`instantiate_dynamics`]. A
/// free-standing entry builds alone. A CHILD is `set_parent` against the
/// parent it names (`world/inventory.md` §3.8: the holding location resolved
/// on the PARENT's Setup, the child's frame `combine(parent part, holding
/// frame)`), so the parent's entry — already uploaded, or entering in the
/// same batch — is handed to the builder beside it and only the child's
/// instance is answered. Item C4: before this the child was built from a
/// one-entry slice and `instantiate_dynamics` dropped it, silently, because
/// its parent was not in that slice — every wielded item whose create
/// followed its wielder's (a stranger walking into view, then her sword)
/// never reached the device. A parent absent from `pool` too is refused
/// aloud by the builder; `inventory.md` §3.8 attaches it when the parent
/// arrives (the parent's own add re-snapshots the child as a fresh entry).
pub fn instantiate_added<'a>(
    dats: &mut Dats,
    entry: &DynEntry,
    pool: impl Fn(u32) -> Option<&'a DynEntry>,
) -> Vec<DynInstance> {
    let Some(a) = entry.attach else {
        return instantiate_dynamics(dats, std::slice::from_ref(entry));
    };
    let Some(parent) = pool(a.parent) else {
        return instantiate_dynamics(dats, std::slice::from_ref(entry));
    };
    let mut both = instantiate_dynamics(dats, &[parent.clone(), entry.clone()]);
    both.retain(|d| d.gid == entry.gid);
    both
}

/// Instantiate the snapshot as placed statics (the same MeshCache path LBI
/// statics take — objects.md §3.6/§3.8), **dressed**. One instance per drawable
/// dynamic, in snapshot order, each paired with the gid that owns it — which is
/// what makes `render/pipeline.md` §3.9.4's "the part supplies the answer's
/// identity" expressible on our side.
///
/// **Roadmap B.10.** Every dynamic used to draw as its bare setup, which for a
/// creature is underwear: the create's `ObjDesc` carries the clothes and
/// nothing here read it. It goes through [`dress_instance`] — the same §3.7
/// path the examine avatar's doll takes, not a second copy — and the player's
/// own body is not a special case, because there never was one.
///
/// An unloadable model must not take the frame down, so it is skipped; it then
/// draws nothing **and** picks nothing, which is the same pairing retail has.
/// A model that loads but whose ObjDesc does not apply is drawn UNDRESSED
/// rather than dropped: §3.7 degrades quietly, and a missing NPC is a worse
/// failure than a naked one.
pub fn instantiate_dynamics(dats: &mut Dats, entries: &[DynEntry]) -> Vec<DynInstance> {
    let mut instances: Vec<DynInstance> = Vec::new();
    // The objects that stand on their own first; the children hang off them
    // below, so a parent is always instantiated before anything it holds.
    for e in entries.iter().filter(|e| e.attach.is_none()) {
        if let Some(d) = instantiate_dynamic(dats, e, e.objcell, e.frame, e.placement) {
            instances.push(d);
        }
    }
    // **A·R110 — `UpdateChild`.** For every child whose parent is built, the
    // holding location is looked up on the PARENT's Setup (`dat/setup.md`
    // §3.3.1 — a plain lookup, no fallback: a parent whose model lacks the key
    // cannot be given something to hold, `inventory.md` §3.8 step 1), and the
    // child's frame is `combine(parent.part[part_id].pos.frame, holding)` —
    // the two-argument overload, no scale — off the parent's POSED part, or
    // off the parent's own frame when `part_id` is out of range. The child's
    // own parts are then posed off that frame at its placement key (falling
    // back to 0), which is `assemble_at`'s law. Repeated until nothing more
    // attaches, so a child's children compose off the child in turn.
    let mut pending: Vec<&DynEntry> = entries.iter().filter(|e| e.attach.is_some()).collect();
    loop {
        let before = pending.len();
        let mut still = Vec::with_capacity(before);
        for e in pending {
            let a = e.attach.expect("filtered");
            let Some(parent) = instances.iter().find(|d| d.gid == a.parent) else {
                still.push(e);
                continue;
            };
            let Some(frame) = child_frame(dats, &parent.inst, a.location_id) else {
                // `world/inventory.md` §3.8: a holding location the parent's
                // Setup does not key stays refused (item C4 — said aloud).
                println!(
                    "attach refused: child {:#010x} parent {:#010x} location {} — the parent's Setup has no holding location under that key",
                    e.gid, a.parent, a.location_id
                );
                continue;
            };
            // A child has no cell of its own: it hangs in its parent's block
            // (§3.9 — a parented child's wire position is never used).
            let cell = parent.inst.placement.cell;
            if let Some(d) = instantiate_dynamic(dats, e, cell, frame, a.placement_id) {
                instances.push(d);
            }
        }
        if still.len() == before {
            // Item C4: a child whose parent is not in this snapshot is not
            // built here; `inventory.md` §3.8 attaches it when the parent
            // arrives (the next snapshot that holds both), so the refusal is
            // said aloud, never swallowed.
            for e in &still {
                let a = e.attach.expect("filtered");
                println!(
                    "attach refused: child {:#010x} parent {:#010x} location {} — the parent is not in this snapshot ({} instance(s))",
                    e.gid,
                    a.parent,
                    a.location_id,
                    instances.len()
                );
            }
            break;
        }
        pending = still;
    }
    // `world/envcell.md` §3.13.2.1(j): a cell's shadow-part list is appended in
    // registration order — an object's own parts, then, in CHILDLIST order,
    // each child's parts (`add_shadows_to_cells` recurses after its own parts).
    // The upload order is that order: each parent followed by its children.
    let attach_of = |gid: u32| entries.iter().find(|e| e.gid == gid).and_then(|e| e.attach);
    let mut ordered: Vec<DynInstance> = Vec::with_capacity(instances.len());
    let mut placed = vec![false; instances.len()];
    fn place(
        i: usize,
        instances: &[DynInstance],
        placed: &mut [bool],
        ordered: &mut Vec<DynInstance>,
        attach_of: &dyn Fn(u32) -> Option<Attach>,
    ) {
        if placed[i] {
            return;
        }
        placed[i] = true;
        ordered.push(instances[i].clone());
        let gid = instances[i].gid;
        let mut kids: Vec<(u32, usize)> = instances
            .iter()
            .enumerate()
            .filter_map(|(k, d)| {
                attach_of(d.gid)
                    .filter(|a| a.parent == gid)
                    .map(|a| (a.slot, k))
            })
            .collect();
        kids.sort_by_key(|(slot, _)| *slot);
        for (_, k) in kids {
            place(k, instances, placed, ordered, attach_of);
        }
    }
    for i in 0..instances.len() {
        if attach_of(instances[i].gid).is_none() {
            place(i, &instances, &mut placed, &mut ordered, &attach_of);
        }
    }
    for i in 0..instances.len() {
        place(i, &instances, &mut placed, &mut ordered, &attach_of);
    }
    ordered
}

/// `physics/animation.md` §3.14's composition for ONE child: the parent's
/// posed part (or its own frame past the part count) combined with the
/// holding frame the parent's Setup keeps under `location_id`. `None` when
/// the parent is not a Setup, its record does not load, or it has no such
/// key — the attach is REFUSED, which is what `add_child` returning 0 means.
pub fn child_frame(
    dats: &mut Dats,
    parent: &StaticInstance,
    location_id: u32,
) -> Option<ac_dat::setup::Frame> {
    use ac_world::block::PortalSource;
    if parent.placement.kind != StaticKind::Setup {
        return None;
    }
    let setup = dats.portal.setup(parent.placement.did).ok()??;
    let loc = setup
        .holding_locations
        .iter()
        .find(|l| l.key == location_id)?;
    let base = match parent.parts.get(loc.part_id as usize) {
        Some(p) => p.frame,
        None => parent.placement.frame,
    };
    Some(ac_world::assembly::combine(&base, &loc.frame, [1.0; 3]))
}

/// One entry at one frame and one placement key — the body shared by the
/// free-standing objects and the children.
/// **`physics/animation.md` §3.10 — an object with a running animation is
/// never drawn at its placement key.** `CPartArray::UpdateParts` asks
/// `CSequence::get_curr_animframe()`, and that is a ternary: `curr_anim ?
/// curr_anim.get_part_frame(floor(frame_number)) : placement_frame`. The
/// instantiation builds every dynamic's parts from its placement key
/// (`world/objects.md` §3.6.1's 0x65, falling back to 0) — retail's answer
/// only for an object whose `curr_anim` is NULL. A create on the `MOVEMENT`
/// arm naming an `MTABLE` seeds a cycle at once (§3.6's `SetDefaultState`;
/// `net/messages-inbound.md` §3.7.11: a door's create carries its pose as the
/// `forward_command`), so its parts belong to the animation from the first
/// frame it is drawn.
///
/// Item DR2 (2026-09-17): this is why doors rested HIGH until first used. The
/// Holtburg house door's Setup `0x020019FF` carries only placement key 0, and
/// that key poses its leaf **0.095 m above** the pose its `Off` cycle's
/// animation (`0x03000C20` frame 0) gives. The device was baked at the
/// placement key and only a later `Door::pose_key` change replaced it, so the
/// first swing is what dropped the leaf onto its frame.
///
/// Applying §3.10's preference where the parts are BUILT means the uploaded
/// mesh, the pick set ([`crate::play::pick::build_pick_set`]) and the
/// collision leaf all read one pose, with no writer that may or may not run
/// afterwards. `local_of` answers a gid's animation frames in object-local
/// space ([`crate::doors::Door::animation_parts`] /
/// [`crate::motions::Motion::animation_parts`]); `None` keeps the placement
/// pose, which is what a sign or a forge with no sequence must keep.
///
/// §3.10 law 3 is kept by the `zip`: the bound is `min(setup parts, AnimFrame
/// parts)` and **the tail is not reset** — a part the animation does not cover
/// keeps the placement pose it was built with.
pub fn apply_animation_pose<'a, F>(instances: &mut [DynInstance], local_of: F)
where
    F: Fn(u32) -> Option<&'a [ac_dat::setup::Frame]>,
{
    for d in instances.iter_mut() {
        let Some(local) = local_of(d.gid) else {
            continue;
        };
        // The SAME composition `MeshCache::instantiate_scaled_at` used —
        // `combine(placement.frame, part frame, scale)` — with the animation's
        // `AFrame` in place of the placement key's, so nothing else about the
        // instance moves.
        let object = d.inst.placement.frame;
        let scale = d.inst.scale;
        for (p, l) in d.inst.parts.iter_mut().zip(local) {
            p.frame = ac_world::assembly::combine(&object, l, scale);
        }
    }
}

/// **Item ST7a — one dynamic object's RECORD** (`world/objects.md` §3.6: an object
/// carries ONE `CPartArray` — `CPartArray::Draw` draws its parts, `UpdateParts` composes
/// one frame per part; §3.8.0: every part holds the ONE store's records). The App holds
/// one per dynamic object, keyed by gid ([`sync_dynamics`]); the dynamics snapshot's
/// rebuild READS it — the draw upload, the pick set, the lights and the holds.
///
/// [DERIVED — item ST7a: a record is made the first time its object enters the dynamics
/// snapshot (its create, for an object created in range); retail's `CPhysicsObj` carries its
/// part array from the create whether or not it is in view. Nothing drawn differs.]
/// It is made at the object's first appearance in the snapshot and **re-made only** when
/// one of the three things its part array is built from changes: the Setup, the
/// placement key, the ObjDesc (`made_for`). Any other change — the object moved, its
/// scale, its parent's pose — recomposes the parts IN PLACE ([`recompose`]).
#[derive(Clone, Debug)]
pub struct DynRecord {
    pub inst: DynInstance,
    /// `(Setup, placement key, ObjDesc)` the part array was built from.
    made_for: (u32, u32, Option<ObjDesc>),
    /// **Item ST7b** — a pose writer has run `UpdateParts` on the parts since the snapshot
    /// last laid them at its own (rest or rebuild-animation) pose: the parts are the
    /// object's LIVE pose. Cleared by [`sync_dynamics`].
    /// [DERIVED — item ST7b: retail keeps no such mark; a part's `pos` is whatever
    /// `UpdateParts` last wrote. Ours needs it because a position update recomposes the
    /// record at the 250 ms snapshot beat, not at once, so a reader must tell a writer's
    /// pose from the snapshot's.]
    posed: bool,
    /// **Item ST7c — `CPartArray::setup`** (`+0x54`, `world/objects.md` §3.6): the ONE
    /// SETUP store's record the part array was built from — what §3.9's non-BSP arm
    /// (its cylspheres, else its spheres) reads. `None` for a GfxObj object.
    setup: Option<std::sync::Arc<ac_dat::setup::SetupModel>>,
}

impl DynRecord {
    /// The part frames, as the record holds them now.
    pub fn part_frames(&self) -> impl Iterator<Item = ac_dat::setup::Frame> + '_ {
        self.inst.inst.parts.iter().map(|p| p.frame)
    }

    /// Item PICK2: part `i`'s `Position` — its cell and its block-local frame — as the
    /// record holds it now.
    pub fn part_pose(&self, i: usize) -> Option<(u32, ac_dat::setup::Frame)> {
        self.inst.inst.parts.get(i).map(|p| (p.cell, p.frame))
    }

    /// The parts' `gfxobj_scale`s.
    pub fn part_scales(&self) -> Vec<[f32; 3]> {
        self.inst.inst.parts.iter().map(|p| p.scale).collect()
    }

    /// The block the part frames are expressed in (the record's own cell).
    pub fn cell(&self) -> u32 {
        self.inst.inst.placement.cell
    }

    /// The object frame the parts were last composed against.
    pub fn frame(&self) -> ac_dat::setup::Frame {
        self.inst.inst.placement.frame
    }

    /// Whether a pose writer has written the parts since the last snapshot sync.
    pub fn is_posed(&self) -> bool {
        self.posed
    }

    /// The SETUP record the part array was built from (`CPartArray::setup`).
    pub fn setup(&self) -> Option<&ac_dat::setup::SetupModel> {
        self.setup.as_deref()
    }

    /// How many parts carry a physics BSP with polygons — the parts §3.9's BSP arm walks.
    pub fn geometry_parts(&self) -> usize {
        self.inst
            .inst
            .parts
            .iter()
            .filter(|p| p.geom.as_ref().is_some_and(|g| !g.tris.is_empty()))
            .count()
    }

    /// How many parts the array holds.
    pub fn part_count(&self) -> usize {
        self.inst.inst.parts.len()
    }

    /// **Item ST7c** — does §3.9 put anything on the surface for this object, by its
    /// `HAS_PHYSICS_BSP_PS` bit: its parts' physics polygons, else its Setup's
    /// cylspheres / spheres. False is a real answer (a door that collides with nothing).
    pub fn collides(&self, has_physics_bsp: bool) -> bool {
        if has_physics_bsp {
            self.geometry_parts() > 0
        } else {
            self.setup()
                .is_some_and(ac_world::partcoll::setup_has_shapes)
        }
    }

    /// **Item ST7c — §3.9's target from the ONE part array** (`world/objects.md` §3.6;
    /// `physics/collision.md` §3.9 / §3.13): with `HAS_PHYSICS_BSP_PS`, every part's record
    /// physics at the part's own frame and `gfxobj_scale.z` — carried rigidly from the
    /// record's frame to `object` when the object stands elsewhere than its parts were
    /// last composed (`from`, the record's frame; `None` when they agree); without it,
    /// the Setup's cylspheres, else its spheres, at `object` and `scale`.
    pub fn place_collision(
        &self,
        has_physics_bsp: bool,
        object: &ac_dat::setup::Frame,
        scale: f32,
        from: Option<&ac_dat::setup::Frame>,
        out: &mut Vec<ac_world::collide::CollShape>,
    ) {
        if !has_physics_bsp {
            if let Some(setup) = self.setup() {
                ac_world::partcoll::place_setup_shapes(setup, object, [scale; 3], out);
            }
            return;
        }
        let parts = self.inst.inst.parts.iter().filter_map(|p| {
            let g = p.geom.as_deref()?;
            let f = match from {
                Some(from) => crate::play::effects::move_part_frame(from, object, &p.frame),
                None => p.frame,
            };
            Some((f, p.scale[2], g))
        });
        ac_world::partcoll::place_parts(parts, out);
    }

    /// The parts that carry a physics BSP, at their frames, as the walk takes a target
    /// (`collision.md` §3.13.2 (2)'s probe — item DS1): frame, `scale` and the record's
    /// physics.
    pub fn physics_parts(&self, scale: f32) -> Vec<ac_physics::collide::StaticPart> {
        self.inst
            .inst
            .parts
            .iter()
            .filter_map(|p| {
                let geom = p.geom.clone()?;
                Some(ac_physics::collide::StaticPart {
                    frame: ac_physics::collide::frame_of(p.frame.origin, p.frame.quat),
                    scale,
                    geom,
                })
            })
            .collect()
    }

    /// A record over hand-built parts (a unit test's): one part per `geoms` entry, an empty
    /// mesh, at `frame` in `cell`; its Setup `setup`.
    #[cfg(test)]
    pub(crate) fn for_test(
        gid: u32,
        cell: u32,
        frame: ac_dat::setup::Frame,
        geoms: Vec<Option<std::sync::Arc<ac_world::physgeom::PartGeom>>>,
        setup: ac_dat::setup::SetupModel,
    ) -> DynRecord {
        let mesh = std::sync::Arc::new(ac_world::mesh::TriMesh {
            surfaces: vec![],
            vertices: vec![],
            indices: vec![],
            subsets: vec![],
            drawing_sphere: None,
        });
        let parts = geoms
            .into_iter()
            .map(|geom| ac_world::block::DrawablePart {
                gfx: geom.as_ref().map_or(DataId::new(0x0100_0001), |g| g.gfx),
                reg_frame: frame,
                cell,
                frame,
                scale: [1.0; 3],
                mesh: mesh.clone(),
                degrade: None,
                lods: vec![],
                sort_center: [0.0; 3],
                bbox: ([0.0; 3], [0.0; 3]),
                physics_radius: None,
                has_physics_bsp: geom.is_some(),
                physics_sphere: None,
                drawing_sphere: None,
                geom,
            })
            .collect();
        let did = setup.id;
        DynRecord {
            inst: DynInstance {
                gid,
                inst: StaticInstance {
                    placement: StaticPlacement {
                        did,
                        kind: StaticKind::Setup,
                        cell,
                        frame,
                    },
                    parts,
                    lights: vec![],
                    cylspheres: setup.cylspheres.clone(),
                    scale: [1.0; 3],
                    land_cells: vec![],
                    shadows: vec![],
                },
                parts: Vec::new(),
            },
            made_for: (did.raw(), 0, None),
            posed: false,
            setup: Some(std::sync::Arc::new(setup)),
        }
    }

    /// **Item ST7c** — a record built from the stores alone, for a caller with no `Dats`
    /// (an xtask leg over a bare container): the object's part array at its placement
    /// key, undressed. The App makes its records through [`sync_dynamics`].
    #[allow(clippy::too_many_arguments)]
    pub fn for_object<P: ac_world::block::PortalSource>(
        models: &mut MeshCache,
        portal: &mut P,
        gid: u32,
        setup: u32,
        cell: u32,
        frame: ac_dat::setup::Frame,
        scale: f32,
        key: u32,
    ) -> Option<DynRecord> {
        let did = DataId::new(setup);
        let kind = if divine_type(did) == DB_TYPE_SETUP {
            StaticKind::Setup
        } else {
            StaticKind::GfxObj
        };
        let placement = StaticPlacement {
            did,
            kind,
            cell,
            frame,
        };
        let inst = models
            .instantiate_scaled_at(portal, &placement, [scale; 3], key)
            .ok()?;
        let setup_rec = match kind {
            StaticKind::Setup => models.setup(portal, did).ok().flatten(),
            _ => None,
        };
        Some(DynRecord {
            inst: DynInstance {
                gid,
                inst,
                parts: Vec::new(),
            },
            made_for: (setup, key, None),
            posed: false,
            setup: setup_rec,
        })
    }

    /// **Item ST7b — `CPartArray::UpdateParts`** (`world/objects.md` §3.6;
    /// `physics/animation.md` §3.10.1(c)): every part's frame `combine(frame, local[i],
    /// scale)` — `local` the sequence's current `AFrame` (an animation's, or the placement
    /// key's) — in `cell`'s block. A part the frame does not cover keeps its pose
    /// (§3.10 law 3: the tail is not reset). The ONE writer of a dynamic object's part
    /// frames; the device pose and the pick read what it leaves.
    pub fn update_parts(
        &mut self,
        cell: u32,
        frame: ac_dat::setup::Frame,
        locals: &[ac_dat::setup::Frame],
        scale: f32,
    ) {
        let inst = &mut self.inst.inst;
        for (part, l) in inst.parts.iter_mut().zip(locals) {
            let f = ac_world::assembly::combine(&frame, l, [scale; 3]);
            part.frame = f;
            part.reg_frame = f;
            part.cell = cell;
        }
        inst.placement.frame = frame;
        inst.placement.cell = cell;
        self.posed = true;
    }

    /// **Item ST7b** — `animation.md` §3.11's per-sweep rigid move of a body with no
    /// table: every part carried from `from` to `to` (`effects::move_part_frame`).
    pub fn move_rigid(&mut self, from: &ac_dat::setup::Frame, cell: u32, to: ac_dat::setup::Frame) {
        let inst = &mut self.inst.inst;
        for part in inst.parts.iter_mut() {
            let f = crate::play::effects::move_part_frame(from, &to, &part.frame);
            part.frame = f;
            part.reg_frame = f;
            part.cell = cell;
        }
        inst.placement.frame = to;
        inst.placement.cell = cell;
        self.posed = true;
    }

    /// The device pose of the parts as the record holds them: per part
    /// `model_to_world_ac(frame, gfxobj_scale)` and the rotation alone
    /// (`playerpose::drawn_transforms`).
    pub fn transforms(&self) -> Vec<(glam::Mat4, glam::Mat4)> {
        let frames: Vec<ac_dat::setup::Frame> = self.part_frames().collect();
        crate::playerpose::drawn_transforms(&frames, &self.part_scales(), self.inst.inst.scale[0])
    }
}

/// **Item ST7b** — a Setup's parts at a placement key, object-local
/// (`assemble_at`, key 0 the fallback) off the ONE SETUP store: the `AFrame` a child
/// with no animation is posed by (`physics/animation.md` §3.14). `None` when the Setup
/// does not resolve.
pub fn placement_locals(
    dats: &mut Dats,
    setup: u32,
    key: u32,
) -> Option<Vec<ac_dat::setup::Frame>> {
    let s = dats.setup(DataId::new(setup))?;
    let a = ac_world::assembly::assemble_at(&s, key).ok()?;
    Some(a.parts.iter().map(|p| p.frame).collect())
}

/// **`CPartArray::UpdateParts`** (`world/objects.md` §3.6; `physics/animation.md` §3.10)
/// on a record: every part's frame composed again from the object's `frame` and its
/// placement key's `AFrame` off the ONE SETUP store — `combine(frame, AFrame, scale)`,
/// the composition [`MeshCache::instantiate_scaled_at`] makes — with the part scale
/// `default_scale × scale`, and the Setup's lights with it. Nothing is re-read but the
/// Setup record (a store hit); the part array, its GfxObj handles and its dress are kept.
/// `false` when the Setup no longer resolves (the record is then re-made).
pub fn recompose(
    dats: &mut Dats,
    rec: &mut DynRecord,
    cell: u32,
    frame: ac_dat::setup::Frame,
    scale: f32,
) -> bool {
    let key = rec.made_for.1;
    let inst = &mut rec.inst.inst;
    let s3 = [scale; 3];
    match inst.placement.kind {
        StaticKind::Setup => {
            let Some(setup) = dats.setup(inst.placement.did) else {
                return false;
            };
            let Ok(a) = ac_world::assembly::assemble_at(&setup, key) else {
                return false;
            };
            if a.parts.len() != inst.parts.len() {
                return false;
            }
            for (i, (part, ap)) in inst.parts.iter_mut().zip(&a.parts).enumerate() {
                let d = setup.default_scale.as_ref().map_or([1.0; 3], |sc| sc[i]);
                let f = ac_world::assembly::combine(&frame, &ap.frame, s3);
                part.frame = f;
                part.reg_frame = f;
                part.cell = cell;
                part.scale = [d[0] * scale, d[1] * scale, d[2] * scale];
            }
            for (l, sl) in inst.lights.iter_mut().zip(&setup.lights) {
                l.cell = cell;
                l.frame = ac_world::assembly::combine(&frame, &sl.offset, [1.0; 3]);
            }
        }
        _ => {
            for part in inst.parts.iter_mut() {
                part.frame = frame;
                part.reg_frame = frame;
                part.cell = cell;
                part.scale = s3;
            }
        }
    }
    inst.placement.frame = frame;
    inst.placement.cell = cell;
    inst.scale = s3;
    true
}

/// **Item ST7a — the records brought to the snapshot** (`world/objects.md` §3.6): for
/// every entry, its record recomposed in place ([`recompose`]), or made when it has none
/// or its Setup / placement key / ObjDesc changed. The children are composed off their
/// parent's RECORD (`physics/animation.md` §3.14's `combine(parent part, holding)`),
/// parents first. `live_parent` names the parents a child may hang off that are not in
/// `entries` (the incremental add's one-entry slice). Answers the gids built, in the
/// upload order [`instantiate_dynamics`] gives (each parent, then its children by
/// CHILDLIST slot — `world/envcell.md` §3.13.2.1(j)).
pub fn sync_dynamics(
    dats: &mut Dats,
    records: &mut HashMap<u32, DynRecord>,
    entries: &[DynEntry],
    live_parent: impl Fn(u32) -> bool,
) -> Vec<u32> {
    let mut built: Vec<u32> = Vec::new();
    fn one(
        dats: &mut Dats,
        records: &mut HashMap<u32, DynRecord>,
        e: &DynEntry,
        cell: u32,
        frame: ac_dat::setup::Frame,
        key: u32,
    ) -> bool {
        let made_for = (e.setup, key, e.desc.clone());
        if let Some(rec) = records.get_mut(&e.gid) {
            if rec.made_for == made_for && recompose(dats, rec, cell, frame, e.scale) {
                rec.posed = false;
                return true;
            }
        }
        match instantiate_dynamic(dats, e, cell, frame, key) {
            Some(inst) => {
                let setup = if divine_type(DataId::new(e.setup)) == DB_TYPE_SETUP {
                    dats.setup(DataId::new(e.setup))
                } else {
                    None
                };
                records.insert(
                    e.gid,
                    DynRecord {
                        inst,
                        made_for,
                        posed: false,
                        setup,
                    },
                );
                true
            }
            None => {
                records.remove(&e.gid);
                false
            }
        }
    }
    for e in entries.iter().filter(|e| e.attach.is_none()) {
        if one(dats, records, e, e.objcell, e.frame, e.placement) {
            built.push(e.gid);
        }
    }
    // A·R110 — `UpdateChild`, as `instantiate_dynamics` runs it, off the parent's record.
    let mut pending: Vec<&DynEntry> = entries.iter().filter(|e| e.attach.is_some()).collect();
    loop {
        let before = pending.len();
        let mut still = Vec::with_capacity(before);
        for e in pending {
            let a = e.attach.expect("filtered");
            let parent_ok = built.contains(&a.parent)
                || (!entries.iter().any(|p| p.gid == a.parent) && live_parent(a.parent));
            let Some(parent) = records.get(&a.parent).filter(|_| parent_ok) else {
                still.push(e);
                continue;
            };
            let cell = parent.inst.inst.placement.cell;
            let Some(frame) = child_frame(dats, &parent.inst.inst, a.location_id) else {
                println!(
                    "attach refused: child {:#010x} parent {:#010x} location {} — the parent's Setup has no holding location under that key",
                    e.gid, a.parent, a.location_id
                );
                continue;
            };
            if one(dats, records, e, cell, frame, a.placement_id) {
                built.push(e.gid);
            }
        }
        if still.len() == before {
            for e in &still {
                let a = e.attach.expect("filtered");
                println!(
                    "attach refused: child {:#010x} parent {:#010x} location {} — the parent is not in this snapshot ({} record(s))",
                    e.gid,
                    a.parent,
                    a.location_id,
                    built.len()
                );
            }
            break;
        }
        pending = still;
    }
    // The upload order: each parent, then its children in CHILDLIST slot order.
    upload_order(&built, entries)
}

/// **Item ST7a** — the upload order of `built` (the gids with a record): each parent,
/// then its children in CHILDLIST slot order (`world/envcell.md` §3.13.2.1(j)) — the
/// order [`instantiate_dynamics`] gives.
pub fn upload_order(built: &[u32], entries: &[DynEntry]) -> Vec<u32> {
    let attach_of = |gid: u32| entries.iter().find(|e| e.gid == gid).and_then(|e| e.attach);
    let mut ordered: Vec<u32> = Vec::with_capacity(built.len());
    fn place(
        gid: u32,
        built: &[u32],
        ordered: &mut Vec<u32>,
        attach_of: &dyn Fn(u32) -> Option<Attach>,
    ) {
        if ordered.contains(&gid) {
            return;
        }
        ordered.push(gid);
        let mut kids: Vec<(u32, u32)> = built
            .iter()
            .filter_map(|k| {
                attach_of(*k)
                    .filter(|a| a.parent == gid)
                    .map(|a| (a.slot, *k))
            })
            .collect();
        kids.sort_by_key(|(slot, _)| *slot);
        for (_, k) in kids {
            place(k, built, ordered, attach_of);
        }
    }
    for g in built {
        if attach_of(*g).is_none() {
            place(*g, built, &mut ordered, &attach_of);
        }
    }
    for g in built {
        place(*g, built, &mut ordered, &attach_of);
    }
    ordered
}

/// The records of `gids`, in that order — the view the snapshot's readers take (no copy).
pub fn record_views<'a>(
    records: &'a HashMap<u32, DynRecord>,
    gids: &[u32],
) -> Vec<&'a DynInstance> {
    gids.iter()
        .filter_map(|g| records.get(g).map(|r| &r.inst))
        .collect()
}

/// [`apply_animation_pose`] on the records themselves (`physics/animation.md` §3.10):
/// the parts of a door or a tracked creature take its animation's frames.
pub fn apply_animation_pose_to<'a, F>(
    records: &mut HashMap<u32, DynRecord>,
    gids: &[u32],
    local_of: F,
) where
    F: Fn(u32) -> Option<&'a [ac_dat::setup::Frame]>,
{
    for g in gids {
        if let Some(r) = records.get_mut(g) {
            apply_animation_pose(std::slice::from_mut(&mut r.inst), &local_of);
        }
    }
}

fn instantiate_dynamic(
    dats: &mut Dats,
    e: &DynEntry,
    cell: u32,
    frame: ac_dat::setup::Frame,
    placement_key: u32,
) -> Option<DynInstance> {
    let kind = if divine_type(DataId::new(e.setup)) == DB_TYPE_SETUP {
        StaticKind::Setup
    } else {
        StaticKind::GfxObj
    };
    let placement = StaticPlacement {
        did: DataId::new(e.setup),
        kind,
        cell,
        frame,
    };
    // Item GS1 (`physics/collision.md` §3.10.1 (b)): the object's scale composes
    // with the placement key's part offsets (`arrayScale ⊙ AFrame[key].origin`) AND
    // multiplies the per-part `gfxobj_scale` — one `Frame::combine` scale overload.
    // Before GS1 the parts were composed at [1, 1, 1] and only the vertices scaled,
    // which drew every scaled dynamic's parts at their unscaled offsets (the pack:
    // 0.274 m low). `inst.scale` carries it to `apply_animation_pose` and the lights.
    let mut inst = dats
        .mesh_cache
        .instantiate_scaled_at(&mut dats.portal, &placement, [e.scale; 3], placement_key)
        .ok()?;
    let parts = match &e.desc {
        Some(d) => dress_instance(dats, &mut inst, d).unwrap_or_default(),
        None => Vec::new(),
    };
    Some(DynInstance {
        gid: e.gid,
        inst,
        parts,
    })
}

/// Expand the instantiated dynamics to a drawable scene.
///
/// **The light regime is the FRAME's, not the object's** — `render/lighting.md`
/// §3.6.1 says so in as many words: which regime an object is in "is a property
/// of the pass, not of the object". `PView::DrawCells` calls `useSunlightSet(0)`
/// for the cell pass, so indoors there is no sun and each mesh selects up to
/// eight point lights by §3.6.3/§3.6.4; outdoors `useSunlightSet(1)` arms the sun
/// in slot 0 and `minimize_object_lighting` never runs, so a torch beside a crate
/// contributes nothing. `build_indoor_scene(None, …)` is the first regime with no
/// room mesh attached; `build_statics_scene` is the second.
/// [`build_dyn_scene`]'s answer: the drawable list, and which gid each
/// [`ac_render::statics::DrawItem::object`] index of it belongs to — the join a
/// caller needs to move ONE object's body afterwards
/// (`StaticsRenderer::set_object_delta`). Indoors the list is built per cell,
/// so the order is the grouped one, not the snapshot's.
pub struct DynScene {
    pub scene: StaticsScene,
    pub gids: Vec<u32>,
}

pub fn build_dyn_scene<D: std::borrow::Borrow<DynInstance>>(
    dats: &mut Dats,
    instances: &[D],
    entries: &[DynEntry],
    indoor: Option<&IndoorFrame>,
    player: Option<u32>,
) -> Result<DynScene, String> {
    build_dyn_scene_in(dats, instances, entries, indoor, None, player, None, &[])
}

/// [`build_dyn_scene`] with the OUTDOOR frame's building rooms named: an
/// object standing in one of `buildings.cells` is grouped under that cell, so
/// `StaticsRenderer::room_objects` offers it to the room's views under the building
/// walk's clip (`portals.md` §4.3 (i), §5.6.2). Item CC2. **Item DOOR2:** its LIGHT is not
/// decided here — `lighting.md` §3.6.1 makes it the drawing pass's (`PassLight`); the
/// group's `LightMode` only seeds the slot's own regime (a tool's batched draw; item DOOR5:
/// the world's deferred flush is the land regime, `material.md` §3.6).
#[allow(clippy::too_many_arguments)]
pub fn build_dyn_scene_in<D: std::borrow::Borrow<DynInstance>>(
    dats: &mut Dats,
    instances: &[D],
    entries: &[DynEntry],
    indoor: Option<&IndoorFrame>,
    buildings: Option<&crate::buildings::BuildingScene>,
    player: Option<u32>,
    player_pos: Option<&Position>,
    // **Item TP1b** — the frame's LIT, non-`STATIC_PS` placed objects' lights
    // (§3.4.2(b)'s discriminator). They join the viewer light on the dynamic
    // list every mesh here selects from (§3.6.3) and every cell mesh arms
    // whole (§3.6.5).
    object_dyn_lights: &[BlockLight],
) -> Result<DynScene, String> {
    // Item ST7a: the instances are the App's records, read by reference.
    let instances: Vec<&DynInstance> = instances.iter().map(|d| d.borrow()).collect();
    let instances = instances.as_slice();
    let building_lights: &[BlockLight] = buildings.map_or(&[], |b| b.lights.as_slice());
    let lights: &[BlockLight] = indoor.map_or(building_lights, |f| f.lights.as_slice());
    // **Item LT2c — `render/lighting.md` §3.2.1(a): the player's own light.** Every
    // creature and the player's own body take dynamic lights first (§3.6.3), so the
    // `viewer_light` (a POINT at the player + (0,0,2), intensity 2.25, falloff 10) lights
    // them — the p99 130–180 highlight LT2b proved was missing. Rebuilt from the player's
    // live position each dynamics rebuild (§3.2.1's per-frame cadence, ≤250 ms staleness
    // for a moving player, U-filed). A lit dynamic object's own light is a follow-up.
    // Item TP1b: the viewer light plus every LIT, non-`STATIC_PS` placed
    // object's light (§3.4.2(b)'s discriminator; §3.6.5 arms them all).
    let mut dyn_lights: Vec<BlockLight> = player_pos
        .map(|p| vec![crate::dynlight::viewer_light(p.objcell.raw(), &p.frame)])
        .unwrap_or_default();
    dyn_lights.extend_from_slice(object_dyn_lights);
    let params = SceneParams {
        lights,
        dynamic_lights: &dyn_lights,
        ..Default::default()
    };
    // **B.10:** the dressed expansion. `load` is `load_material_with` under the
    // part's override — the same `SurfaceOverride` the doll passes — so a
    // creature's clothes are the same texture retarget + shift palette on the
    // world body as on the avatar. The light regime is per GROUP (per the
    // object's own cell), passed by each `expand` call below (HH1d).
    // **Item PD1 — `dat/clothing.md` §3.8:** a dressed part's surfaces are its part-array's
    // clones, baked once and changed only when `InitEnd` re-runs `SetTextureAndPalette` (an
    // ObjDesc change). So a rebuild that re-adds an object whose ObjDesc is the one its bake
    // was made for takes the bake it has, and decodes nothing.
    for d in instances {
        let entry = entries.iter().find(|e| e.gid == d.gid);
        let desc = entry.and_then(|e| e.desc.clone());
        let setup = entry.map_or(0, |e| e.setup);
        let bake = dats.dressed.entry(d.gid).or_default();
        if bake.desc != desc || bake.setup != setup {
            bake.desc = desc;
            bake.setup = setup;
            bake.surfaces.clear();
        }
    }
    let expand = |dats: &mut Dats,
                  flat: &[(&StaticInstance, &[PartAppearance])],
                  gids: &[u32],
                  mode: LightMode|
     -> Result<StaticsScene, String> {
        let level = dats.surface_level();
        build_dressed_objects_scene_held(flat, &params, mode, |did, i, p, app| {
            // **Item CR2** — `world/objects.md` §3.8: `DBObj::Get` of a record
            // a live object already uses is an in-memory hit. A part with no
            // override reads the SHARED decoded surface (`Dats::material`, the
            // §3.8.0 SURFACE store) instead of decoding its own — the 768
            // emitter creates of one crossing each decoded the one snow
            // sprite's surface anew (90 ms of the tick). A dressed part (a
            // texture swap, a shift palette) is its own surface and takes the
            // routed load as before.
            if app.texture_swaps.is_empty() && app.shift_palette.is_none() {
                return dats.material(did).map(|m| Arc::new((*m).clone()));
            }
            let gid = gids.get(i).copied();
            if let Some(m) = gid
                .and_then(|g| dats.dressed.get(&g))
                .and_then(|b| b.surfaces.get(&(did.raw(), p)))
            {
                return Ok(m.clone());
            }
            let m = Arc::new(material::load_material_stored(
                &mut ac_render::texture::PortalPool {
                    portal: &mut dats.portal,
                    highres: dats.highres.as_mut(),
                },
                level,
                did,
                material::SurfaceOverride {
                    texture_swaps: Some(&app.texture_swaps),
                    palette: app
                        .shift_palette
                        .as_ref()
                        .map(|p| (p.0, p.1.as_slice(), p.2)),
                },
                Some(&mut dats.textures),
                Some(&mut dats.combined),
            )?);
            if let Some(b) = gid.and_then(|g| dats.dressed.get_mut(&g)) {
                b.surfaces.insert((did.raw(), p), m.clone());
            }
            Ok(m)
        })
        .map_err(|e| format!("dynamic material: {e}"))
    };
    // **HH1d: the group is the OBJECT's cell, not the viewer's regime.** An
    // object's pass — and so its light regime (`lighting.md` §3.6.1: "the regime
    // is the pass's") — is decided by whether its own cell is interior or
    // outdoor, which does not change when the VIEWER crosses a doorway. An
    // interior-cell object is always the room pass's (`IndoorObject`, grouped
    // under its cell); an outdoor-cell object is always the landscape pass's
    // (`OutdoorObject`, cell 0). This is what lets the resident store expand an
    // object ONCE (`world/objects.md` §3.8.1) and a crossing change only WHICH
    // cells the frame walk draws — never re-expand. `indoor`/`buildings` remain
    // the FRAME's light-list source (below), not a grouping input.
    let all_outdoor = entries
        .iter()
        .all(|e| ac_types::position::is_outdoor_cell(e.objcell));
    if all_outdoor {
        let flat: Vec<(&StaticInstance, &[PartAppearance])> = instances
            .iter()
            .map(|d| (&d.inst, d.parts.as_slice()))
            .collect();
        // Every object is outdoor → the landscape pass, `OutdoorObject`.
        let flat_gids: Vec<u32> = instances.iter().map(|d| d.gid).collect();
        return expand(dats, &flat, &flat_gids, LightMode::OutdoorObject).map(|mut scene| {
            // **DR1:** and each one carries its REGISTRATION, exactly as the
            // mixed arm below gives it — `collision.md` §3.8.1 (A·R124: the
            // cells the sorting sphere touches, at most four) — so
            // `world/objects.md` §3.8.2(b)'s "the FIRST one the traversal
            // reaches … the FARTHEST registered cell" applies to a dynamic
            // too, and (h)'s deferred insertion order is the traversal's
            // far → near order for it. Until DR1 this arm tagged nothing, so
            // every outdoor dynamic reached the renderer unregistered and was
            // drawn from the unregistered lump AFTER the whole traversal.
            // The group cell here is 0 (the landscape pass), which no
            // registration names, so the whole list goes in.
            for (o, d) in instances.iter().enumerate() {
                if let Some(e) = entries.iter().find(|e| e.gid == d.gid) {
                    if !e.cells.is_empty() {
                        tag_object_cells(&mut scene, o, &e.cells);
                    }
                }
                if player == Some(d.gid) {
                    tag_scene_player(&mut scene, o);
                }
            }
            DynScene {
                scene,
                gids: instances.iter().map(|d| d.gid).collect(),
            }
        });
    }
    // **B.7:** indoors, an object belongs to the CELL its Position names
    // (`envcell.md` §3.11's third pass draws a cell's object list), so the scene
    // is built one cell at a time and each part stamped with it — the same join
    // the rooms get, and what lets `portals.md` §5.6's clip drop an object in a
    // cell this frame does not draw. Grouping changes nothing about the light
    // selection: §3.2's list is the FRAME's and every group is handed it whole.
    // **An OUTDOOR object indoors is the landscape pass's** (`portals.md` §4.3
    // (i): `DrawSortCell` → `DrawObjCell` runs inside (c)'s guard), so it is
    // filed under cell 0 — the group `room_objects` draws under the outside
    // guard. Item DOOR2: the regime is the pass's, not the object's (§3.6.1) — a
    // door hanging in a doorway is sun-lit when a land cell's pass draws it and
    // point-lit, no sun, when its doorway cell's does (`PassLight`, at the draw);
    // `group_mode` below seeds only the slot's own regime.
    // An OUTDOOR frame: an object in a walked building room takes that
    // room's group; everything else is the landscape pass's (cell 0).
    let cell_of: std::collections::HashMap<u32, u32> = entries
        .iter()
        .map(|e| {
            // Viewer-independent: an outdoor cell is the landscape group (0), an
            // interior cell is its own group. An interior object no building
            // walk reaches this frame is still grouped under its cell — never
            // mis-filed as landscape; the cell clip culls its interior cells, and
            // only the land cells its registration reached (item DOOR6,
            // `collision.md` §3.8.1 "(d′) consequence") still offer it.
            let cell = if ac_types::position::is_outdoor_cell(e.objcell) {
                0
            } else {
                e.objcell
            };
            (e.gid, cell)
        })
        .collect();
    let mut groups: Vec<(u32, Vec<&DynInstance>)> = Vec::new();
    for &d in instances {
        let cell = cell_of.get(&d.gid).copied().unwrap_or(0);
        match groups.iter_mut().find(|(c, _)| *c == cell) {
            Some((_, v)) => v.push(d),
            None => groups.push((cell, vec![d])),
        }
    }
    let mut out = StaticsScene::default();
    let mut gids = Vec::with_capacity(instances.len());
    for (cell, group) in groups {
        let flat: Vec<(&StaticInstance, &[PartAppearance])> = group
            .iter()
            .map(|d| (&d.inst, d.parts.as_slice()))
            .collect();
        let group_mode = if cell == 0 {
            LightMode::OutdoorObject
        } else {
            LightMode::IndoorObject
        };
        let group_gids: Vec<u32> = group.iter().map(|d| d.gid).collect();
        let mut part = expand(dats, &flat, &group_gids, group_mode)?;
        tag_scene_cell(&mut part, cell);
        // `collision.md` §3.8.1(h): the object is REGISTERED in every cell its
        // sorting sphere's closure reached, and each of them draws it
        // (`portals.md` §5.6.2) — its own cell through `tag_scene_cell`, the
        // rest through the item's holding list, whose LAND cells file into the
        // land cells' object lists whatever the group (item DOOR6,
        // `world/objects.md` §3.8.2(b)/(d)). The player's parts are marked
        // exempt from the frame stamp (§5.6.2 (e)).
        for (o, d) in group.iter().enumerate() {
            if let Some(e) = entries.iter().find(|e| e.gid == d.gid) {
                let extra: Vec<u32> = e.cells.iter().copied().filter(|c| *c != cell).collect();
                if !extra.is_empty() {
                    tag_object_cells(&mut part, o, &extra);
                }
            }
            if player == Some(d.gid) {
                tag_scene_player(&mut part, o);
            }
        }
        merge_scene(&mut out, part);
        gids.extend(group.iter().map(|d| d.gid));
    }
    Ok(DynScene { scene: out, gids })
}

/// This frame's portal clip: run `world/portals.md` §5.6's walk over the cells
/// the scene loaded and turn the answer into the device's form.
///
/// **This is a decision, so it lives in the library** (`client/CLAUDE.md`, "file
/// placement silently decides gateability"). The binary calls it once per frame
/// with the matrices it already has; the gate calls the same function.
///
/// `None` when the walk found nothing or when no cell of the frame is resident —
/// in either the caller draws unclipped, which is the pre-B.7 behaviour and
/// correct for the landscape.
///
/// `world_to_clip` is the frame's world→clip matrix, `base` the framebuffer
/// rect the 3-D viewport occupies (x, y, w, h).
pub fn portal_clip(
    dats: &Dats,
    indoor: &IndoorFrame,
    here: DataId,
    viewpoint: ac_world::pview::Viewpoint,
    world_to_clip: glam::Mat4,
    base: (u32, u32, u32, u32),
) -> Option<(CellClip, ac_world::pview::DrawList)> {
    portal_clip_with(
        dats,
        indoor,
        here,
        viewpoint,
        world_to_clip,
        base,
        ac_world::pview::RegionClip::EyePlane,
    )
}

/// [`portal_clip`] with the portal region's cut named
/// (`ac_world::pview::RegionClip`). Production is `EyePlane`, through
/// [`portal_clip`]; `NearPlane` is the `world-shot` row's sabotage arm — the
/// 2026-09-12 bare-sky half — and nothing in production passes it.
pub fn portal_clip_with(
    dats: &Dats,
    indoor: &IndoorFrame,
    here: DataId,
    viewpoint: ac_world::pview::Viewpoint,
    world_to_clip: glam::Mat4,
    base: (u32, u32, u32, u32),
    clip: ac_world::pview::RegionClip,
) -> Option<(CellClip, ac_world::pview::DrawList)> {
    let mut scene = ac_world::pview::PortalScene::new();
    // §5.8's bound: the frame's OWN cell set, which is the stab list the scene
    // resolved. A cell outside it has no view level and cannot be reached.
    for id in &indoor.cells {
        if let Some(c) = dats.cells.get(DataId::new(*id)) {
            scene.insert(*id, c.portals.as_slice());
        }
    }
    if scene.is_empty() {
        return None;
    }
    let list = ac_world::pview::construct_view_with(
        &scene,
        here.raw(),
        viewpoint,
        &world_to_clip.to_cols_array(),
        (base.2 as f32, base.3 as f32),
        clip,
    );
    if list.cells.is_empty() {
        return None;
    }
    Some((
        CellClip::from_draw_list_with_views(&list, base, world_to_clip, viewpoint),
        list,
    ))
}

/// `world/envcell.md` §3.11's **pass 1** and `portals.md` §4.3 (h): the blank
/// portal polygons — every `other_cell_id == 0xFFFFFFFF` portal of every cell
/// the frame might draw, block-local to the owning cell, paired with the cell
/// that owns it (which is both its clip cell and its block).
///
/// They are an invisible depth stamp, not a picture (`ac_render::portalstamp`
/// says what that means and why it is worth more to us than to retail), and
/// they are recorded between §4.3 (g)'s depth-only clear and the cells.
///
/// Keyed by cell because pass 1 shares pass 2's per-cell setup and view loop:
/// a doorway is stamped through the same screen region its own room draws
/// through, and a cell the walk did not reach stamps nothing.
pub fn outside_portal_polys(
    dats: &Dats,
    frame: &IndoorFrame,
) -> Vec<ac_render::portalstamp::StampPoly> {
    let mut out = Vec::new();
    for id in &frame.cells {
        let Some(c) = dats.cells.get(DataId::new(*id)) else {
            continue;
        };
        for p in &c.portals {
            if p.other_cell_id == 0xFFFF_FFFF && p.verts.len() >= 3 {
                out.push(ac_render::portalstamp::StampPoly {
                    clip_cell: *id,
                    block: p.cell,
                    verts: p.verts.clone(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `world/envcell.md` §3.1: an id whose low word is < 0x100 is a landblock
    /// cell; anything at or above it is an EnvCell.
    const INDOOR_A: u32 = 0x7F03_01AD;
    const INDOOR_B: u32 = 0x7F03_01B4;
    const INDOOR_ELSEWHERE: u32 = 0x7F03_02E2;
    const OUTDOOR: u32 = 0x7F03_0001;

    fn frame(cells: &[u32]) -> IndoorFrame {
        IndoorFrame {
            cells: cells.iter().copied().collect(),
            lights: Vec::new(),
        }
    }

    /// **B.6's whole rule.** A created object whose Position names an EnvCell is
    /// placed in that cell (`portals.md` §4.1 / `physics/collision.md` §3.8's
    /// `enter_cell` → `cell.object_list`) and drawn by `envcell.md` §3.11's third
    /// pass over the cells in the draw list — so it is on screen exactly when its
    /// cell is one the frame draws.
    ///
    /// Sabotage-checked in the one direction that matters: an implementation that
    /// drew every indoor object regardless of cell would pass the first assert and
    /// fail the second, and the pre-B.6 client — which dropped every indoor object
    /// outright — fails the first.
    #[test]
    fn an_object_in_a_drawn_cell_is_drawn_and_one_in_another_cell_is_not() {
        let f = frame(&[INDOOR_A, INDOOR_B]);
        assert!(object_is_drawn(Some(&f), INDOOR_A, 0.0));
        assert!(object_is_drawn(Some(&f), INDOOR_B, 0.0));
        assert!(
            !object_is_drawn(Some(&f), INDOOR_ELSEWHERE, 0.0),
            "a cell outside the frame's draw list contributes no objects — retail \
             never walks it"
        );
    }

    /// Indoors the test is cell MEMBERSHIP and distance plays no part: §3.11's
    /// pass 3 draws a cell's object list whole. `DYN_RANGE` is the landscape
    /// traversal's stand-in and must not leak into the room.
    #[test]
    fn indoors_distance_decides_nothing() {
        let f = frame(&[INDOOR_A]);
        let far = (DYN_RANGE * 10.0) * (DYN_RANGE * 10.0);
        assert!(object_is_drawn(Some(&f), INDOOR_A, far));
        assert!(!object_is_drawn(Some(&f), INDOOR_ELSEWHERE, 0.0));
    }

    /// …and outdoors the range rule is untouched by B.6.
    #[test]
    fn outdoors_the_range_rule_still_applies() {
        let near = (DYN_RANGE - 1.0) * (DYN_RANGE - 1.0);
        let far = (DYN_RANGE + 1.0) * (DYN_RANGE + 1.0);
        assert!(object_is_drawn(None, OUTDOOR, near));
        assert!(!object_is_drawn(None, OUTDOOR, far));
    }

    /// The two cross cases, stated rather than left to fall out of the match.
    ///
    /// An OUTDOOR object while the frame is indoors is the LANDSCAPE pass's
    /// (`portals.md` §4.3 (i): `DrawSortCell` → `DrawObjCell` runs through the
    /// outside region), so it is admitted on the outdoor range cut — a door in a
    /// doorway is created in the outdoor cell, and this is how it is seen from
    /// inside (2026-09-10; it used to be refused outright, and no door was seen
    /// from inside). An INDOOR object while the frame is outdoors: retail reaches
    /// a building's cells through a portal walk this client has not built for
    /// objects, so nothing places it.
    #[test]
    fn the_two_cross_cases() {
        let f = frame(&[INDOOR_A]);
        assert!(object_is_drawn(Some(&f), OUTDOOR, 0.0));
        let far = (DYN_RANGE + 1.0) * (DYN_RANGE + 1.0);
        assert!(!object_is_drawn(Some(&f), OUTDOOR, far));
        assert!(!object_is_drawn(None, INDOOR_A, 0.0));
    }

    /// `world/envcell.md` §3.6, as corrected by A·R91: a placed object's frame
    /// **composes with nothing**. `Position::get_offset` drops the cell selector
    /// by comparing the two ids' HIGH WORDS before any arithmetic, so two objects
    /// in one landblock differ by their stored origins alone however many cells
    /// apart they are.
    ///
    /// The check is that one function answers both regimes: the same origin under
    /// an outdoor id and under an EnvCell id of the same block is the same
    /// `Position` — zero offset between them — and no absolute is formed
    /// anywhere (`camera.md` §3.13). A client that composed the cell's placement
    /// frame in — the reading §3.6 used to carry — would move the second one, and
    /// B.1b measured that reading 0/30 on real data.
    #[test]
    fn a_cell_selector_does_not_move_an_object() {
        let at = |objcell_id| {
            placed_position(&ac_proto::objects::Position {
                objcell_id,
                origin: [12.5, -30.25, 1.5],
                quat: [1.0, 0.0, 0.0, 0.0],
            })
        };
        assert_eq!(at(OUTDOOR).get_offset(&at(INDOOR_A)), glam::Vec3::ZERO);
        assert_eq!(
            at(INDOOR_A).get_offset(&at(INDOOR_ELSEWHERE)),
            glam::Vec3::ZERO
        );
        // …and the frame is the wire's, verbatim: block-local, no origin added.
        let (cell, f) = placed_frame(&ac_proto::objects::Position {
            objcell_id: INDOOR_A,
            origin: [12.5, -30.25, 1.5],
            quat: [1.0, 0.0, 0.0, 0.0],
        });
        assert_eq!(cell, INDOOR_A);
        assert_eq!(f.origin, [12.5, -30.25, 1.5]);
    }
}

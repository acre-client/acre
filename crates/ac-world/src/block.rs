//! Landblock loading: terrain + LandBlockInfo statics placed as `Position`s —
//! an `objcell_id` plus a BLOCK-LOCAL frame (`specs/world/cells.md` §3.1/§3.6,
//! `specs/render/camera.md` §3.13) — with each static instantiated as drawable
//! meshes (`specs/world/objects.md`).
//!
//! **No absolute world coordinate is formed here, or anywhere on the render
//! path.** `cells.md` §3.1's "absolute world position" is a statement about the
//! world MAP; retail holds every position as an `objcell_id` plus a frame whose
//! origin is measured from that cell's landblock origin, and the ONE conversion
//! between two blocks is `LandDefs::get_block_offset` — an exact integer delta
//! times 24, added at draw time to the object's own block-local origin
//! (`camera.md` §3.13.2). So a static's placement is its LBI frame **verbatim**
//! with the block's cell id beside it, a Setup static's parts are composed with
//! that frame via `Frame::combine` (objects.md §3.6), and per-part default
//! scales are draw-time model scaling (objects.md §3.8), carried, not baked.

use crate::assembly::{assemble_at, combine};
use crate::dbocache::{ArcCache, Held, Links, RecordCache};
use crate::lscape::BlockDetail;
use crate::mesh::{build_mesh, TriMesh};
use crate::scenery::{get_land_scenes, SceneryReport};
use crate::terrain::{generate, TerrainMesh, BLOCK_LENGTH};
use crate::WorldError;
use ac_dat::degrade::DegradeInfo;
use ac_dat::did::{cell_block_x, cell_block_y, cell_selector, divine_type, DB_TYPE_SETUP};
use ac_dat::envcell::Environment;
use ac_dat::landblock::{BldPortal, LandBlockInfo};
use ac_dat::scene::Scene;
use ac_dat::setup::Frame;
use ac_dat::{DatSource, GfxObj, LandBlock, RegionDesc, SetupModel};
use ac_types::DataId;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// §3.1: the block's WORLD-MAP origin — DID high bytes × 192.
///
/// **Not a render-path quantity.** `camera.md` §3.13 (A·R115): retail never
/// forms an absolute coordinate; the render path relates two blocks only by
/// `ac_types::position::get_block_offset`. This exists for a gate or a probe
/// that wants to print a map coordinate for a human, and for nothing that is
/// drawn, projected, picked or swept.
pub fn block_origin(block: DataId) -> [f32; 3] {
    BLOCK_ORIGIN_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    [
        cell_block_x(block) as f32 * BLOCK_LENGTH,
        cell_block_y(block) as f32 * BLOCK_LENGTH,
        0.0,
    ]
}

/// How many times [`block_origin`] has ever been called in this process — the
/// witness a regression pin reads to prove a render frame formed NO absolute
/// (`camera.md` §3.13.7 point 1; the 2026-09-12 audit's "re-derivation count").
static BLOCK_ORIGIN_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The [`block_origin`] call count so far.
pub fn block_origin_calls() -> u64 {
    BLOCK_ORIGIN_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}

/// What kind of record a placed static's model DID divines to (§3.6:
/// `CPhysicsObj::makeObject` divines Setup vs GfxObj from the DID range;
/// buildings are always GfxObj).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticKind {
    Setup,
    GfxObj,
    Building,
}

/// One LBI static or building as a `Position` (§3.6; `camera.md` §3.13.1): the
/// `objcell_id` whose LANDBLOCK the frame's origin is measured from, and the
/// frame itself — block-local, verbatim from the record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticPlacement {
    pub did: DataId,
    pub kind: StaticKind,
    /// The cell this placement is filed in. Only its landblock (the high word)
    /// enters any arithmetic: `get_block_offset` compares high words and
    /// returns zero when they match (§3.13.2 point 2).
    pub cell: u32,
    /// The placement frame, origin measured from `cell`'s landblock origin.
    pub frame: Frame,
}

/// **Item U189 — `CLandBlock::init_buildings`' projection** (`world/scenery.md`
/// §3.4 step 6, `physics/collision.md` §3.8.1(f)): `adjust_to_outside` on the
/// building frame's `origin` and THAT cell of the block `block` (a landblock id,
/// `0xXXYY____`). `None` — the origin projects to no cell of the block (off its
/// edge, or off the world) — is the building retail destroys: it marks nothing,
/// is added to no cell and merges no stab list. One body for the block loader
/// and every reader that walks the `LandBlockInfo`'s buildings itself.
pub fn building_sort_cell(block: u32, origin: [f32; 3]) -> Option<u32> {
    let c = crate::registration::cell_id(crate::registration::global_cell(
        block, origin[0], origin[1],
    ))?;
    (c >> 16 == block >> 16).then_some(c)
}

/// §3.6: place every LBI static and building — objects first, then buildings,
/// in record order — as `Position`s in the block's own space: the record's
/// frame verbatim, the block's id beside it. Pure placement; no records are
/// resolved and no absolute is formed.
pub fn statics_placed(block: DataId, lbi: &LandBlockInfo) -> Vec<StaticPlacement> {
    let cell = block.raw();
    let mut out = Vec::with_capacity(lbi.objects.len() + lbi.buildings.len());
    for o in &lbi.objects {
        let kind = if divine_type(o.id) == DB_TYPE_SETUP {
            StaticKind::Setup
        } else {
            StaticKind::GfxObj
        };
        out.push(StaticPlacement {
            did: o.id,
            kind,
            cell,
            frame: o.frame,
        });
    }
    for b in &lbi.buildings {
        out.push(StaticPlacement {
            did: b.id,
            kind: StaticKind::Building,
            cell,
            frame: b.frame,
        });
    }
    out
}

/// Where portal-file records come from. `Container` implements this; tests
/// substitute in-memory maps of already-parsed records.
pub trait PortalSource {
    fn gfxobj(&mut self, did: DataId) -> Result<Option<GfxObj>, WorldError>;
    fn setup(&mut self, did: DataId) -> Result<Option<SetupModel>, WorldError>;
    /// An **Environment** record (`0x0D000000`-`0x0D00FFFF`, DB_TYPE 0x10) — the
    /// `CCellStruct` array an EnvCell's `environment_id` selects
    /// (`world/envcell.md` §3.7).
    ///
    /// It is on THIS trait and not on [`CellSource`] because `ac_dat::did`'s
    /// §3.3 routing puts type 0x10 in the **portal** file, beside the GfxObjs and
    /// Setups — while the EnvCell records that point at it live in the cell file.
    /// An indoor cell therefore needs both containers, one for the record and one
    /// for its geometry, and reading the environment out of the cell file simply
    /// finds nothing.
    fn environment(&mut self, did: DataId) -> Result<Option<Environment>, WorldError>;
    /// A **Scene** record (`0x12000000`-`0x12FFFFFF`, DB_TYPE 0x1B) — the
    /// per-vertex scenery list the procedural generator draws from
    /// (`world/scenery.md` §3.1). In the portal file, like the models it
    /// names.
    fn scene(&mut self, did: DataId) -> Result<Option<Scene>, WorldError>;
    /// A **`GfxObjDegradeInfo`** record (`0x11000000`-`0x1100FFFF`) — the LOD
    /// table `dat/gfxobj.md` §3.2 field 11 names and `world/envcell.md` §3.13
    /// specifies.
    ///
    /// Required rather than defaulted to `Ok(None)`, on purpose: a source that
    /// silently answered "no table" would make every hidden static in the game
    /// draw, and the failure would look exactly like a source that had never
    /// been asked.
    fn degrade(&mut self, did: DataId) -> Result<Option<DegradeInfo>, WorldError>;
    /// An **Animation** record (`0x03…`, `dat/animation.md`) — a static's `default_anim`,
    /// whose frame 0 poses its CPU instance (`physics/animation.md` §3.18 item 4; item ST2).
    fn animation(
        &mut self,
        did: DataId,
    ) -> Result<Option<ac_dat::animation::Animation>, WorldError>;
    /// A **MotionTable** record (`0x09…`, `dat/motion.md`; DB type MTABLE) — item MM4.
    fn motion_table(
        &mut self,
        did: DataId,
    ) -> Result<Option<ac_dat::motion::MotionTable>, WorldError>;
}

// **Item HH12b.** Over `DatSource`, not `Container<R>`: a `Container` is one,
// and so is `acre`'s per-read locked handle — the bodies below are the same
// `lookup` + `read` either way, and WHERE the lock is held is the implementor's.
impl<S: DatSource> PortalSource for S {
    fn gfxobj(&mut self, did: DataId) -> Result<Option<GfxObj>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(GfxObj::parse(&self.read(&e)?)?)),
            None => Ok(None),
        }
    }
    fn setup(&mut self, did: DataId) -> Result<Option<SetupModel>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(SetupModel::parse(&self.read(&e)?)?)),
            None => Ok(None),
        }
    }
    fn environment(&mut self, did: DataId) -> Result<Option<Environment>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(
                Environment::parse(&self.read(&e)?).map_err(WorldError::Env)?,
            )),
            None => Ok(None),
        }
    }
    fn scene(&mut self, did: DataId) -> Result<Option<Scene>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(
                Scene::parse(&self.read(&e)?).map_err(WorldError::Scene)?,
            )),
            None => Ok(None),
        }
    }
    fn degrade(&mut self, did: DataId) -> Result<Option<DegradeInfo>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(
                DegradeInfo::parse(&self.read(&e)?).map_err(WorldError::Degrade)?,
            )),
            None => Ok(None),
        }
    }
    fn motion_table(
        &mut self,
        did: DataId,
    ) -> Result<Option<ac_dat::motion::MotionTable>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(ac_dat::motion::MotionTable::parse(&self.read(&e)?).ok()),
            None => Ok(None),
        }
    }
    fn animation(
        &mut self,
        did: DataId,
    ) -> Result<Option<ac_dat::animation::Animation>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(ac_dat::animation::Animation::parse(&self.read(&e)?)?)),
            None => Ok(None),
        }
    }
}

/// Where cell-file records come from, as raw bytes. `Container` implements
/// this; tests substitute in-memory maps.
pub trait CellSource {
    fn record(&mut self, did: DataId) -> Result<Option<Vec<u8>>, WorldError>;
}

impl<S: DatSource> CellSource for S {
    fn record(&mut self, did: DataId) -> Result<Option<Vec<u8>>, WorldError> {
        match self.lookup(did)? {
            Some(e) => Ok(Some(self.read(&e)?)),
            None => Ok(None),
        }
    }
}

/// `CPhysicsPart::gfxobj[]` — one built mesh per entry of a part's LOD table, `None`
/// where the entry names DID 0 (`world/envcell.md` §3.13.3).
pub type GfxObjArray = Vec<Option<Arc<TriMesh>>>;

/// One drawable piece of a static: a GfxObj mesh, its placement as a
/// `Position` (the owner's cell + a BLOCK-LOCAL frame), and the draw-time
/// model scale (objects.md §3.8 — applied at the device matrix, never baked
/// into the vertex buffer).
#[derive(Debug, Clone)]
pub struct DrawablePart {
    pub gfx: DataId,
    /// The part frame the cell registration reads (`physics/collision.md` §3.8.1, A·R415;
    /// item ST3): `CPhysicsPart::pos` — the draw's own scaled composition
    /// `objectFrame ∘ (scale ⊙ AFrame.origin, AFrame.quat)`, read with the UNSCALED box and
    /// sphere sizes. A scenery static registers BEFORE its scale is set (`world/scenery.md`
    /// §3.7 step 5; `SetScaleInternal` re-composes no part), so [`MeshCache::instantiate_static`]
    /// composes its at scale 1. Equal to [`Self::frame`] for anything placed unscaled.
    pub reg_frame: Frame,
    /// The cell whose landblock [`Self::frame`]'s origin is measured from —
    /// the owner's [`StaticPlacement::cell`].
    pub cell: u32,
    /// The part's frame, block-local: `combine(placement.frame, part frame)`.
    pub frame: Frame,
    pub scale: [f32; 3],
    pub mesh: Arc<TriMesh>,
    /// The part's LOD table, when its GfxObj declares one (`dat/gfxobj.md`
    /// §3.2 flags bit 3) — `world/envcell.md` §3.13.
    ///
    /// **It decides visibility, not just detail.** `CPhysicsPart::Draw` returns
    /// at `gfxobj[deg_level] == NULL` before its first draw call, and eleven
    /// retail meshes carry a table that can never select anything else — which
    /// is 153,793 of the 597,863 EnvCell static placements in the 2015 set.
    /// The DRAW path asks [`ac_dat::DegradeInfo::is_hidden_at`]; **nothing on
    /// the collision path may**, because six of those eleven meshes carry a
    /// physics section and their polygons are solid in retail (§3.13.3).
    ///
    /// `None` is "this mesh has no table", which draws at every distance.
    pub degrade: Option<Arc<DegradeInfo>>,
    /// `CPhysicsPart::gfxobj[]` — what `LoadGfxObjArray` builds from
    /// [`Self::degrade`] (`world/envcell.md` §3.13.3): one slot per table
    /// entry, in table order, `None` where the entry names DID 0. Each level's
    /// GfxObj is its own record with its own built mesh (`world/objects.md`
    /// §3.8), so the per-frame level switch is a pointer change, never a
    /// build. Empty when the part has no table — its one mesh is
    /// [`Self::mesh`].
    pub lods: GfxObjArray,
    /// `CGfxObj::sort_center` (`dat/gfxobj.md` §3.2 item 8), in the mesh's own
    /// space — **the point the viewer distance is measured TO**
    /// (`world/envcell.md` §3.13.2.1(a): scaled by the part's `gfxobj_scale`,
    /// then transformed by the part's own frame). Carried on the part because
    /// only the part knows its frame and its scale; the draw side does the
    /// arithmetic.
    pub sort_center: [f32; 3],
    /// `CGfxObj::gfx_bound_box` (`world/objects.md` §3.9 finding 1): the AABB
    /// over EVERY vertex of the record, unscaled — what
    /// `CPhysicsPart::GetBoundingBox` returns, and what `physics/collision.md`
    /// §3.8.1(e)'s box arm re-fits through the part's frame.
    pub bbox: ([f32; 3], [f32; 3]),
    /// `CGfxObj::physics_sphere`'s radius — the physics BSP root's sphere —
    /// when the record has a physics section; §3.8.1(e)'s `Always2D` arm reads
    /// it before the drawing sphere.
    pub physics_radius: Option<f32>,
    /// Whether the record carries a physics BSP: `CacheHasPhysicsBSP` raises
    /// the object's `HAS_PHYSICS_BSP_PS` iff some part's GfxObj does
    /// (§3.8.1(b)).
    pub has_physics_bsp: bool,
    /// `CGfxObj::physics_sphere` (centre, radius — the physics BSP root's
    /// sphere, mesh space) and `CGfxObj::drawing_sphere` (the drawing BSP
    /// root's): `physics/collision.md` §3.8.1(d′) point 1 tests the first,
    /// else the second, and skips a part with neither.
    pub physics_sphere: Option<([f32; 3], f32)>,
    pub drawing_sphere: Option<([f32; 3], f32)>,
    /// **Item ST6 — the part's GfxObj record's physics section** (`physics_bsp`,
    /// `collision.md` §3.9), the GFXOBJ store's own copy; `None` when the record has
    /// none. The ONE part array (`world/objects.md` §3.6): the draw, the registration
    /// and the collision all read this part.
    pub geom: Option<Arc<crate::physgeom::PartGeom>>,
}

/// One placed light source (`render/lighting.md` §3.1: a Setup's LIGHTINFOs
/// are cloned into the world composed with the owner's placement —
/// `CPartArray::InitLights`). GfxObj/building statics carry none.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockLight {
    /// LightType: 0 point, 1 distant, 2 spot — every retail DAT light is
    /// POINT (`dat/setup.md` §3.6).
    pub light_type: u32,
    /// The cell whose landblock [`Self::frame`]'s origin is measured from —
    /// the owner's. `Render::insert_light` is the render path's second
    /// `get_block_offset` caller (`camera.md` §3.13.6): a light is placed by
    /// the same block-delta arithmetic as geometry, never by an absolute.
    pub cell: u32,
    /// The light's frame, block-local: `combine(owner placement, light offset)`.
    pub frame: Frame,
    /// Channels already unpacked /255 (setup.md §3.6) — 8-bit quantised, the
    /// same values `insert_light`'s quantisation law produces (lighting.md
    /// §3.2).
    pub color: [f32; 3],
    pub intensity: f32,
    pub falloff: f32,
}

/// One instantiated LBI static: its placement plus its drawable parts — one
/// for a GfxObj/building, one per Setup part — and its placed lights.
#[derive(Debug, Clone)]
pub struct StaticInstance {
    pub placement: StaticPlacement,
    pub parts: Vec<DrawablePart>,
    pub lights: Vec<BlockLight>,
    /// The Setup's cylspheres (`dat/setup.md` §3.5), in the object's own
    /// frame; empty for a GfxObj or a building. §3.8.1(b)'s arm for a static
    /// with no physics BSP and at least one.
    pub cylspheres: Vec<ac_dat::setup::CylSphere>,
    /// The uniform object scale the instance was placed with (`scenery.md`
    /// §3.7 step 5); `[1, 1, 1]` for an LBI static.
    pub scale: [f32; 3],
    /// The LAND cells this static is registered in (`physics/collision.md`
    /// §3.8.1, [`crate::registration::static_cells`]), filled by
    /// [`load_block`]; empty for anything that is not a landblock static.
    /// This is the CELLARRAY's ids — resident or not.
    pub land_cells: Vec<u32>,
    /// One shadow per [`Self::land_cells`] entry, in the same order: the live
    /// cell, or `None` where the lookup refused the id (a block not resident
    /// or not at full detail, `cells.md` §3.10(i)) or that cell has since
    /// released it. The draw files the static under the `Some`s only.
    pub shadows: Vec<Option<u32>>,
}

impl LoadedBlock {
    /// **Item HH12c — the EXACT identity a landscape piece is a function of.**
    /// A worker composes a piece from ITS copy of a block (its own
    /// `update_loadpoint` on a snapshot of the table); the crossing frame
    /// composes the same block itself. The two blocks carry different
    /// `load_id` / `registration` counters (process-global, bumped per call),
    /// so the swap compares CONTENT — everything `compose_piece`, the bake
    /// and the building compose read: the record, the LOD band, the terrain
    /// lattice, every static's placement, scale, parts, land cells and
    /// shadows, the block's lights and its buildings' portal arrays. A part's
    /// mesh is a pure function of its GfxObj DID and is not compared.
    pub fn same_compose_inputs(&self, other: &LoadedBlock) -> bool {
        self.did == other.did
            && self.detail == other.detail
            && self.statics_init == other.statics_init
            && self.terrain == other.terrain
            && self.lights == other.lights
            && self.statics.len() == other.statics.len()
            && self.statics.iter().zip(&other.statics).all(|(a, b)| {
                a.placement == b.placement
                    && a.scale == b.scale
                    && a.land_cells == b.land_cells
                    && a.shadows == b.shadows
                    && a.lights == b.lights
                    && a.parts.len() == b.parts.len()
                    && a.parts.iter().zip(&b.parts).all(|(p, q)| {
                        p.gfx == q.gfx
                            && p.cell == q.cell
                            && p.frame == q.frame
                            && p.scale == q.scale
                    })
            })
            && self.buildings.len() == other.buildings.len()
            && self.buildings.iter().zip(&other.buildings).all(|(a, b)| {
                a.did == b.did && a.cell == b.cell && a.frame == b.frame && a.portals == b.portals
            })
            && self.building_slots == other.building_slots
            && self.static_env_cells == other.static_env_cells
    }

    /// **Item BLD1** — whether `buildings[i]` is the building its sort cell's
    /// `+0xF8` slot holds ([`Self::building_slots`]): the one `DrawSortCell` →
    /// `DrawBuilding` draws, `CSortCell::find_collisions` / `find_transit_cells`
    /// reach, and `has_building` answers for. False for a building that lost its
    /// cell to an earlier one (one whose origin projects off the block is not in
    /// [`Self::buildings`] at all — item U189).
    pub fn holds_slot(&self, i: usize) -> bool {
        self.buildings
            .get(i)
            .is_some_and(|b| self.building_slots.get(&b.sort_cell) == Some(&i))
    }
}

/// One building's `CBldPortal` array, held with the building's world frame.
///
/// `dat/landblock.md` §3.6 has parsed this array byte-exact since 1.8 — the
/// flags with their **inverted** `portal_side` bit, the other-cell low word,
/// `other_portal_id`, and the stab list — and until now the block loader threw
/// it away with the rest of the `LandBlockInfo`. Two consumers need it and
/// both index the *same* array the same way (`world/portals.md` §5.4): the
/// drawing-side portal walk resolves a `PORT` node's `portal_index` into
/// `PView::outdoor_portal_list`, which `DrawBuilding` sets to exactly this
/// array; and `collision.md` §3.12(e)'s `find_building_transit_cells` walks it
/// for the out→in door. Held, not walked — neither of those is implemented
/// here.
#[derive(Debug, Clone)]
pub struct BuildingPortals {
    /// The building's GfxObj DID.
    pub did: DataId,
    /// The building's cell (its landblock) and block-local placement frame
    /// (§3.6 — the same `Position` its [`StaticPlacement`] carries).
    pub cell: u32,
    pub frame: Frame,
    /// `PView::outdoor_portal_list`, in record order. **The order is
    /// load-bearing**: it is what `portal_index` indexes.
    pub portals: Vec<BldPortal>,
    /// **Item BLD1** — `CPhysicsObj::set_cell_id`'s id: the SORT cell
    /// `CLandBlock::init_buildings` gave the building (`world/scenery.md` §3.4
    /// step 6, `physics/collision.md` §3.8.1(f)) — `adjust_to_outside` on the
    /// building frame's ORIGIN, one land cell of THIS block
    /// ([`building_sort_cell`]). Set for every building, whether or not it won its
    /// cell's slot ([`LoadedBlock::building_slots`]); a building whose origin
    /// projects to no cell of the block is destroyed and is not held (item U189).
    pub sort_cell: u32,
}

/// One loaded outdoor block: terrain in block-local coordinates, every LBI
/// static instantiated as a block-local `Position` (the block's id + the
/// record's frame), every static's placed lights flattened (LBI order — the
/// world-list insertion order `render/lighting.md` §3.2 sorts from), and every
/// building's portal array. It carries NO world origin: the render path relates
/// this block to the viewer's by `get_block_offset` at draw time and by nothing
/// else (`camera.md` §3.13.1 item 15).
#[derive(Debug, Clone)]
pub struct LoadedBlock {
    pub did: DataId,
    /// Which LOAD this block came from — fresh per [`load_block`], monotonic
    /// for the process, and copied by a clone (a band relabel keeps it). A
    /// consumer that composed something from this block keys it on this, so a
    /// block the table regenerated (`cells.md` §3.8 step 4: a slot whose LOD
    /// band changed and gained its statics) is told apart from one it merely
    /// relabelled or shifted in place (item HH3c).
    pub load_id: u64,
    /// **Item BC1** — which LATTICE the terrain's vertex positions are: moved by
    /// `generate`'s direction-only arm (`cells.md` §3.8.1(a)), which rewrites the
    /// vertices in place and leaves [`Self::load_id`] — the mesh, its polygons, its
    /// UVs, its lighting — as it was. A consumer holding the block's terrain rewrites
    /// its positions when this moves, and nothing else.
    pub lattice: u64,
    /// The LandBlock record, as parsed — what `generate` rebuilds the mesh
    /// from on a band change (`cells.md` §3.10(h)), without a second fetch.
    pub land: LandBlock,
    /// The terrain at [`Self::detail`]'s grid (`cells.md` §3.10).
    pub terrain: TerrainMesh,
    /// The LandBlockInfo statics, then the generated scenery — ONE list, in
    /// that order (`world/scenery.md` §3.7 step 6).
    pub statics: Vec<StaticInstance>,
    /// Where the scenery starts in [`LoadedBlock::statics`] — retail's
    /// `lbi->num_objects` boundary, and the one §3.7's
    /// `adjust_scene_obj_height` walks from.
    pub statics_from_lbi: usize,
    /// What the generator did on this block: the objects it placed and a tally
    /// of every rejection by reason. Empty on a block below full detail, which
    /// is not the same as a block whose scenery was all rejected — the
    /// `vertices_without_scene` count tells the two apart.
    pub scenery: SceneryReport,
    /// The LOD band this block was built at (`cells.md` §3.8). Held because it
    /// is what decides whether the block has statics at all, and a caller that
    /// re-reads it should not have to recompute it from the load point.
    pub detail: BlockDetail,
    pub lights: Vec<BlockLight>,
    /// The buildings' `CBldPortal` arrays, in LBI building order — so
    /// `buildings[i]` is the `i`-th [`StaticKind::Building`] in
    /// [`Self::statics`] (the two lists are written by one arm and lose the same
    /// building). **Item U189:** a building whose origin projects to no cell of
    /// the block is in neither (`world/scenery.md` §3.4 step 6: destroyed), so
    /// `i` is NOT the `LandBlockInfo` record index where the LBI holds one.
    /// Empty for a block with no buildings, which is most of them.
    pub buildings: Vec<BuildingPortals>,
    /// **Item BLD1** — `CSortCell::add_building`'s `+0xF8` slots (`world/scenery.md`
    /// §3.4 step 6, A·R381): sort cell id → index into [`Self::buildings`]. A
    /// building is stored **only into an EMPTY slot**, in `init_buildings` order
    /// (`buildings`' record order), so the FIRST building whose origin projects to
    /// a cell holds it; a later one into a full slot is built, `set_cell_id`'d
    /// ([`BuildingPortals::sort_cell`]) and its stab list merged, but is in no
    /// slot — `render/pipeline.md` §3.10.9 W12 draws "the cell's building (0 or
    /// 1)", `physics/collision.md` §3.9 / §3.12(e) collide with and enter the
    /// cell's own building, so the dropped one is drawn nowhere, collides with
    /// nothing and is entered through nothing. `has_building` is "a key here".
    /// Cleared with the buildings (`destroy_buildings`, [`notify_change_size`]).
    /// Shipped data has no cell with two buildings
    /// (`docs/audits/2026-10-06-item-bld1-census.md`).
    pub building_slots: BTreeMap<u32, usize>,
    /// `init_static_objs` has run its first-load arm on this block and
    /// `notify_change_size` has not since destroyed what it made — retail's
    /// `num_static_objects != 0 || buildings != NULL` (`cells.md` §3.10(i)).
    pub statics_init: bool,
    /// **Item HH13b** — the generation of [`Self::statics`]: moves ONLY when
    /// the list is built (`init_static_objs`, the first-load arm) or destroyed
    /// (`notify_change_size`, the block leaving the core). A static's object is
    /// `makeObject`'d at the first and `leave_world`'d at the second and
    /// nothing else touches it (`world/crossing.md` §1.4/§1.5, `cells.md`
    /// §3.10(h) step 5) — so a consumer whose entry IS the object (the
    /// static-animating list, `render/particles.md` §3.1) keys on this, not
    /// on [`Self::load_id`], which an LOD `generate` also moves.
    pub statics_gen: u64,
    /// Which REGISTRATION the statics' shadows are: fresh whenever a shadow
    /// changes (a grab's re-registration, a neighbour's cells released), so a
    /// consumer that filed the statics by cell re-files them.
    pub registration: u64,
    /// **Item LV1** — `CLandBlock::get_land_limits` (`world/cells.md`
    /// §3.8.2(j)), run per `generate`: `Land_Height_Table[min] − 1.0`.
    pub min_zval: f32,
    /// `Land_Height_Table[max] + max_object_height` (200.0).
    pub max_zval: f32,
    /// **Item BP1 — the block's PHYSICS face** (`world/cells.md` §3.8.1, A·R434: ONE
    /// `CLandBlock`): its collision surface (the 64 cells' polygons and water, its statics'
    /// parts and their cells) and its stablist. Made with the statics (the full-detail
    /// first load — [`crate::lscape::LScape`] builds it in the same `update_loadpoint`),
    /// destroyed with them by `notify_change_size` (step 10), kept through the park and
    /// taken back with the record, gone with it at the LAND_BLOCK eviction. `None` below
    /// full detail.
    pub physics: Option<Arc<PhysicsFace>>,
    /// **Item DOOR3 — the INTERIOR half of each static's CELLARRAY** (`physics/collision.md`
    /// §3.8.1(d″), A·R493): static index → the EnvCell ids its `calc_cross_cells_static`
    /// reached through a building's doorway (the land cells' building arm, (d), and the
    /// interior walk after it, (d′)), in ADD order. The land half is
    /// [`StaticInstance::land_cells`]. Written by the physics residency
    /// (`acre::residency`) once the core's stablist cells are in the visible table —
    /// (d″) step 1's order — never by the block load, which runs before them; a static
    /// reaching no room has no entry. Cleared with the statics.
    pub static_env_cells: BTreeMap<usize, Vec<u32>>,
}

/// **Item BP1** — what the physics surface files for one block (`world/cells.md`
/// §3.8.1 (a): the parked record keeps its `static_objects`, its buildings and its
/// stablist).
#[derive(Debug, Clone)]
pub struct PhysicsFace {
    pub collision: crate::collide::BlockCollision,
    /// The block's stablist — the interior cells its buildings see
    /// (`buildings::building_view_cells`), grabbed while the block is in the core.
    pub stablist: Vec<u32>,
}

/// The three answers one GfxObj record carries that a placed part needs: its
/// built mesh, its LOD table if it declares one, and the `sort_center`
/// `world/envcell.md` §3.13.2.1(a) measures the viewer distance to.
///
/// One struct rather than a tuple because they are three answers off one
/// record, and the record is parsed once for all three.
struct LoadedGfx {
    mesh: Arc<TriMesh>,
    degrade: Option<Arc<DegradeInfo>>,
    sort_center: [f32; 3],
    bounds: GfxBounds,
    physics: Option<Arc<crate::physgeom::PartGeom>>,
}

/// The three facts `physics/collision.md` §3.8.1's registration reads off a
/// GfxObj record: its all-vertex box, its physics sphere's radius, and whether
/// it has a physics BSP.
/// A GfxObj sphere as the record carries it: `(centre, radius)`, or none.
pub type GfxSphere = Option<([f32; 3], f32)>;

#[derive(Debug, Clone, Copy)]
struct GfxBounds {
    bbox: ([f32; 3], [f32; 3]),
    physics_radius: Option<f32>,
    has_physics_bsp: bool,
    physics_sphere: Option<([f32; 3], f32)>,
    drawing_sphere: Option<([f32; 3], f32)>,
}

/// **The GFXOBJ record as this client keeps it** (`world/objects.md` §3.8):
/// the built mesh (`constructed_mesh`, built at load), the LOD table, the
/// `sort_center`, the registration's three facts and the physics section —
/// one record, read from the DAT once. The record's link count ([`Held`]) is
/// its holders' `Arc`s: every `DrawablePart` that draws it holds the mesh,
/// every part array that collides with it holds the physics (item ST5).
struct GfxRecord {
    /// **Item ST5** — §3.8: *"A build that fails falls straight through into
    /// `use_built_mesh = 0`"* — the RECORD still loads (a physics-only GfxObj
    /// has no drawing section and still collides). The draw side's accessors
    /// answer the failed build's error exactly as before.
    mesh: Result<Arc<TriMesh>, crate::mesh::MeshError>,
    /// The LOD table, `None` when the record declares none. Eleven meshes
    /// carry the never-draw table and 153,793 EnvCell placements point at
    /// them, so this is a handful of records shared by a quarter of the world.
    degrade: Option<Arc<DegradeInfo>>,
    /// A declared LOD table that did not resolve — the draw side's accessors
    /// answer it as [`WorldError::MissingDid`], as before ST5 (a missing table
    /// must never make a never-draw mesh draw); the physics reads ignore it.
    degrade_missing: Option<DataId>,
    /// `CGfxObj::sort_center`, the point `world/envcell.md` §3.13.2.1(a)
    /// measures the viewer distance TO.
    sort_center: [f32; 3],
    bounds: GfxBounds,
    /// **Item ST5** — the record's physics section (`CGfxObj::physics_bsp`,
    /// `+0x78`; `physics/collision.md` §3.9's BSP arm), `None` when it carries
    /// none: built once at load and shared by every part that collides with it.
    physics: Option<Arc<crate::physgeom::PartGeom>>,
    /// `CPhysicsPart::Always2D` (`collision.md` §3.8.1(e), A·R126): the LOD
    /// table's level 0 mode is not 1.
    always_2d: bool,
    /// **Item ST7** — the record's DRAWING polygons and drawing sphere as the pick
    /// reads them (`render/pipeline.md` §3.9.5): the record's own, built with it at
    /// load (`world/objects.md` §3.8.0 — one GFXOBJ store, every reader reads the
    /// record). Until ST7 a `PickCache` kept a second copy per GfxObj beside the store.
    pick: Arc<crate::pick::PickGeom>,
}

impl Held for GfxRecord {
    fn held(&self) -> bool {
        self.mesh.as_ref().is_ok_and(|m| m.held())
            || self.physics.as_ref().is_some_and(|p| p.held())
            || self.pick.held()
    }
}

/// **The GFXOBJ `DBOCache`** (`world/objects.md` §3.8.0, item PF8): builds a
/// GfxObj's mesh at load and shares it across instances — a GfxObj shared by
/// many objects builds one mesh (§3.8) — and keeps the record for as long as
/// any part holds it, then on the type's free list (ideal 100 / max 144 …
/// `GFXOBJ` 100 / 200), destroyed oldest first by the frame's `use_time` once
/// 30 s old, or at once past the maximum. Before PF8 this was four maps that
/// only grew: every GfxObj ever seen stayed for the life of the process.
pub struct MeshCache {
    records: ArcCache<GfxRecord>,
    /// **Item CR3 — the SETUP `DBOCache`** (`objects.md` §3.8.0, ideal 25 /
    /// max 100), beside the GFXOBJ one: `makeObject`'s part array takes its
    /// Setup through `DBObj::Get` — *"an in-memory hit for a record any live
    /// object already uses"* (`crossing.md` §1.5 step 15) — so the grab's
    /// scenery (766–1,202 objects a crossing over a handful of Setups) parses
    /// each distinct record ONCE. Before CR3 `instantiate_scaled_at` read the
    /// Setup from the DAT per object (1,575–2,429 reads a crossing, 88 % of
    /// the grab in FP6's profile) while the draw thread's per-frame readers
    /// had their own store on `Dats` (HH13c); this is that store, moved here
    /// so the one body that instantiates a Setup owns it.
    setups: RecordCache<SetupModel>,
    /// **Item MM4** — the DEGRADEINFO store (`world/memory.md` §3.2 S1: 80 / 200): one
    /// `GfxObjDegradeInfo` record per DID, linked by every GfxObj record that declares it.
    degrades: ArcCache<Arc<DegradeInfo>>,
    /// **Item MM4** — the ANIM store (S1: 20 / 80): linked by every sequence / static-anim
    /// entry that holds the `Arc`.
    anims: ArcCache<Arc<ac_dat::animation::Animation>>,
    /// **Item MM4** — the MTABLE store (S1: 3 / 15).
    mtables: ArcCache<Arc<ac_dat::motion::MotionTable>>,
    /// **Item MM4** — the SCENE store (S1: 25 / 100): the scenery generator's records,
    /// held only while a block's generation runs, then parked.
    scenes: ArcCache<Arc<Scene>>,
    /// The resident dynamics' links on their Setups (`CPartArray::CreateSetup`'s
    /// `DBObj::Get`, released with the part array) — [`MeshCache::link_setups`].
    setup_links: Links,
}

impl Default for MeshCache {
    fn default() -> Self {
        MeshCache {
            records: ArcCache::new(crate::dbocache::GFXOBJ),
            setups: RecordCache::new(crate::dbocache::SETUP),
            degrades: ArcCache::new(crate::dbocache::DEGRADEINFO),
            anims: ArcCache::new(crate::dbocache::ANIM),
            mtables: ArcCache::new(crate::dbocache::MTABLE),
            scenes: ArcCache::new(crate::dbocache::SCENE),
            setup_links: Links::default(),
        }
    }
}

impl MeshCache {
    pub fn new() -> Self {
        Self::default()
    }

    // ---- item CR3: the SETUP store ---------------------------------------

    /// A Setup record through the SETUP `DBOCache`: a hash hit for a record
    /// in memory, ONE DAT read otherwise — `DBObj::Get` + `Release` inside
    /// the call (the transient shape). Every reader of a Setup — the grab's
    /// instantiate, the shadow list, the dynamics tick — takes this, never
    /// `portal.setup(..)`.
    pub fn setup<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<Arc<SetupModel>>, WorldError> {
        self.setups.get(did.raw(), || portal.setup(did))
    }

    /// The resident dynamics' links on their Setups, brought to `wanted`
    /// (one per object): `CPartArray::CreateSetup`'s `Get` for every object
    /// that entered, its destructor's `Release` for every one that left —
    /// a linked record never reaches the free list (§3.8.0). Answers
    /// `(links gained, links dropped)`.
    pub fn link_setups<P: PortalSource>(
        &mut self,
        portal: &mut P,
        wanted: impl IntoIterator<Item = u32>,
    ) -> (usize, usize) {
        self.setup_links
            .retarget(&mut self.setups, wanted, |d| portal.setup(DataId::new(d)))
            .unwrap_or((0, 0))
    }

    /// The SETUP cache itself, for a gate's witness (parked order, links).
    pub fn setup_cache(&self) -> &RecordCache<SetupModel> {
        &self.setups
    }

    /// Distinct Setups the resident dynamics hold links on.
    pub fn setup_links_len(&self) -> usize {
        self.setup_links.len()
    }

    /// `DBOCache::UseTime` for the SETUP cache (§3.8.0): at most one record
    /// destroyed per call. Answers the record destroyed.
    pub fn setups_use_time(&mut self, now: f64) -> Option<u32> {
        self.setups.use_time(now)
    }

    /// How many records are in memory (held + parked).
    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// `(in memory, parked on the free list, hits, misses, destroyed)` — the
    /// crossing line's census (item PF8).
    pub fn census(&self) -> (usize, usize, u64, u64, u64) {
        (
            self.records.len(),
            self.records.free_len(),
            self.records.hits,
            self.records.misses,
            self.records.destroyed,
        )
    }

    /// The end-of-frame release scan (`dbocache::ArcCache::park_released`,
    /// item PF8): every record whose last part dropped this frame is parked at
    /// `now`. Answers `(parked, destroyed by the maximum arm)`.
    pub fn park_released(&mut self, now: f64) -> (usize, Vec<u32>) {
        let (n, mut gone) = self.records.park_released(now);
        // Item MM4: the DEGRADEINFO, ANIM, MTABLE and SCENE stores, the same scan.
        let mut total = n;
        for (k, d) in [
            self.degrades.park_released(now),
            self.anims.park_released(now),
            self.mtables.park_released(now),
            self.scenes.park_released(now),
        ] {
            total += k;
            gone.extend(d);
        }
        (total, gone)
    }

    /// `DBOCache::UseTime` for the GFXOBJ cache (§3.8.0): at most one record
    /// destroyed per call, the oldest free one past the ideal and 30 s. Item MM4: the
    /// DEGRADEINFO, ANIM, MTABLE and SCENE caches take their one call each too (one per
    /// TYPE per frame); the answer is the GFXOBJ one's.
    pub fn use_time(&mut self, now: f64) -> Option<u32> {
        let g = self.records.use_time(now);
        self.degrades.use_time(now);
        self.anims.use_time(now);
        self.mtables.use_time(now);
        self.scenes.use_time(now);
        g
    }

    /// **Item MM4 — `DBObj::Get` on the ANIM store** (S1 20 / 80): a hash hit for a record
    /// in memory, else one DAT read. `None` when the portal has no such record (nothing is
    /// cached for a miss).
    pub fn animation<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<Arc<ac_dat::animation::Animation>>, WorldError> {
        Ok(self
            .anims
            .get_or_load(
                did.raw(),
                || -> Result<Option<Arc<ac_dat::animation::Animation>>, WorldError> {
                    Ok(portal.animation(did)?.map(Arc::new))
                },
            )?
            .map(Arc::clone))
    }

    /// **Item MM4 — `DBObj::Get` on the MTABLE store** (S1 3 / 15).
    pub fn motion_table<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<Arc<ac_dat::motion::MotionTable>>, WorldError> {
        Ok(self
            .mtables
            .get_or_load(
                did.raw(),
                || -> Result<Option<Arc<ac_dat::motion::MotionTable>>, WorldError> {
                    Ok(portal.motion_table(did)?.map(Arc::new))
                },
            )?
            .map(Arc::clone))
    }

    /// **Item MM4 — `DBObj::Get` on the SCENE store** (S1 25 / 100).
    pub fn scene<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<Arc<Scene>>, WorldError> {
        Ok(self
            .scenes
            .get_or_load(did.raw(), || -> Result<Option<Arc<Scene>>, WorldError> {
                Ok(portal.scene(did)?.map(Arc::new))
            })?
            .map(Arc::clone))
    }

    /// The four stores' `(in memory, parked)` for the census line (item MM4).
    pub fn record_stores_census(&self) -> [(usize, usize); 4] {
        [
            (self.degrades.len(), self.degrades.parked().len()),
            (self.anims.len(), self.anims.parked().len()),
            (self.mtables.len(), self.mtables.parked().len()),
            (self.scenes.len(), self.scenes.parked().len()),
        ]
    }

    /// Whether the record for `did` is in memory (held or parked).
    pub fn holds(&self, did: DataId) -> bool {
        self.records.holds(did.raw())
    }

    /// The built mesh for a GfxObj DID; [`WorldError::MissingDid`] when the
    /// portal has no such record.
    pub fn mesh<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Arc<TriMesh>, WorldError> {
        Ok(self.load(portal, did)?.mesh)
    }

    /// The LOD table a GfxObj declares (`dat/gfxobj.md` §3.2 flags bit 3), or
    /// `None` when it declares none — `world/envcell.md` §3.13.1.
    ///
    /// A declared table that does not resolve is an error and not a `None`: a
    /// missing record would make a never-draw mesh draw, which is the one
    /// failure this whole path exists to prevent.
    pub fn degrade<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<Arc<DegradeInfo>>, WorldError> {
        Ok(self.load(portal, did)?.degrade)
    }

    /// A GfxObj's physics sphere and drawing sphere (centre, radius) off the cache
    /// (`physics/collision.md` §3.8.1(d) step 2 reads the part's GfxObj physics sphere —
    /// else its drawing sphere — for the building transit; item BW2). One cached load,
    /// like every other accessor.
    pub fn gfx_spheres<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Option<(GfxSphere, GfxSphere)> {
        self.load(portal, did)
            .ok()
            .map(|l| (l.bounds.physics_sphere, l.bounds.drawing_sphere))
    }

    /// Parse one GfxObj **once** and fill both caches from it.
    ///
    /// The mesh and the LOD table are two answers off the same record, and the
    /// obvious shape — one accessor each, each parsing the record — doubles the
    /// GfxObj parsing of every block load. They share a load for that reason,
    /// not because they are related.
    ///
    /// The DRAW side's view of the record: a record whose declared LOD table did
    /// not resolve, or whose mesh build failed, answers that error here exactly as
    /// it did before item ST5 kept such a record in the store.
    fn load<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<LoadedGfx, WorldError> {
        let rec = self
            .record(portal, did)?
            .ok_or(WorldError::MissingDid(did))?;
        if let Some(dd) = rec.degrade_missing {
            return Err(WorldError::MissingDid(dd));
        }
        Ok(LoadedGfx {
            mesh: rec.mesh.clone()?,
            degrade: rec.degrade.clone(),
            sort_center: rec.sort_center,
            bounds: rec.bounds,
            physics: rec.physics.clone(),
        })
    }

    /// `DBObj::Get` on the GFXOBJ store (item PF8): a hash hit for a record in
    /// memory — held or parked (a parked one leaves the free list here) — else
    /// ONE DAT read and the record built at load (`CGfxObj::InitLoad`, §3.8: the
    /// mesh, and — item ST5 — the physics section). `None` when the DAT has no
    /// such record.
    fn record<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<&GfxRecord>, WorldError> {
        let degrades = &mut self.degrades;
        self.records
            .get_or_load(did.raw(), || -> Result<Option<GfxRecord>, WorldError> {
                let Some(g) = portal.gfxobj(did)? else {
                    return Ok(None);
                };
                // Item MM4: the DEGRADEINFO record off its own store (S1 80 / 200) — one
                // copy however many GfxObjs declare it; the GfxObj's `Arc` is its link.
                let (table, degrade_missing) = match g.degrade {
                    Some(dd) => match degrades.get_or_load(
                        dd.raw(),
                        || -> Result<Option<Arc<DegradeInfo>>, WorldError> {
                            Ok(portal.degrade(dd)?.map(Arc::new))
                        },
                    )? {
                        Some(t) => (Some(Arc::clone(t)), None),
                        None => (None, Some(dd)),
                    },
                    None => (None, None),
                };
                let bounds = GfxBounds {
                    bbox: g.bound_box(),
                    physics_radius: g
                        .physics
                        .as_ref()
                        .and_then(|s| s.bsp.sphere())
                        .map(|s| s.radius),
                    has_physics_bsp: g.physics.is_some(),
                    physics_sphere: g
                        .physics
                        .as_ref()
                        .and_then(|s| s.bsp.sphere())
                        .map(|s| (s.center, s.radius)),
                    drawing_sphere: g
                        .drawing
                        .as_ref()
                        .and_then(|s| s.bsp.sphere())
                        .map(|s| (s.center, s.radius)),
                };
                // `CPhysicsPart::Always2D` (§3.8.1(e), A·R126): level 0's mode != 1.
                let always_2d = table
                    .as_ref()
                    .and_then(|t| t.levels.first().map(|l| l.mode != 1))
                    .unwrap_or(false);
                Ok(Some(GfxRecord {
                    mesh: build_mesh(&g).map(Arc::new),
                    degrade: table,
                    degrade_missing,
                    sort_center: g.sort_center,
                    bounds,
                    physics: crate::physgeom::part_geom(did, &g).map(Arc::new),
                    always_2d,
                    pick: Arc::new(crate::pick::PickGeom::build(&g)),
                }))
            })
    }

    // ---- item ST5: the GFXOBJ record's physics, for the part arrays ------

    /// **Item ST5** — the GfxObj's physics section off the ONE GFXOBJ store
    /// (`world/objects.md` §3.8.0; `physics/collision.md` §3.9: a part collides
    /// against its GfxObj's `physics_bsp`), `None` when the record has none or
    /// the DAT has no such record — a part without one contributes nothing to
    /// §3.9's BSP arm. The holder's `Arc` is its link on the record.
    pub fn physics<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<Arc<crate::physgeom::PartGeom>>, WorldError> {
        Ok(self.record(portal, did)?.and_then(|r| r.physics.clone()))
    }

    /// **Item ST7** — the record's pick geometry (its drawing polygons and drawing
    /// sphere, `render/pipeline.md` §3.9.5) off the ONE GFXOBJ store;
    /// [`WorldError::MissingDid`] when the DAT has no such record.
    pub fn pick_geom<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Arc<crate::pick::PickGeom>, WorldError> {
        self.record(portal, did)?
            .map(|r| r.pick.clone())
            .ok_or(WorldError::MissingDid(did))
    }

    /// **Item ST5** — what `collision.md` §3.8.1's registration reads off a
    /// GfxObj record (its box, its two radii, `Always2D`), off the one store;
    /// `None` when the DAT has no such record.
    pub fn registration<P: PortalSource>(
        &mut self,
        portal: &mut P,
        did: DataId,
    ) -> Result<Option<crate::collide::GfxReg>, WorldError> {
        Ok(self.record(portal, did)?.map(|r| crate::collide::GfxReg {
            bbox: r.bounds.bbox,
            physics_radius: r.bounds.physics_radius,
            drawing_radius: r.bounds.drawing_sphere.map(|(_, radius)| radius),
            always_2d: r.always_2d,
        }))
    }

    /// `CPhysicsPart::LoadGfxObjArray` (`world/envcell.md` §3.13.3): the part's
    /// `gfxobj[]` — one slot per entry of the GfxObj's LOD table, NULL where
    /// the entry's DID is 0 — and the `sort_center` §3.13.2.1(a) measures to,
    /// which is `gfxobj[0]`'s (level 0's record, never the selected level's).
    /// A part with no table has no array here and keeps its own record's
    /// `sort_center`.
    fn part_levels<P: PortalSource>(
        &mut self,
        portal: &mut P,
        g: &LoadedGfx,
    ) -> Result<(GfxObjArray, [f32; 3]), WorldError> {
        let Some(table) = &g.degrade else {
            return Ok((Vec::new(), g.sort_center));
        };
        let mut slots = Vec::with_capacity(table.levels.len());
        let mut sort_center = g.sort_center;
        for (i, level) in table.levels.iter().enumerate() {
            if level.is_nodraw() {
                slots.push(None);
                continue;
            }
            let l = self.load(portal, level.gfx)?;
            if i == 0 {
                sort_center = l.sort_center;
            }
            slots.push(Some(l.mesh));
        }
        Ok((slots, sort_center))
    }

    /// Instantiate one placed static as drawable parts: a GfxObj or building
    /// is its own single part; a Setup contributes one part per Setup part,
    /// each composed with the static's world frame (objects.md §3.6) and
    /// carrying its default scale (§3.8).
    pub fn instantiate<P: PortalSource>(
        &mut self,
        portal: &mut P,
        placement: &StaticPlacement,
    ) -> Result<StaticInstance, WorldError> {
        self.instantiate_at(portal, placement, 0)
    }

    /// [`MeshCache::instantiate`] with a uniform object scale — `scenery.md`
    /// §3.7 step 5's `SetScaleInternal(ScaleObj(...))`.
    ///
    /// The scale multiplies the model's own per-part default rather than
    /// replacing it, and it is carried on the part rather than baked into the
    /// vertex buffer, which is `objects.md` §3.8's draw-time model scaling.
    /// **A hand-placed LBI static never takes one** — LBI frames carry no
    /// scale — so this is the scene generator's entry point and nothing
    /// else's.
    pub fn instantiate_scaled<P: PortalSource>(
        &mut self,
        portal: &mut P,
        placement: &StaticPlacement,
        scale: f32,
    ) -> Result<StaticInstance, WorldError> {
        self.instantiate_scaled_at(portal, placement, [scale; 3], 0)
    }

    /// [`MeshCache::instantiate`] at an arbitrary placement key — retail's
    /// `SetPlacementFrame`, with its fall back to key 0 (`world/objects.md`
    /// §3.9.1). The only caller that wants anything but 0 is the examine
    /// avatar's bounding box, which is measured at
    /// [`assembly::PLACEMENT_MEASURE`] and drawn at 0.
    /// A DAT static — an LBI object, a piece of scenery, a cell static
    /// (`world/objects.md` §3.6.1, A·R158): `makeObject` → `CreateSetup` /
    /// `InitObjectEnd` install placement key **0x65**, and nothing on any of
    /// the four construction paths re-poses, so every DAT static poses at
    /// 0x65, falling back to key 0 only when its Setup lacks it
    /// (`assemble_at`'s fallback). `scale` is `ScaleObj`'s uniform value for
    /// scenery and 1 for everything else. Item PL2 (2026-09-16): before it
    /// every static posed at key 0 — 645 of the 2,657 Setups a DAT static
    /// names pose differently there (`0x02000081` by 1.77 m).
    pub fn instantiate_static<P: PortalSource>(
        &mut self,
        portal: &mut P,
        placement: &StaticPlacement,
        scale: f32,
    ) -> Result<StaticInstance, WorldError> {
        let mut inst = self.instantiate_scaled_at(
            portal,
            placement,
            [scale; 3],
            crate::assembly::PLACEMENT_MEASURE,
        )?;
        // Items ST3, ST4 — `world/scenery.md` §3.7 steps 4–5 + `collision.md` §3.8.1 (A·R418):
        // `get_land_scenes` runs `set_initial_frame` and `add_obj_to_cell` (each `SetFrame` →
        // `UpdateParts`) while `CPartArray::scale` is still `(1, 1, 1)`, then
        // `SetScaleStatic`, which writes the scale and re-composes nothing — so `part->pos`
        // keeps the SCALE-1 composition `objectFrame ∘ AFrame` (the AFrame origin never
        // scaled) for the static's life, and all three readers use it: the registration, the
        // collision and the draw (`calc_draw_frame` copies `pos`). Only the part GEOMETRY
        // carries the scale (`DrawablePart::scale`, `gfxobj_scale`). LBI and cell statics pass
        // 1.0 and are unchanged.
        if placement.kind == StaticKind::Setup {
            if let Some(s) = self.setup(portal, placement.did)? {
                let a = assemble_at(&s, crate::assembly::PLACEMENT_MEASURE)?;
                for (part, p) in inst.parts.iter_mut().zip(&a.parts) {
                    let f = combine(&placement.frame, &p.frame, [1.0; 3]);
                    part.frame = f;
                    part.reg_frame = f;
                }
            }
        }
        // **Item ST2 (U69)** — `world/objects.md` §3.6.1's exception +
        // `physics/animation.md` §3.18 item 4: a static whose Setup carries a
        // `default_anim` is built posed on FRAME 0 of it (the node is appended before
        // `SetPlacementFrame(0x65)`, and the first `SetFrame` reads `get_curr_animframe`)
        // — so its registration, its collision and everything else read off the CPU
        // instance see frame 0, not the key. A record that is missing or has no frame 0
        // keeps the key's pose (`animpose::pose`'s `Kept`).
        if placement.kind == StaticKind::Setup {
            let anim_did = self
                .setup(portal, placement.did)?
                .and_then(|s| s.default_anim);
            // Item MM4: the ANIM record off its store (S1 20 / 80), released at once (parked).
            if let Some(a) = anim_did
                .map(|d| self.animation(portal, d))
                .transpose()?
                .flatten()
            {
                let mut draw: Vec<Frame> = inst.parts.iter().map(|p| p.frame).collect();
                let mut reg: Vec<Frame> = inst.parts.iter().map(|p| p.reg_frame).collect();
                // Frame 0 is composed by the build's `SetFrame`, before the scale (item ST4).
                crate::animpose::pose(&placement.frame, &a, 0.0, [1.0; 3], &mut draw);
                crate::animpose::pose(&placement.frame, &a, 0.0, [1.0; 3], &mut reg);
                for ((p, d), r) in inst.parts.iter_mut().zip(draw).zip(reg) {
                    p.frame = d;
                    p.reg_frame = r;
                }
            }
        }
        Ok(inst)
    }

    pub fn instantiate_at<P: PortalSource>(
        &mut self,
        portal: &mut P,
        placement: &StaticPlacement,
        key: u32,
    ) -> Result<StaticInstance, WorldError> {
        self.instantiate_scaled_at(portal, placement, [1.0; 3], key)
    }

    /// The general form: the object's uniform scale AND the placement key —
    /// `CPartArray::UpdateParts`' `Frame::combine` scale overload, `part =
    /// objectFrame ∘ (arrayScale ⊙ AFrame[key].origin, AFrame[key].quat)`, the
    /// vertices × `gfxobj_scale` (`physics/collision.md` §3.10.1 (b), item GS1). A
    /// server object at scale ≠ 1 goes through here with its wire key; composing
    /// at `[1, 1, 1]` and scaling the vertices alone drew the pack `0x02000151`
    /// 0.274 m low (its key-0x65 origin 0.365 × 1.75).
    pub fn instantiate_scaled_at<P: PortalSource>(
        &mut self,
        portal: &mut P,
        placement: &StaticPlacement,
        scale: [f32; 3],
        key: u32,
    ) -> Result<StaticInstance, WorldError> {
        let mut lights = Vec::new();
        let mut cylspheres = Vec::new();
        let parts = match placement.kind {
            StaticKind::GfxObj | StaticKind::Building => {
                let g = self.load(portal, placement.did)?;
                let (lods, sort_center) = self.part_levels(portal, &g)?;
                vec![DrawablePart {
                    gfx: placement.did,
                    reg_frame: placement.frame,
                    cell: placement.cell,
                    frame: placement.frame,
                    scale,
                    mesh: g.mesh,
                    degrade: g.degrade,
                    lods,
                    sort_center,
                    bbox: g.bounds.bbox,
                    physics_radius: g.bounds.physics_radius,
                    has_physics_bsp: g.bounds.has_physics_bsp,
                    physics_sphere: g.bounds.physics_sphere,
                    drawing_sphere: g.bounds.drawing_sphere,
                    geom: g.physics,
                }]
            }
            StaticKind::Setup => {
                // Item CR3: `DBObj::Get` on the SETUP store — a hit for every
                // object after the first of its Setup (`crossing.md` §1.5
                // step 15), never a DAT read per object.
                let s = self
                    .setup(portal, placement.did)?
                    .ok_or(WorldError::MissingDid(placement.did))?;
                let a = assemble_at(&s, key)?;
                cylspheres = s.cylspheres.clone();
                let mut parts = Vec::with_capacity(a.parts.len());
                for (i, p) in a.parts.iter().enumerate() {
                    let d = s.default_scale.as_ref().map_or([1.0; 3], |sc| sc[i]);
                    let g = self.load(portal, p.gfx)?;
                    let (lods, sort_center) = self.part_levels(portal, &g)?;
                    parts.push(DrawablePart {
                        gfx: p.gfx,
                        reg_frame: combine(&placement.frame, &p.frame, scale),
                        cell: placement.cell,
                        // An LBI static is unscaled (LBI frames carry no scale)
                        // and passes [1, 1, 1]; a scene object passes
                        // `ScaleObj`'s uniform value, which composes with the
                        // part offsets AND multiplies the per-part default.
                        frame: combine(&placement.frame, &p.frame, scale),
                        scale: [d[0] * scale[0], d[1] * scale[1], d[2] * scale[2]],
                        mesh: g.mesh,
                        degrade: g.degrade,
                        lods,
                        sort_center,
                        bbox: g.bounds.bbox,
                        physics_radius: g.bounds.physics_radius,
                        has_physics_bsp: g.bounds.has_physics_bsp,
                        physics_sphere: g.bounds.physics_sphere,
                        drawing_sphere: g.bounds.drawing_sphere,
                        geom: g.physics,
                    });
                }
                // lighting.md §3.1: the setup's lights, composed with the
                // owner's placement (InitLights clones them into the cell).
                // Item FX4 — §3.2.1(d) (A·R419): `insert_light`'s two-operand
                // `Frame::combine(object frame, offset)` — the offset at SCALE 1 for
                // any scaled object; `obj_scale` touches neither it nor the falloff.
                for l in &s.lights {
                    lights.push(BlockLight {
                        light_type: l.light_type,
                        cell: placement.cell,
                        frame: combine(&placement.frame, &l.offset, [1.0; 3]),
                        color: l.rgb(),
                        intensity: l.intensity,
                        falloff: l.falloff,
                    });
                }
                parts
            }
        };
        Ok(StaticInstance {
            placement: *placement,
            parts,
            lights,
            cylspheres,
            scale,
            land_cells: Vec::new(),
            shadows: Vec::new(),
        })
    }
}

/// Load one outdoor landblock: terrain from the LandBlock record, statics
/// from the companion LandBlockInfo (when `lbi_exists` says one exists — its
/// absence then is an error, not an empty block), and — **only at full
/// detail** — the procedural scenery `world/scenery.md` generates.
///
/// `detail` is the block's LOD band ([`crate::lscape::block_detail`]). Two
/// things hang off it, and both are `scenery.md` §3.2's one gate rather than
/// two policies: `CLandBlock::init_static_objs` **returns immediately** unless
/// `side_cell_count == 8`, so a block outside the inner 3 × 3 gets neither the
/// LandBlockInfo statics nor the generator. At `cells.md` §3.8's shipped
/// radius of 8 that is 9 blocks of 289 — which is what makes a 289-block
/// landscape affordable at all.
/// A fresh [`LoadedBlock::load_id`]. Never 0.
fn next_load_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

pub fn load_block<C: CellSource, P: PortalSource>(
    cell: &mut C,
    portal: &mut P,
    region: &RegionDesc,
    block: DataId,
    cache: &mut MeshCache,
    detail: BlockDetail,
) -> Result<LoadedBlock, WorldError> {
    if cell_selector(block) != 0xFFFF || block.raw() >= 0xFFFF_0000 {
        return Err(WorldError::NotALandBlock(block));
    }
    let bytes = cell.record(block)?.ok_or(WorldError::MissingDid(block))?;
    let lb = LandBlock::parse(&bytes)?;
    let terrain = generate(&lb, region, detail)?;
    // §3.8.2(j): `get_land_limits` per `generate`.
    let (min_zval, max_zval) = crate::inview::get_land_limits(&lb, region);
    let mut out = LoadedBlock {
        load_id: next_load_id(),
        lattice: next_load_id(),
        did: block,
        land: lb,
        terrain,
        statics: Vec::new(),
        statics_from_lbi: 0,
        scenery: SceneryReport::default(),
        detail,
        lights: Vec::new(),
        buildings: Vec::new(),
        building_slots: BTreeMap::new(),
        statics_init: false,
        statics_gen: 0,
        registration: next_load_id(),
        min_zval,
        max_zval,
        physics: None,
        static_env_cells: BTreeMap::new(),
    };
    init_static_objs(&mut out, cell, portal, region, cache)?;
    Ok(out)
}

/// A fresh id from the same monotonic counter as [`LoadedBlock::load_id`] —
/// what a new [`LoadedBlock::registration`] takes.
pub fn fresh_id() -> u64 {
    next_load_id()
}

/// `CLandBlock::init_static_objs`' FIRST-LOAD arm (`scenery.md` §3.2 step 2,
/// `cells.md` §3.10(i)), with `init_buildings`: returns at once unless the
/// block is at full detail and holds nothing — the LandBlockInfo statics and
/// buildings first, then `get_land_scenes`. Each static's registration is
/// resolved against its OWN block alone here; the grab re-registers the ones
/// that reach a neighbour against the live table.
pub fn init_static_objs<C: CellSource, P: PortalSource>(
    b: &mut LoadedBlock,
    cell: &mut C,
    portal: &mut P,
    region: &RegionDesc,
    cache: &mut MeshCache,
) -> Result<(), WorldError> {
    if !b.detail.is_full() || b.statics_init {
        return Ok(());
    }
    let block = b.did;
    let detail = b.detail;
    let lb = b.land.clone();
    let terrain = b.terrain.clone();

    let mut statics = Vec::new();
    let mut buildings: Vec<BuildingPortals> = Vec::new();
    // Item BLD1: `CSortCell::add_building`'s slots, filled in this order.
    let mut building_slots: BTreeMap<u32, usize> = BTreeMap::new();
    let mut building_squares: BTreeSet<(u8, u8)> = BTreeSet::new();
    if lb.has_info() && detail.is_full() {
        let lbi_did = lb.info_did();
        let lbi_bytes = cell
            .record(lbi_did)?
            .ok_or(WorldError::MissingDid(lbi_did))?;
        let lbi = LandBlockInfo::parse(&lbi_bytes)?;
        building_squares = building_cells(&lbi);
        // `statics_placed` emits the objects and then the buildings in record
        // order, so the k-th Building placement is `lbi.buildings[k]` — both read
        // off this one record, before any building is destroyed.
        let mut lbi_building = 0usize;
        for p in statics_placed(block, &lbi) {
            // `CBuildingObj::makeBuilding` / `makeObject`: the object is built
            // first (`crossing.md` §1.5 step 13). §3.6.1: an LBI object poses at
            // 0x65 (fallback 0).
            let mut inst = cache.instantiate_static(portal, &p, 1.0)?;
            // Item BLD1: a building that lost its sort cell's slot (below).
            let mut in_slot = true;
            if p.kind == StaticKind::Building {
                let k = lbi_building;
                lbi_building += 1;
                // **Item BLD1 — `CBuildingObj::add_to_cell`** (`scenery.md` §3.4
                // step 6, `collision.md` §3.8.1(f)): the building's ONE sort
                // cell is `adjust_to_outside` on its frame's origin
                // (`set_cell_id`), and `CSortCell::add_building` stores it at
                // `+0xF8` only if that slot is EMPTY — the first building in
                // this (record) order wins.
                //
                // **Item U189** — *"A building whose origin projects to no cell of
                // the block is destroyed and marks nothing"*: built above, then
                // dropped here — before `add_to_cell` and `add_to_stablist`
                // (step 13's order), so it is in neither list, holds no slot and
                // merges no stab. Shipped data has none
                // (`docs/audits/2026-10-06-item-bld1-census.md`).
                let Some(sort_cell) = building_sort_cell(p.cell, p.frame.origin) else {
                    continue;
                };
                // §3.6's building placement is the block-local frame the portal
                // array's polygons are relative to — indexed through `get`
                // rather than `[]` because a loader over a user-supplied DAT
                // should not be able to panic on a record it mis-parsed.
                if let Some(bld) = lbi.buildings.get(k) {
                    let index = buildings.len();
                    in_slot = *building_slots.entry(sort_cell).or_insert(index) == index;
                    buildings.push(BuildingPortals {
                        did: p.did,
                        cell: p.cell,
                        frame: p.frame,
                        portals: bld.portals.clone(),
                        sort_cell,
                    });
                }
            }
            // `physics/collision.md` §3.8.1: the land cells it is registered
            // in — a rectangle for a static, one sort cell for a building.
            // Item BLD1: a building that is in no cell's `+0xF8` slot is in no
            // cell's draw list either — `DrawSortCell` reaches a building only
            // through the slot (`render/pipeline.md` §3.10.9 W12, draw-list row
            // (ii)) and `add_to_cell` adds no shadow (§3.8.1(f)). Built and kept,
            // registered nowhere.
            inst.land_cells = if in_slot {
                crate::registration::static_cells(&inst)
            } else {
                Vec::new()
            };
            statics.push(inst);
        }
    }

    // `scenery.md` §3.2 step 2: the LBI statics are placed FIRST, then — under
    // the same full-detail gate — `get_land_scenes`. The scene objects occupy
    // indices `>= lbi->num_objects` in the one static list, which is how
    // §3.7's height fix-up finds them again; `statics_from_lbi` is that
    // boundary. There is no scenery list and no scenery pass: from here a
    // generated tree is indistinguishable from a hand-placed one.
    let statics_from_lbi = statics.len();
    let mut scenery = SceneryReport::default();
    // § 3.7 step 1: how many generated objects named a model this archive
    // could not build. Counted rather than swallowed — a block whose whole
    // forest is unresolved should be visible in a log, not silently bare.
    let mut scenery_unresolved = 0usize;
    if detail.is_full() {
        // Item MM4: the Scene records off the SCENE store (S1 25 / 100), not re-read per block.
        let mut scenes = CachedScenes { cache, portal };
        scenery = get_land_scenes(&lb, &terrain, region, &mut scenes, &building_squares)?;
        for o in &scenery.objects {
            let p = StaticPlacement {
                did: o.did,
                kind: if divine_type(o.did) == DB_TYPE_SETUP {
                    StaticKind::Setup
                } else {
                    StaticKind::GfxObj
                },
                cell: block.raw(),
                frame: o.frame,
            };
            // §3.7 step 5: `SetScaleInternal(ScaleObj(...))`. The scale is
            // uniform and multiplies the model's own per-part default, exactly
            // as `objects.md` §3.8's draw-time model scaling composes — it is
            // never baked into a vertex buffer.
            //
            // §3.7 step 1: **`makeObject` returning null is "nothing", not an
            // error.** A `MissingDid` here is a Scene naming a model this
            // archive does not hold, and retail simply places nothing; letting
            // it propagate would take the whole landblock down — a hillside
            // with no ground on it because one tree was missing. Every OTHER
            // error is a record that failed to PARSE, which is a corrupt
            // archive and stays loud.
            // §3.6.1: scenery poses at 0x65 too — `get_land_scenes` reaches the
            // same `makeObject`.
            let mut inst = match cache.instantiate_static(portal, &p, o.scale) {
                Ok(i) => i,
                Err(WorldError::MissingDid(_)) => {
                    scenery_unresolved += 1;
                    continue;
                }
                Err(e) => return Err(e),
            };
            // A model that resolves but builds no geometry is the same answer
            // one step later.
            if inst.parts.is_empty() {
                scenery_unresolved += 1;
                continue;
            }
            // §3.7 step 3 (A·R381, item ST2): `obj_within_block()` must hold, else
            // the object is destroyed — a second, physics-side bounds test on the
            // BUILT object, before step 5's scale.
            let setup = match p.kind {
                StaticKind::Setup => cache.setup(portal, p.did)?,
                _ => None,
            };
            if !obj_within_block(&inst, setup.as_deref()) {
                continue;
            }
            inst.placement = p;
            inst.land_cells = crate::registration::static_cells(&inst);
            statics.push(inst);
        }
    }

    scenery.unresolved = scenery_unresolved;

    let lights = statics
        .iter()
        .flat_map(|s| s.lights.iter().copied())
        .collect();

    let own = block.raw() >> 16;
    for s in &mut statics {
        s.shadows = crate::registration::resolve(&s.land_cells, |id| id >> 16 == own);
    }
    b.statics = statics;
    b.static_env_cells.clear();
    b.statics_from_lbi = statics_from_lbi;
    b.scenery = scenery;
    b.lights = lights;
    b.buildings = buildings;
    b.building_slots = building_slots;
    b.statics_init = true;
    b.statics_gen = next_load_id();
    b.registration = next_load_id();
    Ok(())
}

/// Which outdoor cells of a block carry a building — what `scenery.md` §3.4
/// step 6's `CSortCell::has_building` answers.
///
/// **Exactly one per building** (A·R381, item ST2): `CLandBlock::init_buildings`
/// projects the building frame's ORIGIN with `LandDefs::adjust_to_outside`, takes
/// that cell of this block and `CSortCell::add_building` stores the building at
/// `+0xF8` only if the slot is empty — the FIRST building wins the slot, and
/// `has_building` is `+0xF8 != 0`, so a second building on the same cell changes
/// no answer here. No footprint, portal or neighbour cell is marked; a building
/// whose origin projects to no cell of the block marks nothing. One body, read by
/// the draw side's block loader and by the collision surface (item CO1), so the
/// two grow the same forest.
pub fn building_cells(lbi: &LandBlockInfo) -> BTreeSet<(u8, u8)> {
    let mut out = BTreeSet::new();
    for b in &lbi.buildings {
        let (bx, by) = (b.frame.origin[0], b.frame.origin[1]);
        if let Some((cx, cy, _, _)) = crate::scenery::road::cell_of(bx, by) {
            out.insert((cx as u8, cy as u8));
        }
    }
    out
}

/// `CPhysicsObj::obj_within_block` (`world/scenery.md` §3.7 step 3, A·R381; item ST2):
/// a point `(x, y)` in block-local metres (through the object's frame) with radius
/// `r` passes iff `r ≤ x < 192 − r` and `r ≤ y < 192 − r`; z is never read. Which
/// points, by the first arm that applies: (a) `HAS_PHYSICS_BSP_PS` — the part
/// array's sorting sphere (a lone GfxObj's is its drawing sphere, `makeSimpleSetup`,
/// `dat/setup.md` §3); (b) else every cylsphere's `low_pt` with its own radius — the
/// first failure fails; (c) else, with spheres, the sorting sphere; (d) else the frame
/// origin with `r = 0`. Every sphere is the unscaled Setup's (it runs before §3.7
/// step 5's scale).
pub fn obj_within_block(inst: &StaticInstance, setup: Option<&SetupModel>) -> bool {
    let f = &inst.placement.frame;
    let at = |c: [f32; 3]| {
        let r = crate::assembly::rotate(f.quat, c);
        [r[0] + f.origin[0], r[1] + f.origin[1]]
    };
    let within = |p: [f32; 2], r: f32| {
        r <= p[0] && p[0] < BLOCK_LENGTH - r && r <= p[1] && p[1] < BLOCK_LENGTH - r
    };
    let sorting = || -> Option<([f32; 3], f32)> {
        match setup {
            Some(s) => Some((s.sorting_sphere.center, s.sorting_sphere.radius)),
            None => inst.parts.first().and_then(|p| p.drawing_sphere),
        }
    };
    if inst.parts.iter().any(|p| p.has_physics_bsp) {
        // `dummy_sphere` without a part array cannot arise: a built static has parts. A
        // part with no drawing sphere tests a zero sphere at the object origin.
        let (c, r) = sorting().unwrap_or(([0.0; 3], 0.0));
        return within(at(c), r);
    }
    if !inst.cylspheres.is_empty() {
        return inst
            .cylspheres
            .iter()
            .all(|c| within(at(c.low_pt), c.radius));
    }
    if setup.is_some_and(|s| !s.spheres.is_empty()) {
        let (c, r) = sorting().unwrap_or(([0.0; 3], 0.0));
        return within(at(c), r);
    }
    within([f.origin[0], f.origin[1]], 0.0)
}

/// `CLandBlock::notify_change_size` (`cells.md` §3.10(i)), the block's own
/// half: `destroy_static_objects` (scenery included — it is the same list) and
/// `destroy_buildings`, their lights with them. The block is then in the state
/// of one loaded for the first time. (Its cells' shadows in OTHER blocks'
/// statics are released by `LScape`, which holds them; `release_visible`'s
/// stab cells are the building interiors this client composes only for
/// full-detail blocks.)
pub fn notify_change_size(b: &mut LoadedBlock) {
    // Item BP1: the physics face is the same statics (`destroy_static_objects`) and the
    // same cells' lists — it goes with them.
    b.physics = None;
    b.statics.clear();
    b.static_env_cells.clear();
    b.statics_from_lbi = 0;
    b.scenery = SceneryReport::default();
    b.buildings.clear();
    // [DERIVED — items BLD1 / U189: the `+0xF8` slot store goes with the buildings here, a
    // building that lost its slot included; what `destroy_buildings` does with that dropped
    // `CBuildingObj` is not stated (`world/scenery.md` §3.4 step 6). Zero on shipped data.]
    b.building_slots.clear();
    b.lights.clear();
    b.statics_init = false;
    b.statics_gen = next_load_id();
    b.registration = next_load_id();
}

/// `LScape::update_block` on a resident block whose band changed
/// (`cells.md` §3.10(h)/(i)): `notify_change_size` first when it LEAVES the
/// core (`side_cell_count == 8` and the new one is not), then `generate` at the
/// new band. Nothing is restored on a return to 8 — the grab does that. A new
/// [`LoadedBlock::load_id`], because the mesh is new.
///
/// **Item BC1 — the direction-only arm** (`cells.md` §3.8.1(a)/(b)): the same
/// divisor and a new `Direction` rewrites the vertices in place
/// ([`crate::terrain::TerrainMesh::regenerate_direction_only`]) and `generate`
/// returns 0 — so no `init_lcell_ptrs`, `calc_lighting` or `get_land_limits`, and
/// the load stands; only [`LoadedBlock::lattice`] moves.
pub fn regenerate_block(
    b: &mut LoadedBlock,
    region: &RegionDesc,
    detail: BlockDetail,
) -> Result<(), WorldError> {
    if b.detail.divisor == detail.divisor
        && b.terrain.regenerate_direction_only(&b.land, region, detail)
    {
        b.detail = detail;
        b.lattice = next_load_id();
        return Ok(());
    }
    if b.detail.is_full() && !detail.is_full() {
        notify_change_size(b);
    }
    b.terrain.regenerate(&b.land, region, detail)?;
    // §3.8.2(j): `get_land_limits` runs per `generate` — the same 81 bytes,
    // the same interval.
    (b.min_zval, b.max_zval) = crate::inview::get_land_limits(&b.land, region);
    b.detail = detail;
    b.load_id = next_load_id();
    b.lattice = next_load_id();
    Ok(())
}

/// What `init_static_objs`' RELOAD arm would change on a block
/// ([`reload_plan`]).
#[derive(Debug, Default)]
pub struct Reload {
    /// Scene statics `adjust_scene_obj_height` re-drops: (index, new z).
    moved: Vec<(usize, f32)>,
    /// Statics that failed `is_completely_visible` and re-register into
    /// different shadows: (index, the new shadows).
    shadows: Vec<(usize, Vec<Option<u32>>)>,
}

impl Reload {
    pub fn is_empty(&self) -> bool {
        self.moved.is_empty() && self.shadows.is_empty()
    }
}

/// `init_static_objs`' RELOAD arm on a full-detail block that still holds its
/// statics (`scenery.md` §3.2 step 3, `cells.md` §3.10(i)), planned without
/// touching the block: `adjust_scene_obj_height` over the scene statics
/// (index `>= statics_from_lbi`) against the block's own planes, then
/// `calc_cross_cells_static` on each static that is not completely visible,
/// its ids resolved by `live`. Only the changes are kept.
pub fn reload_plan(b: &LoadedBlock, live: impl Fn(u32) -> bool) -> Reload {
    let mut plan = Reload::default();
    if !b.detail.is_full() || !b.statics_init {
        return plan;
    }
    for (i, s) in b.statics.iter().enumerate().skip(b.statics_from_lbi) {
        if let Some(z) = crate::scenery::scene_obj_height(&b.terrain, s.placement.frame.origin) {
            plan.moved.push((i, z));
        }
    }
    for (i, s) in b.statics.iter().enumerate() {
        if crate::registration::is_completely_visible(&s.shadows) {
            continue;
        }
        let r = crate::registration::resolve(&s.land_cells, &live);
        if r != s.shadows {
            plan.shadows.push((i, r));
        }
    }
    plan
}

/// Apply a [`reload_plan`]: a re-dropped scene static is placed again at its
/// new z (`set_initial_frame` — its registration kept), and each
/// re-registration replaces that static's shadows. A fresh
/// [`LoadedBlock::registration`].
pub fn apply_reload<P: PortalSource>(
    b: &mut LoadedBlock,
    plan: Reload,
    portal: &mut P,
    cache: &mut MeshCache,
) -> Result<(), WorldError> {
    let moved = !plan.moved.is_empty();
    for (i, z) in plan.moved {
        let s = &b.statics[i];
        let mut p = s.placement;
        p.frame.origin[2] = z;
        // Item ST8 (L787): the first load's one path — `instantiate_static`, so the
        // re-drop composes as the load did: key 0x65, ST3/ST4's scale-1 part frames
        // (`scenery.md` §3.7 steps 4–5, `collision.md` §3.8.1) and ST2's `default_anim`
        // frame 0 (`objects.md` §3.6.1). A scene static's scale is `ScaleObj`'s uniform one.
        let mut inst = cache.instantiate_static(portal, &p, s.scale[0])?;
        inst.placement = p;
        inst.land_cells = s.land_cells.clone();
        inst.shadows = s.shadows.clone();
        b.statics[i] = inst;
    }
    for (i, r) in plan.shadows {
        b.statics[i].shadows = r;
    }
    // Item ST6: the physics face reads these part arrays — a static the reuse arm moved
    // moves its collision; the face is made again from the moved parts (`LScape`).
    if moved {
        b.physics = None;
    }
    b.registration = next_load_id();
    Ok(())
}

/// **Item MM4** — the scenery generator's Scene source over the SCENE store: a cache hit for a
/// record in memory (held or parked), one DAT read otherwise.
pub struct CachedScenes<'a, P: PortalSource> {
    pub cache: &'a mut MeshCache,
    pub portal: &'a mut P,
}

impl<P: PortalSource> crate::scenery::SceneSource for CachedScenes<'_, P> {
    fn scene(&mut self, did: DataId) -> Result<Option<Arc<Scene>>, WorldError> {
        self.cache.scene(self.portal, did)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::SQUARE_LENGTH;
    use std::collections::HashMap;

    /// A CellSource over plain bytes keyed by DID.
    struct MapCell(HashMap<u32, Vec<u8>>);
    impl CellSource for MapCell {
        fn record(&mut self, did: DataId) -> Result<Option<Vec<u8>>, WorldError> {
            Ok(self.0.get(&did.raw()).cloned())
        }
    }

    /// A PortalSource over already-parsed records.
    #[derive(Default)]
    struct MapPortal {
        gfx: HashMap<u32, GfxObj>,
        setups: HashMap<u32, SetupModel>,
        envs: HashMap<u32, Environment>,
        degrades: HashMap<u32, DegradeInfo>,
    }
    impl PortalSource for MapPortal {
        fn environment(&mut self, did: DataId) -> Result<Option<Environment>, WorldError> {
            Ok(self.envs.get(&did.raw()).cloned())
        }
        fn gfxobj(&mut self, did: DataId) -> Result<Option<GfxObj>, WorldError> {
            Ok(self.gfx.get(&did.raw()).cloned())
        }
        fn setup(&mut self, did: DataId) -> Result<Option<SetupModel>, WorldError> {
            Ok(self.setups.get(&did.raw()).cloned())
        }
        fn scene(&mut self, _did: DataId) -> Result<Option<Scene>, WorldError> {
            Ok(None)
        }
        fn degrade(&mut self, did: DataId) -> Result<Option<DegradeInfo>, WorldError> {
            Ok(self.degrades.get(&did.raw()).cloned())
        }
        fn motion_table(
            &mut self,
            _did: DataId,
        ) -> Result<Option<ac_dat::motion::MotionTable>, WorldError> {
            Ok(None)
        }
        fn animation(
            &mut self,
            _did: DataId,
        ) -> Result<Option<ac_dat::animation::Animation>, WorldError> {
            Ok(None)
        }
    }

    /// A synthetic 252-byte LandBlock record (landblock.md §3.2): id,
    /// lbi_exists, 81 terrain words, 81 height bytes, pad.
    fn landblock_bytes(id: u32, lbi_exists: u32, height: u8) -> Vec<u8> {
        let mut b = Vec::with_capacity(252);
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&lbi_exists.to_le_bytes());
        for _ in 0..81 {
            b.extend_from_slice(&0u16.to_le_bytes());
        }
        b.extend_from_slice(&[height; 81]);
        b.push(0);
        b
    }

    /// A minimal RegionDesc via the real parser would need a full record;
    /// tests only touch the height table and terrain-tex table, so build one
    /// through the public struct with everything else empty-but-valid.
    fn region() -> RegionDesc {
        use ac_dat::region::*;
        let tex = TerrainTex {
            tex: DataId::new(0x0500_0001),
            tex_tiling: 1,
            max_vert_bright: 0,
            min_vert_bright: 0,
            max_vert_saturate: 0,
            min_vert_saturate: 0,
            max_vert_hue: 0,
            min_vert_hue: 0,
            detail_tex_tiling: 1,
            detail_tex: DataId::new(0x0500_0002),
        };
        let mut height_table = [0.0f32; 256];
        for (i, h) in height_table.iter_mut().enumerate() {
            *h = i as f32 * 2.0;
        }
        RegionDesc {
            id: DataId::new(0x1300_0000),
            region_number: 1,
            version: 3,
            region_name: "test".into(),
            land_constants: LandConstants {
                grid_side_x: 255,
                grid_side_y: 255,
                square_length: 24.0,
                cells_per_block_side: 8,
                verts_per_cell: 1,
                max_object_height: 200.0,
                sky_height: 1000.0,
                road_width: 5.0,
            },
            height_table,
            game_time: GameTime {
                zero_time_of_year: 0.0,
                zero_year: 0,
                day_length: 1.0,
                days_per_year: 360,
                year_spec: String::new(),
                times_of_day: vec![],
                week_days: vec![],
                seasons: vec![],
            },
            parts_mask: 0,
            sky: None,
            sounds: None,
            scene_types: None,
            terrain: vec![],
            land_surf: TexMerge {
                base_tex_size: 1024,
                corner_maps: vec![],
                side_maps: vec![],
                road_maps: vec![],
                terrain_tex: vec![TmTerrainDesc {
                    terrain_type: 0,
                    tex,
                }],
            },
            misc: None,
        }
    }

    #[test]
    fn block_origin_from_did_high_bytes() {
        // cells.md §6: 0x44B4FFFF → (68·192, 180·192, 0).
        assert_eq!(
            block_origin(DataId::new(0x44B4_FFFF)),
            [13_056.0, 34_560.0, 0.0]
        );
    }

    /// An empty block: lbi_exists = 0 → terrain only, no statics.
    #[test]
    fn empty_block_loads_terrain_only() {
        let did = DataId::new(0x0102_FFFF);
        let mut cell = MapCell(
            [(did.raw(), landblock_bytes(did.raw(), 0, 3))]
                .into_iter()
                .collect(),
        );
        let out = load_block(
            &mut cell,
            &mut MapPortal::default(),
            &region(),
            did,
            &mut MeshCache::new(),
            BlockDetail::FULL,
        )
        .unwrap();
        assert!(out.statics.is_empty());
        assert_eq!(out.did, did);
        assert_eq!(out.terrain.verts.len(), 81);
        assert_eq!(out.terrain.tris.len(), 128);
        // height index 3 → 6.0 through the test height table.
        assert_eq!(out.terrain.verts[0], [0.0, 0.0, 6.0]);
        assert_eq!(out.terrain.verts[9][0], SQUARE_LENGTH);
    }

    /// A missing LandBlock record is an error, not an empty block.
    #[test]
    fn missing_block_errors() {
        let did = DataId::new(0x0102_FFFF);
        let err = load_block(
            &mut MapCell(HashMap::new()),
            &mut MapPortal::default(),
            &region(),
            did,
            &mut MeshCache::new(),
            BlockDetail::FULL,
        )
        .unwrap_err();
        assert!(matches!(err, WorldError::MissingDid(d) if d == did));
    }

    /// lbi_exists set but no LandBlockInfo record → an error (§3.6:
    /// truthiness ⇔ presence in retail data).
    #[test]
    fn missing_lbi_errors() {
        let did = DataId::new(0x0102_FFFF);
        let mut cell = MapCell(
            [(did.raw(), landblock_bytes(did.raw(), 1, 0))]
                .into_iter()
                .collect(),
        );
        let err = load_block(
            &mut cell,
            &mut MapPortal::default(),
            &region(),
            did,
            &mut MeshCache::new(),
            BlockDetail::FULL,
        )
        .unwrap_err();
        assert!(matches!(err, WorldError::MissingDid(d) if d.raw() == 0x0102_FFFE));
    }

    /// A non-LandBlock DID is rejected before any I/O.
    #[test]
    fn non_landblock_did_rejected() {
        let err = load_block(
            &mut MapCell(HashMap::new()),
            &mut MapPortal::default(),
            &region(),
            DataId::new(0x0102_0100),
            &mut MeshCache::new(),
            BlockDetail::FULL,
        )
        .unwrap_err();
        assert!(matches!(err, WorldError::NotALandBlock(_)));
    }

    /// A static whose model DID resolves nowhere → MissingDid.
    #[test]
    fn missing_static_mesh_errors() {
        let mut cache = MeshCache::new();
        let placement = StaticPlacement {
            did: DataId::new(0x0100_9999),
            kind: StaticKind::GfxObj,
            cell: 0x0102_FFFF,
            frame: Frame::IDENTITY,
        };
        let err = cache
            .instantiate(&mut MapPortal::default(), &placement)
            .unwrap_err();
        assert!(matches!(err, WorldError::MissingDid(d) if d.raw() == 0x0100_9999));
    }

    /// statics_placed: the frame VERBATIM with the block's cell id beside it
    /// (`camera.md` §3.13 — no absolute is ever formed); objects then
    /// buildings; kind divined from the DID range.
    #[test]
    fn statics_placed_placement() {
        use ac_dat::landblock::{Building, StaticObject};
        let block = DataId::new(0x0201_FFFF);
        let lbi = LandBlockInfo {
            id: DataId::new(0x0201_FFFE),
            num_cells: 0,
            objects: vec![StaticObject {
                id: DataId::new(0x0200_0123), // SETUP range
                frame: Frame {
                    origin: [1.0, 2.0, 3.0],
                    quat: [0.0, 1.0, 0.0, 0.0],
                },
            }],
            packed: 1,
            buildings: vec![Building {
                id: DataId::new(0x0100_0456),
                frame: Frame {
                    origin: [10.0, 20.0, 30.0],
                    quat: [1.0, 0.0, 0.0, 0.0],
                },
                num_leaves: 0,
                portals: vec![],
            }],
            restrictions: None,
        };
        let placed = statics_placed(block, &lbi);
        assert_eq!(placed.len(), 2);
        assert_eq!(placed[0].kind, StaticKind::Setup);
        assert_eq!(placed[0].cell, 0x0201_FFFF);
        assert_eq!(placed[0].frame.origin, [1.0, 2.0, 3.0]);
        assert_eq!(placed[0].frame.quat, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(placed[1].kind, StaticKind::Building);
        assert_eq!(placed[1].cell, 0x0201_FFFF);
        assert_eq!(placed[1].frame.origin, [10.0, 20.0, 30.0]);
    }
}

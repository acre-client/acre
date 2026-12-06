//! **The one world draw path** — the GPU state a world frame draws with, the
//! decisions it takes before it draws, and the single function that records
//! them. The windowed client and every offline capture go through it.
//!
//! # Why this module exists
//!
//! It exists because the two paths diverged twice and neither divergence was
//! visible from either side. `--hud-shot`'s backdrop built its own
//! `StaticsRenderer` and its own render pass, so it drew:
//!
//! * no terrain at all (it never built a [`TerrainRenderer`]), which is why the
//!   only outdoor picture a live run could take was the HUD over a flat fill;
//! * one pass, so `world/portals.md` §4.3 (g)'s depth-only clear and (h)'s
//!   doorway stamp never happened on it;
//! * and, until B.7 patched the capture separately, no portal clip.
//!
//! Each of those was fixed by editing the capture to match the window, which is
//! exactly the shape that comes back: two bodies that must agree, kept in
//! agreement by hand. B.11's ledger row says so in its own "what is not
//! evidenced" paragraph. So the arrangement here is structural instead:
//!
//! * [`plan_frame`] takes **every per-frame decision** — the matrices, the
//!   lighting regime, the portal clip, §4.3 (c)'s landscape guard, (g)'s split
//!   — from state that does **not** include a window or a device. A headless
//!   capture can therefore reach the same decisions the window reaches, which
//!   is the thing the old `App::arm_portal_clip` structurally could not do:
//!   it began `let Some(g) = &self.gfx else { return }`, so headless it took
//!   no decisions at all.
//! * [`WorldGpu::record`] arms those decisions onto the renderers and calls
//!   `ac_render::renderer::record_world`. It is the **only** body in the client
//!   that builds a `WorldPass`.
//! * [`WorldGpu::capture`] renders through [`WorldGpu::record`] into an
//!   offscreen texture. It cannot substitute a simpler path because it does not
//!   have one: it passes `record` itself to `ac_render::headless::capture_with`.
//!
//! # What is still substituted, said where it lives
//!
//! `client/CLAUDE.md`: *when a gate substitutes a simpler path for the real
//! one, say so where the gate is defined, and treat everything downstream as
//! ungated.* Two things remain, and neither is hidden by this module:
//!
//! * **The target format.** A capture on a headless device renders into
//!   `HEADLESS_FORMAT` (`Rgba8Unorm`); the window renders into its
//!   swapchain format, normally `Bgra8UnormSrgb`, through its non-sRGB view. [`WorldGpu::capture`] uses
//!   whatever format the renderers were **built** for and swizzles the readback
//!   for a BGRA one, so a capture taken from a live windowed device really is
//!   the window's format — but `--world-shot` runs headless, so its picture is
//!   an `Rgba8Unorm` one. A format-dependent difference (board defect 44's
//!   hiding place) would not show in it.
//! * **The HUD composite.** The 3-D half here is production's; the HUD is
//!   blended over it on the CPU by the caller. Nothing about the on-screen HUD
//!   blend is evidenced by a captured PNG.

use ac_render::headless::{capture_with_depth, HeadlessError};
use ac_render::lighting::WorldLights;
use ac_render::portalstamp::StampPoly;
use ac_render::portalstamp::{PortalStamp, StampMode};
use ac_render::renderer::{
    record_world, DepthTarget, Interleave, LandStep, LandscapeGuard, TerrainRenderer, WorldPass,
    CLEAR_COLOR,
};
use ac_render::sampling::TexturePrefs;
use ac_render::statics::{landscape_guard_of, CellClip, SkyParams, StaticsRenderer, VisitOrder};
use ac_types::frame::Frame as AcFrame;
use ac_types::position::{get_block_offset, is_outdoor_cell, Position};
use ac_types::{DataId, LandcellId};
use ac_world::pview::Viewpoint;
use ac_world::sky::{CelestialObject, Lighting};
use glam::{Mat4, Vec3};
use std::collections::HashMap;

use crate::scene::{outside_portal_polys, portal_clip, CpuScene, Dats};

/// One sky object's parts as instantiated — each part's local frame and
/// scale, which the per-frame object Frame composes with (`render/sky.md` §3.4).
type SkyParts = Vec<(ac_dat::setup::Frame, [f32; 3])>;

/// What one object of a sky pass's renderer is (item WX3): a sky object, or one
/// particle slot of a sky object's emitter (`render/particles.md` §3.10 item 4 — an
/// emitter's parts draw in the pass that draws their parent).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkyEntry {
    /// A `GameSky` object, by `CelestialObject::serial`.
    Object(u64),
    /// Slot `slot` of emitter `emitter` (its `generation`) on sky object `owner`.
    Particle {
        owner: u64,
        emitter: u32,
        generation: u64,
        slot: usize,
    },
}

/// One particle slot of a sky object's emitter this frame (item WX3,
/// `render/particles.md` §3.6 / §3.10): its frame block-local to the VIEWER's block
/// (the sky cell's), its uniform scale and translucency; `visible` false is NoDraw.
#[derive(Debug, Clone, PartialEq)]
pub struct SkyParticle {
    pub owner: u64,
    pub emitter: u32,
    pub generation: u64,
    pub slot: usize,
    pub sprite: DataId,
    pub frame: ac_dat::setup::Frame,
    pub scale: f32,
    pub trans: f32,
    pub visible: bool,
}

/// **Item RW5** — the sky emitters' particle parts as the last ≤ 30 Hz sweep wrote them
/// (`render/particles.md` §3.6 / §3.10, `render/pipeline.md` §3.10.9 (f) 5: a particle's
/// frame, scale and NoDraw are the sweep's writes). One list, shared and never rebuilt by a
/// frame; `sweep` numbers the write, so a pass re-poses its particle parts only after one.
#[derive(Debug, Clone, Default)]
pub struct SkyParticles {
    /// The write's number (0: none yet).
    pub sweep: u64,
    pub parts: std::sync::Arc<Vec<SkyParticle>>,
}

/// One object of a sky pass's renderer, as this frame draws it: the GfxObj or Setup,
/// the frame (`UpdatePosition`'s origin for a sky object, §3.4(b)), a uniform scale and
/// the three part terms (§3.6.1; a particle's translucency through the same setter).
#[derive(Debug, Clone, PartialEq)]
pub struct SkyDraw {
    pub id: SkyEntry,
    pub gfx: DataId,
    pub frame: ac_dat::setup::Frame,
    pub scale: f32,
    pub terms: ac_world::sky::PartTerms,
}

/// The world's GPU renderers, as one thing.
///
/// They were four fields on the binary's `Gfx` and are one struct here for the
/// reason `client/CLAUDE.md` gives under *"file placement silently decides
/// gateability"*: a binary exports nothing, so anything that decides what
/// production draws has to live in a lib crate or it has no gate. The draw
/// decision used to live in `acre.rs`.
/// Item BR1: [`WorldGpu::land_steps`]' per-frame buffers (see the field).
#[derive(Default)]
struct LandScratch {
    cells: Vec<LandVisit>,
    ordered: Vec<usize>,
    /// Item RR4: the frame's buildings as `(key, index into building_clips)`, sorted — a
    /// cell's are one range, found by search, not by a per-frame map.
    buildings: Vec<(u32, usize)>,
    /// Item RR4: the doorways the building stamp draws this frame, and the drawn buildings'
    /// keys they are taken from.
    stamp_drawn: Vec<usize>,
    stamp_keys: Vec<u32>,
}

/// Item RR4: one land cell of [`WorldGpu::land_steps`]' walk — its id, its terrain cell when
/// drawn, its `in_view` verdict, the renderers' object-list slots, the range of its buildings
/// in [`LandScratch::buildings`], and whether it takes a `DrawSortCell` step.
struct LandVisit {
    id: u32,
    t: Option<usize>,
    in_view: bool,
    objects: [Option<u32>; 2],
    buildings: std::ops::Range<usize>,
    sort: bool,
}

pub struct WorldGpu {
    /// The texture preferences every renderer here is built under (WL2).
    prefs: TexturePrefs,
    /// Item UB1: the one upload arena of every statics renderer here (statics, cells,
    /// dynamics, both sky passes) — their buffer writes land in ONE upload per frame,
    /// submitted at the end of [`Self::record`] (`ac_render::upload`, a PLATFORM row).
    uploads: ac_render::upload::SharedUploads,
    /// Item UB1: `true` on a frame whose caller submits the upload itself, ahead of its own
    /// command buffer in the same `submit` ([`Self::take_uploads`]) — the windowed frame. Every
    /// other caller of [`Self::record`] has the upload submitted on its own.
    pub defer_uploads: bool,
    pub terrain: TerrainRenderer,
    /// The LANDSCAPE half (`CpuScene::pieces` + the building fragments):
    /// edited per block when the scene's `landscape_gen` moves (HH3c).
    pub statics: StaticsRenderer,
    /// Which piece each resident block's terrain on the device came from
    /// (`LandPiece::id`), and the object ranges each block's statics fragment
    /// and building fragment hold in `statics` — what a seam diffs against
    /// the scene's pieces ([`WorldGpu::sync_landscape`]).
    terrain_up: HashMap<u32, u64>,
    /// **Item BC1** — the `LandPiece::lattice` each uploaded terrain slot's positions
    /// are from: a kept piece whose lattice moved (the direction-only arm,
    /// `cells.md` §3.8.1(a)) has its positions rewritten in the slot, nothing else.
    terrain_lattice_up: HashMap<u32, u64>,
    statics_up: HashMap<u32, (u64, std::ops::Range<usize>)>,
    buildings_up: HashMap<u32, (u64, std::ops::Range<usize>)>,
    /// **Item STANIM1** — per interior cell an uploaded building fragment holds,
    /// that cell's objects in `statics` (`BuildingBlock::cell_objects` at the
    /// fragment's base): where a cell static's posed parts are written
    /// ([`Self::pose_cell_static`]). Dropped with its fragment.
    building_cells_up: HashMap<u32, std::ops::Range<usize>>,
    /// **Item HH13c — the building fragments' rooms on the device**, per
    /// interior cell: the statics renderer's mesh record, the CPU copy of its
    /// vertices, and the burn generation its bytes hold. A fragment MARKED by
    /// a static-light count change (`BuildingBlock::burn_gen` moved) burns
    /// each room the first time that room is DRAWN
    /// (`burn_drawn_building_rooms`, `crossing.md` §2 row 3), in place.
    building_rooms: HashMap<u32, BuildingRoomUp>,
    /// Per uploaded fragment: the burn generation its rooms must hold and the
    /// relight generation its object slots hold.
    building_gens: HashMap<u32, (u64, u64)>,
    /// The frame's static-light list the fragments' rooms burn under
    /// (`BuildingScene::lights`, kept at every sync).
    building_lights: Vec<ac_world::block::BlockLight>,
    /// The CELLS half (`CpuScene::cell_pieces`): the resident interior cells,
    /// edited PER CELL on a crossing (HH7, [`WorldGpu::sync_cells`]) and never
    /// rebuilt whole. `None` outdoors.
    pub cells: Option<StaticsRenderer>,
    /// HH7: per resident cell, the piece its objects came from, where they sit
    /// in `cells`, the light list its props were selected from, and its room's
    /// `render/lighting.md` §3.4 burn state.
    cells_up: HashMap<u32, CellUp>,
    /// §3.2's world static-light list the cells half is lit by, and its
    /// generation (`CpuScene::lights_gen`) — what a room's burn is checked
    /// against when it is drawn.
    cell_lights: Vec<ac_world::block::BlockLight>,
    cell_lights_gen: u64,
    /// Which landscape half `terrain` + `statics` hold.
    landscape_gen: u64,
    /// Which bake generation the terrain surfaces on the device were baked
    /// under (`CpuScene::textures_gen`, `cells.md` §3.5.3's re-bake in place):
    /// when it moves, every resident surface is re-uploaded under its key.
    textures_gen: u64,
    /// The frame's DYNAMIC objects, recorded as a second statics list in the
    /// same opaque-then-deferred order (roadmap B.6). `None` before the first
    /// rebuild, and on a scene that has none.
    pub dynamics: Option<StaticsRenderer>,
    /// `render/sky.md` §3.2's sky pass: the objects `GameSky` holds, built
    /// whole (`StaticsRenderer::new_sky_pass`) by [`Self::prepare_atmosphere`]
    /// when their set changes. `None` until a frame names a sky.
    pub sky: Option<StaticsRenderer>,
    /// Per sky object, in `sky`'s object order: its serial and its parts'
    /// local frames and scales — what the per-frame pose composes with.
    sky_objects: Vec<(SkyEntry, SkyParts)>,
    /// **Item RW5** — per pass (0, 1): the [`SkyParticles::sweep`] the pass's structure was
    /// last checked against, and the one its particle parts were last posed from.
    sky_swept: [Option<u64>; 2],
    sky_posed: [Option<u64>; 2],
    /// `render/sky.md` §3.2's pass 1: `GameSky::Draw(1)` — `after_sky_cell`
    /// (every `properties & 1` object) through `DrawObjCellForDummies`, after
    /// the landblocks, under the same device state as pass 0 (the `+0x7E0`
    /// byte is set for the whole of `GameSky::Draw`, so every subset draws
    /// inline). Built like [`Self::sky`]; `None` when the frame names none.
    pub sky_after: Option<StaticsRenderer>,
    /// **Item MM2** — the device frame stamp (S10's `m_FrameUsed` compare), advanced once a
    /// frame by [`Self::set_use_clock`].
    pub use_frame: u64,
    sky_after_objects: Vec<(SkyEntry, SkyParts)>,
    /// The landscape lighting the resident terrain was lit under
    /// (`render/lighting.md` §3.7.1); a block added later takes it too.
    terrain_lighting: Option<Lighting>,
    /// `portals.md` §4.3 (h) / `envcell.md` §3.11 pass 1: the blank portal
    /// polygons of the scene's cells. Per SCENE, like the geometry it protects.
    pub portal_stamp: PortalStamp,
    /// `portals.md` §5.5 pass 1 / §4.3 (i): every building doorway of the
    /// landscape half, stamped at the FAR plane (`maxZ1`) on an outdoor frame
    /// before the rooms behind it are drawn. Per landscape half.
    pub building_stamp: PortalStamp,
    /// `world/portals.md` §4.3.2's order, rebuilt on a landblock or
    /// reference-cell change (§4.3.2(f)).
    order: ac_world::draworder::DrawOrder,
    /// **Item BR1 — `[DERIVED — platform]`** (`client/docs/04-DERIVED.md`): the frame's
    /// cell list, terrain order and building index [`Self::land_steps`] builds each
    /// frame from `order` and the in-view words — one set of buffers, cleared per frame,
    /// instead of three fresh lists and a map. The order itself is `order`'s.
    land_scratch: LandScratch,
    /// **Item HH10** — where the last [`Self::rebuild_scene`]'s time went.
    pub last_sync: SyncTiming,
    /// **Item CI1 (tooling, BACKLOG #408)** — the last scene upload's error, until an
    /// upload succeeds: `--debug-line` line 2 shows it beside `held`.
    pub last_upload_error: Option<String>,
    /// **Item HH13** — where the last [`Self::record`]'s time went.
    pub last_record: RecordTiming,
    /// The resident square the order runs over — the load point's block word
    /// and `mid_radius` (`world/cells.md` §3.8). `None` with no landscape.
    square: Option<(u32, i32)>,
    /// **A measurement knob, never set by production**: record the OUTDOOR
    /// frame in the batched order it had before item Y4 — the whole terrain,
    /// then every doorway stamped at once, then the rooms and shells
    /// (`WorldPass::interleave` `None`). The `world-shot` row's [W4].
    pub legacy_batched: bool,
    /// **Item SC2's sabotage knob, never set by production**: the pre-SC2
    /// second `FlushAlphaList(0.0)` per building, between its portal pass and
    /// its shell (`Interleave::shell_flush_pre_sc2`). `parity building-flush`.
    pub shell_flush_pre_sc2: bool,
    /// The building doorways the stamp was built from, in its polygon order —
    /// what §5.3.1's per-frame emission order and §5.4's sidedness gate are
    /// taken over.
    stamp_doorways: Vec<ac_world::pview::BuildingPortal>,
    /// **Item RR4** — [`Self::stamp_doorways`] as runs of one building's doorways, `(key, run)`
    /// sorted by key: the frame takes the emission order of the buildings it DRAWS only
    /// (`render/pipeline.md` §3.10.9 W12), never of every resident doorway. Built with them.
    stamp_runs: Vec<(u32, std::ops::Range<usize>)>,
    /// The colour format these pipelines were built for. A capture must render
    /// into the same one.
    format: wgpu::TextureFormat,
    /// **A measurement knob, never set by production.** With it on, the
    /// dynamics list's object parts are recorded without the per-view region
    /// test and without the frame stamp — every part of every held cell, once
    /// — while the rooms keep their clip. The `world-shot` row's reference for
    /// "the body is drawn whole": `world/portals.md` §5.6.2 (f), the region
    /// accepts or rejects a whole part and never clips it, so a frame drawn
    /// under the regions must show exactly the body pixels this one does.
    pub dynamics_unclipped: bool,
    /// **Item PF4** — the EnvCells this frame draws (the indoor walk's cells and every building
    /// doorway's non-empty rooms), rebuilt each frame into one reused set: what the degrade
    /// pass (`envcell.md` §3.13.2.1(k)) and the room-light arming (`lighting.md` §3.6.5) visit.
    drawn_env: std::collections::HashSet<u32>,
    /// **Item LW1** — the frame's drawn interior cells as a list (the degrade
    /// pass's `env_cells`), reused across frames.
    drawn_env_list: Vec<u32>,
    /// **Item LW1** — the land view's in-view cells (`cells.md` §3.8.2's word read as a list),
    /// reused. **Item DOOR7:** in the frame's order, with the visit positions
    /// (`envcell.md` §3.13.2.1(l)) — the degrade pass's [`VisitOrder`].
    visit_order: VisitOrder,
    /// **Item LW1** — the recorder's reused lists.
    record_scratch: std::cell::RefCell<ac_render::renderer::RecordScratch>,
}

/// HH7: one resident cell's upload in the cells renderer.
struct CellUp {
    /// The [`crate::scene::CellPiece::id`] it came from.
    id: u64,
    /// Its objects in the renderer — a release kills exactly these.
    objects: std::ops::Range<usize>,
    /// Its room, when it has one.
    room: Option<RoomUp>,
}

/// HH7: a room mesh's `render/lighting.md` §3.4 state — `constructed_mesh`
/// and its `burnedInStaticLights` cache, device-side.
struct RoomUp {
    /// The renderer's mesh record.
    mesh: usize,
    /// The vertices as last burned (the burn rewrites the diffuse only).
    data: ac_render::statics::MeshData,
    /// The cell's Position — `SetStaticLightingVertexColors`' argument.
    cell: u32,
    frame: ac_dat::setup::Frame,
    /// The count its last draw-time burn was taken at (`0x80 | count & 0x7F`);
    /// `None` = never drawn since it was built (retail's `0xFF` seed).
    burned: Option<u8>,
    /// The light list its current bytes were burned under.
    gen: u64,
}

/// **Item HH13c** — [`WorldGpu::debug_building_burns`]'s row: `(cell, block,
/// the generation the device bytes hold, the generation the fragment demands,
/// the vertex diffuse bytes)`.
pub type BuildingBurnRow = (u32, u32, u64, u64, Vec<[u8; 4]>);

/// **Item HH13c** — one building-fragment room on the device (the outdoor
/// twin of [`RoomUp`]): `constructed_mesh` and its `burnedInStaticLights`
/// cache, keyed by the fragment's burn generation rather than the count so a
/// mark is exact.
struct BuildingRoomUp {
    mesh: usize,
    data: ac_render::statics::MeshData,
    cell: u32,
    frame: ac_dat::setup::Frame,
    block: u32,
    /// The `BuildingBlock::burn_gen` these bytes were burned at.
    burned_gen: u64,
}

/// **Item HH10 — the device sync, phase by phase, ms.** What
/// [`WorldGpu::rebuild_scene`] spent on a crossing: the releases (stale
/// terrain slots, stale statics objects, stale building fragments), the
/// statics compaction, the composite re-bake, the terrain block writes, the
/// statics scenes added, the building fragments added, the terrain index
/// rebuild (`commit`), the cells half, and the two portal stamps — with the
/// counts each phase acted on.
/// **Item HH13** — [`WorldGpu::record`]'s phases, ms: the uniforms (every
/// renderer's view-projection + block-delta table), the sky pass's poses and
/// LOD, the LOD / billboard update over the three lists, the §4.3.2 order
/// (`land_steps`: rebuilt on the changes §4.3.2(f) names — a crossing is
/// one), the doorway gate, the passes themselves (`record_world`), and the
/// draw-frame flush. Counts only; nothing reads it back.
#[derive(Debug, Default, Clone, Copy)]
pub struct RecordTiming {
    /// Item TP1e: drawn room slots whose eight light slots the frame re-armed.
    pub rooms_armed: usize,
    /// Item SG1: object slots whose eight light slots the frame re-selected.
    pub objects_relit: usize,
    pub ms_uniforms: f64,
    pub ms_sky: f64,
    pub ms_degrades: f64,
    pub ms_land_steps: f64,
    pub ms_doorways: f64,
    pub ms_passes: f64,
    pub ms_flush: f64,
    /// `land_steps` rebuilt the §4.3.2 order this frame.
    pub order_rebuilt: bool,
    pub steps: usize,
    /// **Item HH13c** — rooms burned at THIS draw (their first after a mark
    /// or a promotion): indoor cells + building interiors, and the ms.
    pub rooms_burned: usize,
    pub ms_burns: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SyncTiming {
    pub ms_release: f64,
    pub ms_compact: f64,
    pub ms_rebake: f64,
    pub ms_terrain_add: f64,
    pub ms_statics_add: f64,
    pub ms_fragments_add: f64,
    /// **Item HH13c** — kept fragments whose object light slots were rewritten
    /// in place after a count change (`relight_fragment`), and the ms.
    pub ms_fragments_relit: f64,
    pub fragments_relit: usize,
    /// **Item HH13c** — fragments MARKED at this sync (their rooms burn on
    /// their first draw); nothing was re-added for them.
    pub fragments_marked: usize,
    pub ms_commit: f64,
    pub ms_cells: f64,
    pub ms_stamps: f64,
    /// Inside `ms_statics_add` + `ms_fragments_add`: mesh keys + uploads,
    /// materials, items.
    pub ms_statics_meshes: f64,
    pub ms_statics_materials: f64,
    pub ms_statics_items: f64,
    pub blocks_removed: usize,
    pub blocks_added: usize,
    pub statics_scenes_added: usize,
    pub fragments_added: usize,
    pub compacted: bool,
}

/// **Item TP1e's sabotage arm** (`parity light-scope` [h] only): the pre-TP1e
/// client — a room mesh keeps the dynamic list its fragment was composed under,
/// never re-armed from the frame's. Production false.
pub static PRE_TP1E_COMPOSE_TIME_ROOM_LIGHTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl WorldGpu {
    /// **Item TP1e — `render/lighting.md` §3.2.1(a) step 3 + §3.6.5**: the frame's
    /// dynamic list ([`crate::dynlight::frame_dynamic_list`]) armed whole on the cell
    /// ROOM meshes this device holds (`only`: the cells the frame DRAWS — the record's
    /// call; `None`: every one) — the outdoor frame's building interiors and the
    /// indoor frame's cells — as `minimize_envcell_lighting` does for every
    /// `DrawEnvCell`, every frame. Before TP1e a room kept the list its fragment was
    /// composed under, so an object created after the compose (the Uziz portal, three
    /// lines after the teleport's compose in the recorded log) never lit the room it stands
    /// in. Only slots whose words change are written. Returns the slots rewritten.
    pub fn arm_room_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        lights: &[ac_world::block::BlockLight],
        only: Option<&std::collections::HashSet<u32>>,
    ) -> usize {
        if PRE_TP1E_COMPOSE_TIME_ROOM_LIGHTS.load(std::sync::atomic::Ordering::Relaxed) {
            return 0;
        }
        let mut n = self.statics.arm_room_lights(device, queue, lights, only);
        if let Some(c) = self.cells.as_mut() {
            n += c.arm_room_lights(device, queue, lights, only);
        }
        n
    }

    /// **Item SG1 — `render/lighting.md` §3.6.1 / §3.6.3**: every object slot of
    /// every world renderer (the landscape's building props, the indoor cells'
    /// props, the dynamics) re-selects its eight hardware lights over the frame's
    /// lists — `plan.room_lights` (the dynamic list, §3.2.1(a)) then
    /// `plan.object_lights` (the static list, §3.4.2(c)) — through
    /// `StaticsRenderer::reselect_object_lights`, the one body. Returns the slots
    /// rewritten.
    pub fn reselect_object_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &FramePlan,
    ) -> usize {
        let params = ac_render::statics::SceneParams {
            lights: &plan.object_lights,
            dynamic_lights: &plan.room_lights,
            ..Default::default()
        };
        let mut n = self.statics.reselect_object_lights(device, queue, &params);
        if let Some(c) = self.cells.as_mut() {
            n += c.reselect_object_lights(device, queue, &params);
        }
        if let Some(d) = self.dynamics.as_mut() {
            n += d.reselect_object_lights(device, queue, &params);
        }
        n
    }

    /// Build every world renderer for `scene`.
    pub fn build(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        dats: &Dats,
        scene: &CpuScene,
    ) -> Result<Self, String> {
        Self::build_with(device, queue, format, dats, scene, TexturePrefs::default())
    }

    /// [`Self::build`] under the player's texture preferences
    /// (`RenderPreferences::texture_prefs`; the seeds otherwise — WL2).
    pub fn build_with(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        dats: &Dats,
        scene: &CpuScene,
        prefs: TexturePrefs,
    ) -> Result<Self, String> {
        let terrain = TerrainRenderer::empty_with(device, queue, format, prefs);
        let uploads = ac_render::upload::FrameUploads::shared(device, queue);
        let mut statics = StaticsRenderer::new_with(
            device,
            queue,
            format,
            &ac_render::statics::StaticsScene::default(),
            prefs,
        );
        statics.set_uploads(uploads.clone());
        let mut w = Self {
            prefs,
            uploads,
            defer_uploads: false,
            terrain,
            statics,
            terrain_up: HashMap::new(),
            terrain_lattice_up: HashMap::new(),
            statics_up: HashMap::new(),
            buildings_up: HashMap::new(),
            building_cells_up: HashMap::new(),
            building_rooms: HashMap::new(),
            building_gens: HashMap::new(),
            building_lights: Vec::new(),
            cells: None,
            cells_up: HashMap::new(),
            cell_lights: Vec::new(),
            cell_lights_gen: 0,
            landscape_gen: 0,
            textures_gen: 0,
            dynamics: None,
            sky: None,
            sky_objects: Vec::new(),
            sky_swept: [None; 2],
            sky_posed: [None; 2],
            sky_after: None,
            use_frame: 0,
            sky_after_objects: Vec::new(),
            terrain_lighting: None,
            portal_stamp: PortalStamp::new(device, format, &stamp_polys(dats, scene)),
            building_stamp: PortalStamp::with_mode(
                device,
                format,
                &building_stamp_polys(scene),
                StampMode::BuildingPortal,
            ),
            order: Default::default(),
            land_scratch: LandScratch::default(),
            last_sync: SyncTiming::default(),
            last_upload_error: None,
            last_record: RecordTiming::default(),
            square: square_of(scene),
            legacy_batched: false,
            shell_flush_pre_sc2: false,
            stamp_doorways: stamp_doorways_of(scene),
            stamp_runs: stamp_runs_of(&stamp_doorways_of(scene)),
            format,
            dynamics_unclipped: false,
            drawn_env: std::collections::HashSet::new(),
            drawn_env_list: Vec::new(),
            visit_order: VisitOrder::default(),
            record_scratch: Default::default(),
        };
        w.sync_landscape(device, queue, scene)?;
        w.sync_cells(device, queue, dats, scene);
        Ok(w)
    }

    /// **`cells.md` §3.8 step 4 on the device** (item HH3c): bring the terrain
    /// pool and the landscape statics list to the scene's pieces — a block
    /// whose piece is gone or replaced is removed (its terrain slot freed, its
    /// statics objects dead), a piece not yet uploaded is added (one slot, one
    /// `add_scene`), and every block whose piece is the one already uploaded
    /// is left exactly as it is. The building fragments (HH3b's cache) follow
    /// the same rule on their own ids. Then the statics list is compacted in
    /// place when half its slots are dead, and the terrain's batched order is
    /// rebuilt. Returns `(removed, added)` block counts across both halves.
    pub fn sync_landscape(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &CpuScene,
    ) -> Result<(usize, usize), String> {
        let (mut removed, mut added) = (0usize, 0usize);
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
        let _ = self.statics.take_add_scene_timing();
        let t_release = std::time::Instant::now();
        // ---- releases first, so the peak is one square's ----
        let stale_terrain: Vec<u32> = self
            .terrain_up
            .iter()
            .filter(|(b, id)| scene.pieces.get(b).map(|p| p.id) != Some(**id))
            .map(|(b, _)| *b)
            .collect();
        for b in stale_terrain {
            self.terrain.remove_block(b);
            self.terrain_up.remove(&b);
            removed += 1;
        }
        // Item HH10: a block's statics upload lives under the STATICS id, so a
        // terrain-only rebuild (a direction-only or LOD regenerate) leaves it.
        let stale_statics: Vec<u32> = self
            .statics_up
            .iter()
            .filter(|(b, (id, _))| scene.pieces.get(b).map(|p| p.statics_id) != Some(*id))
            .map(|(b, _)| *b)
            .collect();
        // Item HH10: one pass over the slots for every stale block, not one per
        // block.
        let mut gone: Vec<std::ops::Range<usize>> = Vec::new();
        for b in stale_statics {
            if let Some((_, objects)) = self.statics_up.remove(&b) {
                gone.push(objects);
            }
        }
        let fragments: HashMap<u32, u64> =
            scene.building_fragments().map(|(b, f)| (b, f.id)).collect();
        let stale_buildings: Vec<u32> = self
            .buildings_up
            .iter()
            .filter(|(b, (id, _))| fragments.get(b) != Some(id))
            .map(|(b, _)| *b)
            .collect();
        for b in stale_buildings {
            if let Some((_, objects)) = self.buildings_up.remove(&b) {
                self.building_cells_up
                    .retain(|_, r| !(objects.start <= r.start && r.end <= objects.end));
                gone.push(objects);
            }
            self.building_rooms.retain(|_, r| r.block != b);
            self.building_gens.remove(&b);
        }
        self.statics.remove_objects_batch(&gone);
        self.last_sync.ms_release = ms(t_release);
        let t_compact = std::time::Instant::now();
        // HH1b's compaction cue, done in place: half the slots dead.
        if self.statics.dead_slots() * 2 > self.statics.slot_count() {
            self.statics.compact(queue);
            self.last_sync.compacted = true;
        }
        self.last_sync.ms_compact = ms(t_compact);
        let t_rebake = std::time::Instant::now();
        // §3.5.3: a landscape-detail change re-baked every surface in place —
        // the device's copies are re-uploaded under the same keys.
        if scene.textures_gen != self.textures_gen {
            self.terrain
                .rebake_textures(device, queue, &scene.textures)
                .map_err(|e| e.to_string())?;
            self.textures_gen = scene.textures_gen;
        }
        self.last_sync.ms_rebake = ms(t_rebake);
        // ---- then the fetched / regenerated blocks ----
        for (b, p) in &scene.pieces {
            if self.terrain_up.get(b) != Some(&p.id) {
                let t_one = std::time::Instant::now();
                // `render/lighting.md` §3.7.1: a block rebuilt by `update_block`
                // runs `calc_lighting` under the current landscape lighting.
                let lit = match (self.terrain_lighting, scene.lscape.get(*b)) {
                    (Some(l), Some(block)) => {
                        let mut t = p.terrain.clone();
                        t.set_block_colors(0, &land_colors(&block.terrain, &l));
                        Some(t)
                    }
                    _ => None,
                };
                let piece = lit.as_ref().unwrap_or(&p.terrain);
                self.terrain
                    .add_block(device, queue, piece.blocks[0], piece, &scene.textures)
                    .map_err(|e| e.to_string())?;
                self.terrain_up.insert(*b, p.id);
                self.terrain_lattice_up.insert(*b, p.lattice);
                added += 1;
                self.last_sync.ms_terrain_add += ms(t_one);
            } else if self.terrain_lattice_up.get(b) != Some(&p.lattice) {
                // Item BC1: the direction-only arm — the slot's positions, in place.
                self.terrain
                    .rewrite_positions(p.terrain.blocks[0], &p.terrain);
                self.terrain_lattice_up.insert(*b, p.lattice);
            }
            if self.statics_up.get(b).map(|(id, _)| *id) != Some(p.statics_id) {
                let t_one = std::time::Instant::now();
                let base = self.statics.next_object();
                self.statics.add_scene(device, queue, &p.statics);
                self.statics_up
                    .insert(*b, (p.statics_id, base..base + p.statics.objects));
                self.last_sync.ms_statics_add += ms(t_one);
                self.last_sync.statics_scenes_added += 1;
            }
        }
        let t_frag = std::time::Instant::now();
        use ac_render::statics::LightMode;
        for (b, f) in scene.building_fragments() {
            if self.buildings_up.get(&b).map(|(id, _)| *id) != Some(f.id) {
                let base = self.statics.next_object();
                let remap = self.statics.add_scene(device, queue, &f.scene);
                self.buildings_up
                    .insert(b, (f.id, base..base + f.scene.objects));
                for (c, r) in f.cells.iter().zip(&f.cell_objects) {
                    self.building_cells_up
                        .insert(*c, base + r.start..base + r.end);
                }
                self.last_sync.fragments_added += 1;
                // HH13c: the fragment's rooms, addressable for the first-draw
                // burn — the bytes uploaded are the compose's (`cpu_burn_gen`).
                self.building_rooms.retain(|_, r| r.block != b);
                for it in f
                    .scene
                    .opaque
                    .iter()
                    .chain(&f.scene.clip)
                    .chain(&f.scene.alpha)
                    .filter(|it| it.light_mode == LightMode::CellGeometry)
                {
                    if self.building_rooms.contains_key(&it.cell) {
                        continue;
                    }
                    let Some(&mesh) = remap.get(it.mesh) else {
                        continue;
                    };
                    self.building_rooms.insert(
                        it.cell,
                        BuildingRoomUp {
                            mesh,
                            data: f.scene.meshes[it.mesh].clone(),
                            cell: it.cell,
                            frame: it.frame,
                            block: b,
                            burned_gen: f.cpu_burn_gen,
                        },
                    );
                }
                self.building_gens.insert(b, (f.burn_gen, f.relit_gen));
                continue;
            }
            // A KEPT fragment (same id): a count change MARKED it — the
            // rooms burn at their first draw (`building_gens` carries the
            // demand) — and its object parts' re-selected light slots are
            // rewritten in place, never the scene re-added.
            let (had_burn, had_relit) = self.building_gens.get(&b).copied().unwrap_or((0, 0));
            if had_burn != f.burn_gen {
                self.last_sync.fragments_marked += 1;
            }
            if had_relit != f.relit_gen {
                let t_relit = std::time::Instant::now();
                if let Some((_, range)) = self.buildings_up.get(&b).cloned() {
                    let mut lights: HashMap<(usize, usize), Vec<ac_world::block::BlockLight>> =
                        HashMap::new();
                    for it in f
                        .scene
                        .opaque
                        .iter()
                        .chain(&f.scene.clip)
                        .chain(&f.scene.alpha)
                        .filter(|it| it.light_mode != LightMode::OutdoorObject)
                    {
                        lights.insert((range.start + it.object, it.part), it.lights.clone());
                    }
                    self.statics
                        .set_objects_lights(device, queue, range, |o, part| {
                            lights.get(&(o, part)).cloned()
                        });
                }
                self.last_sync.fragments_relit += 1;
                self.last_sync.ms_fragments_relit += ms(t_relit);
            }
            self.building_gens.insert(b, (f.burn_gen, f.relit_gen));
        }
        self.building_lights = scene.buildings.lights.clone();
        self.last_sync.ms_fragments_add = ms(t_frag);
        let (m, mt, it) = self.statics.take_add_scene_timing();
        self.last_sync.ms_statics_meshes = m;
        self.last_sync.ms_statics_materials = mt;
        self.last_sync.ms_statics_items = it;
        let t_commit = std::time::Instant::now();
        self.terrain.commit(device);
        self.last_sync.ms_commit = ms(t_commit);
        self.last_sync.blocks_removed = removed;
        self.last_sync.blocks_added = added;
        self.landscape_gen = scene.landscape_gen;
        // Item TC1 (`cells.md` §3.5.2.1): a composite the scene let go leaves the device
        // in the same step.
        self.terrain
            .retain_textures(|c| scene.textures.contains_key(&c));
        Ok((removed, added))
    }

    /// **Item TC1** — after LAND_BLOCK's free list destroyed a parked block and the scene
    /// dropped the composites it alone named ([`CpuScene::sweep_composites`]): their
    /// device textures go in the same step. Answers how many.
    pub fn sweep_composites(&mut self, scene: &CpuScene) -> usize {
        self.terrain
            .retain_textures(|c| scene.textures.contains_key(&c))
    }

    /// **The frame's sky and landscape light onto the device**, before
    /// [`Self::record`] — the window and every capture alike. The terrain is
    /// re-lit when the landscape lighting changed (`LScape::set_landscape_lighting`
    /// runs `calc_lighting` on every resident block, `render/lighting.md`
    /// §3.7.1); the sky pass's renderer is rebuilt when `GameSky`'s object set
    /// changed (`CreateDeletePhysicsObjects` destroyed or made one — a serial
    /// list differs), each object instantiated as `makeObject` makes it (the
    /// DataId range decides GfxObj vs Setup, `dat/landblock.md` §3.8) and every
    /// subset routed inline (`SceneParams::sky_pass`).
    pub fn prepare_atmosphere(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        dats: &mut Dats,
        scene: &CpuScene,
        plan: &FramePlan,
    ) -> Result<(), String> {
        if plan.lighting != self.terrain_lighting {
            self.terrain_lighting = plan.lighting;
            if let Some(l) = plan.lighting {
                self.terrain
                    .relight(|bw| scene.lscape.get(bw).map(|b| land_colors(&b.terrain, &l)));
            }
        }
        let swept = plan.sky_particles.sweep;
        if let Some((sky, objects)) = self.build_sky_pass(
            device,
            queue,
            dats,
            &plan.sky_draws,
            &plan.sky_particles,
            &self.sky_objects,
            self.sky_swept[0],
        )? {
            self.sky = sky;
            self.sky_objects = objects;
            self.sky_posed[0] = None;
        }
        self.sky_swept[0] = Some(swept);
        if let Some((sky, objects)) = self.build_sky_pass(
            device,
            queue,
            dats,
            &plan.sky_after_draws,
            &plan.sky_particles,
            &self.sky_after_objects,
            self.sky_swept[1],
        )? {
            self.sky_after = sky;
            self.sky_after_objects = objects;
            self.sky_posed[1] = None;
        }
        self.sky_swept[1] = Some(swept);
        Ok(())
    }

    /// Item OP3: forget both sky passes' held object lists, so the next
    /// [`Self::prepare_atmosphere`] rebuilds them under the current preferences.
    pub fn forget_sky(&mut self) {
        self.sky_objects.clear();
        self.sky_after_objects.clear();
        self.sky_swept = [None; 2];
    }

    /// One sky pass's renderer from its objects and the sweep's particle parts — `None`
    /// when the structure equals `held`'s (nothing destroyed or made: no sky object, no
    /// emitter), else the rebuilt renderer (`None` inside for an empty list) and its
    /// per-object parts. **Item RW5:** a frame compares only its objects; the particle
    /// structure is compared when a sweep wrote the particles since `swept`.
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    fn build_sky_pass(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        dats: &mut Dats,
        objects: &[SkyDraw],
        particles: &SkyParticles,
        held: &[(SkyEntry, SkyParts)],
        swept: Option<u64>,
    ) -> Result<Option<(Option<StaticsRenderer>, Vec<(SkyEntry, SkyParts)>)>, String> {
        let held_objects = held
            .iter()
            .filter(|(s, _)| matches!(s, SkyEntry::Object(_)))
            .map(|(s, _)| *s);
        if swept == Some(particles.sweep) && objects.iter().map(|o| o.id).eq(held_objects) {
            return Ok(None);
        }
        let list = sky_structure(objects, &particles.parts);
        if list.iter().map(|o| o.id).eq(held.iter().map(|(s, _)| *s)) {
            return Ok(None);
        }
        if list.is_empty() {
            return Ok(Some((None, Vec::new())));
        }
        let mut objects = Vec::with_capacity(list.len());
        let mut instances = Vec::with_capacity(list.len());
        for o in &list {
            let kind = if ac_dat::did::divine_type(o.gfx) == ac_dat::did::DB_TYPE_SETUP {
                ac_world::block::StaticKind::Setup
            } else {
                ac_world::block::StaticKind::GfxObj
            };
            let placement = ac_world::block::StaticPlacement {
                did: o.gfx,
                kind,
                cell: SKY_CELL,
                frame: ac_dat::setup::Frame::IDENTITY,
            };
            let inst = {
                let d = dats.parts_mut();
                d.mesh_cache.instantiate(d.portal, &placement)
            }
            .map_err(|e| format!("sky object {:#010X}: {e}", o.gfx.raw()))?;
            objects.push((
                o.id,
                inst.parts.iter().map(|p| (p.frame, p.scale)).collect(),
            ));
            instances.push(inst);
        }
        let params = ac_render::statics::SceneParams {
            sky_pass: true,
            ..Default::default()
        };
        let sky_scene =
            ac_render::statics::build_statics_scene_shared(&instances, &params, |did| {
                dats.material(did)
            })
            .map_err(|e| format!("sky: {e}"))?;
        let mut sky =
            StaticsRenderer::new_sky_pass(device, queue, self.format, &sky_scene, self.prefs);
        sky.set_uploads(self.uploads.clone());
        Ok(Some((Some(sky), objects)))
    }

    /// (dead slots, total slots) of the landscape statics list — the
    /// compaction ratio a probe reports.
    pub fn statics_occupancy(&self) -> (usize, usize) {
        (self.statics.dead_slots(), self.statics.slot_count())
    }

    /// The format these renderers draw into.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// **HH7 — the crossing on the device** (`world/objects.md` §3.8.1): bring
    /// the cells renderer to the scene's cell pieces the way
    /// [`Self::sync_landscape`] brings the landscape to its blocks. A cell whose
    /// piece is gone or was re-expanded is released (its objects dead); a kept
    /// cell is left exactly as it is — its meshes, materials, places and room
    /// burn — except that its props' eight light slots are rewritten in place
    /// when the list moved (`render/lighting.md` §3.6.3); a newly wanted cell's
    /// piece is added, in the visible set's order. Compacted in place when half
    /// the slots are dead. No renderer is rebuilt. Returns `(released, added)`.
    ///
    /// **HH7b:** a cell PARKED on the CELL free list (`dats.cell_cache()`,
    /// `world/objects.md` §3.8.0) keeps its upload — meshes, materials, slots,
    /// room burn — exactly as a parked `CEnvCell` keeps its record, and is simply
    /// not drawn (no walk reaches it); only a destroyed cell is released here.
    pub fn sync_cells(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        dats: &Dats,
        scene: &CpuScene,
    ) -> (usize, usize) {
        // **Item DC1:** a parked cell keeps its upload only while its block is
        // RESIDENT — in the landscape square, or the block the scene stands in (a
        // dungeon's). One a teleport left a world away can never be walked to
        // before it would be re-fetched, and its block's delta row would be a
        // coordinate far past the render range (`render/camera.md` §3.13); it is
        // released like a destroyed cell.
        let near = |c: u32| scene.lscape.contains(c >> 16) || c >> 16 == scene.block_word;
        let kept = |c: u32, id: u64| dats.cell_cache_ref().holds(c, id) && near(c);
        let any_parked = self.cells_up.iter().any(|(c, u)| kept(*c, u.id));
        if scene.indoor.is_none() && !any_parked {
            self.cells = None;
            self.cells_up.clear();
            return (0, 0);
        }
        let (format, prefs) = (self.format, self.prefs);
        let uploads = self.uploads.clone();
        let cells = self.cells.get_or_insert_with(|| {
            let mut r = StaticsRenderer::new_with(
                device,
                queue,
                format,
                &ac_render::statics::StaticsScene::default(),
                prefs,
            );
            r.set_uploads(uploads);
            r
        });
        // ---- the flush: what the new position does not want ----
        let stale: Vec<u32> = self
            .cells_up
            .iter()
            .filter(|(c, u)| {
                scene.cell_pieces.get(c).map(|p| p.id) != Some(u.id) && !kept(**c, u.id)
            })
            .map(|(c, _)| *c)
            .collect();
        let released = stale.len();
        for c in stale {
            if let Some(u) = self.cells_up.remove(&c) {
                cells.remove_objects(u.objects);
            }
        }
        if cells.dead_slots() * 2 > cells.slot_count() {
            cells.compact(queue);
        }
        // ---- the promoted: kept as they are (item FX3) ----
        // A kept cell's props are not re-lit at the crossing: `render/lighting.md`
        // §3.2.2's per-mesh selection runs per draw ([`Self::reselect_object_lights`]).
        // ---- the newly wanted, in the visible set's order ----
        let mut added = 0;
        for c in &scene.cell_order {
            if self.cells_up.contains_key(c) {
                continue;
            }
            let Some(p) = scene.cell_pieces.get(c) else {
                continue;
            };
            let base = cells.next_object();
            let remap = cells.add_scene(device, queue, &p.scene);
            let room = p
                .scene
                .opaque
                .iter()
                .chain(&p.scene.clip)
                .chain(&p.scene.alpha)
                .find(|it| it.light_mode == ac_render::statics::LightMode::CellGeometry)
                .and_then(|it| {
                    Some(RoomUp {
                        mesh: *remap.get(it.mesh)?,
                        data: p.scene.meshes[it.mesh].clone(),
                        cell: it.block,
                        frame: it.frame,
                        burned: None,
                        gen: p.burn_gen,
                    })
                });
            self.cells_up.insert(
                *c,
                CellUp {
                    id: p.id,
                    objects: base..cells.next_object(),
                    room,
                },
            );
            added += 1;
        }
        if let Some(indoor) = scene.indoor.as_ref() {
            self.cell_lights = indoor.lights.clone();
            self.cell_lights_gen = scene.lights_gen;
        }
        (released, added)
    }

    /// **`render/lighting.md` §3.4's trigger, per DRAWN room** (HH7).
    /// `DrawEnvCell` burns the cell's own mesh every time the cell is drawn,
    /// skipping it when `burnedInStaticLights` holds the current static-light
    /// COUNT (`0x80 | count & 0x7F`). A room's first draw burns against the
    /// list then in force — skipped here when that is the list it was expanded
    /// under, which is the same bytes — and after that it re-burns only when the
    /// count moved. The drawn cells are the walk's order — every reached cell
    /// draws whole (item PV1). Answers how many rooms were re-burned.
    fn burn_drawn_rooms(&mut self, queue: &wgpu::Queue, plan: &FramePlan) -> usize {
        let (Some(clip), Some(cells)) = (plan.cell_clip.as_ref(), self.cells.as_mut()) else {
            return 0;
        };
        let count = (self.cell_lights.len() & 0x7F) as u8;
        let mut n = 0;
        for cell in clip.order() {
            let Some(room) = self.cells_up.get_mut(cell).and_then(|u| u.room.as_mut()) else {
                continue;
            };
            if room.burned == Some(count) {
                continue;
            }
            if room.burned.is_none() && room.gen == self.cell_lights_gen {
                room.burned = Some(count);
                continue;
            }
            let vs: Vec<([f32; 3], [f32; 3])> = room
                .data
                .vertices
                .iter()
                .map(|v| (v.pos, v.normal))
                .collect();
            let words = ac_render::lighting::burn_static_lights(
                &vs,
                room.cell,
                &room.frame,
                &self.cell_lights,
                ac_render::lighting::STATIC_LIGHT_FACTOR_DEFAULT,
            );
            for (v, d) in room.data.vertices.iter_mut().zip(&words) {
                v.diffuse = [(d >> 16) as u8, (d >> 8) as u8, *d as u8, (d >> 24) as u8];
            }
            room.data.rekey();
            cells.rewrite_mesh(queue, room.mesh, &room.data);
            room.burned = Some(count);
            room.gen = self.cell_lights_gen;
            n += 1;
        }
        n
    }

    /// **Item HH13c — `crossing.md` §2 row 3 for the building interiors an
    /// OUTDOOR frame draws through their doorways** (`plan.building_clips`,
    /// `portals.md` §4.3 (i)): a room whose fragment was MARKED by a
    /// static-light count change (`BuildingBlock::burn_gen` moved past the
    /// generation its device bytes hold) is burned the first time it is
    /// drawn — `burn_static_lights` over the cell's own vertices under the
    /// frame's static list, the same bytes the eager re-burn wrote — and
    /// written over its device record in place (one `write_buffer` of the
    /// mesh's vertices). A marked room nobody draws costs nothing. Answers
    /// how many rooms burned.
    fn burn_drawn_building_rooms(&mut self, queue: &wgpu::Queue, plan: &FramePlan) -> usize {
        let mut n = 0;
        for (_, clip) in &plan.building_clips {
            for cell in clip.order() {
                let Some(room) = self.building_rooms.get_mut(cell) else {
                    continue;
                };
                let wanted = self
                    .building_gens
                    .get(&room.block)
                    .map_or(room.burned_gen, |g| g.0);
                if room.burned_gen == wanted {
                    continue;
                }
                let vs: Vec<([f32; 3], [f32; 3])> = room
                    .data
                    .vertices
                    .iter()
                    .map(|v| (v.pos, v.normal))
                    .collect();
                let words = ac_render::lighting::burn_static_lights(
                    &vs,
                    room.cell,
                    &room.frame,
                    &self.building_lights,
                    ac_render::lighting::STATIC_LIGHT_FACTOR_DEFAULT,
                );
                for (v, d) in room.data.vertices.iter_mut().zip(&words) {
                    v.diffuse = [(d >> 16) as u8, (d >> 8) as u8, *d as u8, (d >> 24) as u8];
                }
                room.data.rekey();
                self.statics.rewrite_mesh(queue, room.mesh, &room.data);
                room.burned_gen = wanted;
                n += 1;
            }
        }
        n
    }

    /// **Item HH13c** — a gate's witness of the building rooms' burn state:
    /// per cell `(block, the generation its device bytes hold, the generation
    /// its fragment demands, its vertex diffuse bytes)`.
    pub fn debug_building_burns(&self) -> Vec<BuildingBurnRow> {
        let mut v: Vec<BuildingBurnRow> = self
            .building_rooms
            .iter()
            .map(|(c, r)| {
                let wanted = self
                    .building_gens
                    .get(&r.block)
                    .map_or(r.burned_gen, |g| g.0);
                (
                    *c,
                    r.block,
                    r.burned_gen,
                    wanted,
                    r.data.vertices.iter().map(|v| v.diffuse).collect(),
                )
            })
            .collect();
        v.sort_by_key(|r| r.0);
        v
    }

    /// HH7's invariant, read-only: every resident cell's room burn state —
    /// `(cell, the count it last burned at, the list its bytes were burned
    /// under)` — and the list generation in force.
    pub fn debug_room_burns(&self) -> (Vec<(u32, Option<u8>, u64)>, u64) {
        let mut v: Vec<(u32, Option<u8>, u64)> = self
            .cells_up
            .iter()
            .filter_map(|(c, u)| u.room.as_ref().map(|r| (*c, r.burned, r.gen)))
            .collect();
        v.sort_unstable();
        (v, self.cell_lights_gen)
    }

    /// HH7b's invariant, read-only: one cell's upload — the piece it came from
    /// and its objects in the cells renderer — parked or resident.
    pub fn debug_cell_up(&self, cell: u32) -> Option<(u64, std::ops::Range<usize>)> {
        self.cells_up.get(&cell).map(|u| (u.id, u.objects.clone()))
    }

    /// Re-upload for a new [`CpuScene`] — the block-crossing / cell-crossing
    /// rebuild. The dynamics list is left alone: it is rebuilt on its own
    /// cadence off the session, not off the scene.
    ///
    /// **The landscape half is touched only when the scene's `landscape_gen`
    /// moved, and then per block** ([`WorldGpu::sync_landscape`], HH3c). A
    /// cell crossing that kept its load point (`cells.md` §3.8 step 3) hands
    /// back the same generation, and the 289 blocks of terrain, their textures
    /// and every landscape static stay on the device as they are — measured at
    /// 101 ms per crossing before this. The cells half and §4.3 (h)'s stamp are
    /// the scene's and are always rebuilt. Answers the sync's (released, added)
    /// block counts when the landscape moved.
    pub fn rebuild_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        dats: &Dats,
        scene: &CpuScene,
    ) -> Result<Option<(usize, usize)>, String> {
        let mut synced = None;
        let mut landscape = Ok(());
        self.last_sync = SyncTiming::default();
        if scene.landscape_gen != self.landscape_gen {
            // Item PB1: `ChangePosition` (`portals.md` §4.1) does its cell work
            // — `grab_visible_cells`, `flush_cells` — after the landscape arm
            // and whatever that arm did; a landscape half this device could not
            // bring over is reported, and the cells and the stamps below are
            // brought over regardless, so a refused terrain surface can never
            // again leave a room off the device.
            match self.sync_landscape(device, queue, scene) {
                Ok(s) => synced = Some(s),
                Err(e) => landscape = Err(e),
            }
            // A moved load point moves every slot of §4.3.2's order.
            self.order = Default::default();
        }
        self.square = square_of(scene);
        self.stamp_doorways = stamp_doorways_of(scene);
        self.stamp_runs = stamp_runs_of(&self.stamp_doorways);
        let t_cells = std::time::Instant::now();
        self.sync_cells(device, queue, dats, scene);
        self.last_sync.ms_cells = t_cells.elapsed().as_secs_f64() * 1000.0;
        let t_stamps = std::time::Instant::now();
        self.portal_stamp = PortalStamp::new(device, self.format, &stamp_polys(dats, scene));
        self.building_stamp = PortalStamp::with_mode(
            device,
            self.format,
            &building_stamp_polys(scene),
            StampMode::BuildingPortal,
        );
        self.last_sync.ms_stamps = t_stamps.elapsed().as_secs_f64() * 1000.0;
        landscape?;
        Ok(synced)
    }

    /// Whether the landscape half on the device is `gen` — the timing row's
    /// gate reads it to prove a same-load-point crossing re-uploaded nothing.
    /// **Item TEXV1** — the world's renderers' answer to `DBCache::GetDBOCache(6)->
    /// GetIfUsing(id)` for a GfxObj (`render/sky.md` §3.6.2, §3.12 (c)): a live device mesh
    /// built from it on the landscape half, the cells, the dynamics or either sky pass.
    /// One lookup per renderer.
    pub fn holds_gfx(&self, id: DataId) -> bool {
        self.statics.holds_gfx(id)
            || self.cells.as_ref().is_some_and(|r| r.holds_gfx(id))
            || self.dynamics.as_ref().is_some_and(|r| r.holds_gfx(id))
            || self.sky.as_ref().is_some_and(|r| r.holds_gfx(id))
            || self.sky_after.as_ref().is_some_and(|r| r.holds_gfx(id))
    }

    /// Item TEXV1: this frame's registry totals to every world renderer
    /// ([`StaticsRenderer::set_uv_deltas`]).
    fn set_uv_deltas(&self, uv: &[(DataId, [f32; 2])]) {
        self.statics.set_uv_deltas(uv);
        for r in [&self.cells, &self.dynamics, &self.sky, &self.sky_after]
            .into_iter()
            .flatten()
        {
            r.set_uv_deltas(uv);
        }
    }

    pub fn holds_landscape(&self, gen: u64) -> bool {
        self.landscape_gen == gen
    }

    /// Move one object of the dynamics list by a rigid delta —
    /// `StaticsRenderer::set_object_delta` on the list, `physics/animation.md`
    /// §3.11's per-sweep `draw_pos` copy. Returns the item slots rewritten; 0
    /// when there is no list or the object is not in it.
    pub fn pose_dynamic(&self, queue: &wgpu::Queue, object: usize, delta: Mat4) -> usize {
        self.dynamics
            .as_ref()
            .map_or(0, |d| d.set_object_delta(queue, object, delta))
    }

    /// Item SA1: re-pose ONE landblock static (LBI or scenery) — object `index` of
    /// `block`'s statics piece — at its posed part transforms
    /// (`StaticsRenderer::set_object_pose`, block-local to that block). Returns
    /// the slots written; 0 when the block's piece is not up or the index is out
    /// of its range.
    pub fn pose_static(
        &self,
        queue: &wgpu::Queue,
        block: u32,
        index: usize,
        parts: &[(Mat4, Mat4)],
        origin: [f32; 3],
    ) -> usize {
        let Some((_, objects)) = self.statics_up.get(&block) else {
            return 0;
        };
        let object = objects.start + index;
        if object >= objects.end {
            return 0;
        }
        self.statics.set_object_pose(queue, object, parts, origin)
    }

    /// **Item STANIM1** — re-pose ONE cell (EnvCell) static, static `index` of
    /// `count` in `cell`'s record, at its posed part transforms: every upload
    /// that draws it — the cells half's piece (the indoor frame) and the
    /// building fragment that holds the cell (the outdoor frame looking in).
    /// Both number a cell's objects as `buildings::cell_scene` does, the room
    /// (when there is one) and then the statics in record order, so the static
    /// is object `end − count + index` of the cell's range. `physics/animation.md`
    /// §3.18 item 3: `UpdatePartsInternal` re-poses an EnvCell static as it does
    /// a landblock one, and each draw reads the part's current frame. Returns
    /// the slots written.
    pub fn pose_cell_static(
        &self,
        queue: &wgpu::Queue,
        cell: u32,
        (index, count): (usize, usize),
        parts: &[(Mat4, Mat4)],
        origin: [f32; 3],
    ) -> usize {
        let object = |r: &std::ops::Range<usize>| {
            (index < count && r.len() >= count).then(|| r.end - count + index)
        };
        let mut n = 0;
        if let (Some(cells), Some(u)) = (self.cells.as_ref(), self.cells_up.get(&cell)) {
            if let Some(o) = object(&u.objects) {
                n += cells.set_object_pose(queue, o, parts, origin);
            }
        }
        if let Some(o) = self.building_cells_up.get(&cell).and_then(object) {
            n += self.statics.set_object_pose(queue, o, parts, origin);
        }
        n
    }

    /// Re-pose ONE uploaded dynamic's parts — the animated door
    /// (`StaticsRenderer::set_object_part_transforms`).
    pub fn pose_dynamic_parts(
        &self,
        queue: &wgpu::Queue,
        object: usize,
        parts: &[(Mat4, Mat4)],
    ) -> usize {
        self.dynamics
            .as_ref()
            .map_or(0, |d| d.set_object_part_transforms(queue, object, parts))
    }

    /// HH5: ONE dynamic posed at its fresh instantiation
    /// (`StaticsRenderer::set_object_pose`) — the parts' `(model, rot)` and the
    /// object origin, block-local to its uploaded block.
    pub fn pose_dynamic_exact(
        &self,
        queue: &wgpu::Queue,
        object: usize,
        parts: &[(Mat4, Mat4)],
        origin: [f32; 3],
    ) -> usize {
        self.dynamics
            .as_ref()
            .map_or(0, |d| d.set_object_pose(queue, object, parts, origin))
    }

    /// `collision.md` §3.8.1(h) point 6, per accepted move: the PLAYER's
    /// registration, replaced wholesale — the cells whose object pass draws the
    /// body this frame (`portals.md` §5.6.2 (e)). A no-op before the first
    /// dynamics upload.
    pub fn set_player_cells(&self, object: usize, cells: &[u32]) {
        if let Some(d) = &self.dynamics {
            d.set_player_cells(Some((object, cells.to_vec())));
        }
    }

    /// The player's children (wielded items) by instance index: their
    /// registration is the player's live one (`animation.md` §3.14,
    /// `collision.md` §3.8.1(h) point 6).
    pub fn set_player_children(&self, objects: &[usize]) {
        if let Some(d) = &self.dynamics {
            d.set_player_children(objects.to_vec());
        }
    }

    /// Replace the dynamics list from an already-built scene.
    pub fn set_dynamics(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &ac_render::statics::StaticsScene,
    ) {
        let mut d = StaticsRenderer::new_with(device, queue, self.format, scene, self.prefs);
        d.set_uploads(self.uploads.clone());
        self.dynamics = Some(d);
    }

    /// HH1b: ADD one object's (or a small fragment's) draws to the dynamics
    /// list without rebuilding it. Returns the object-index base assigned — a
    /// caller tracks `gid -> base + position_in_fragment`. Creates an empty
    /// renderer if there is none yet.
    pub fn add_dynamics(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &ac_render::statics::StaticsScene,
    ) -> usize {
        let uploads = self.uploads.clone();
        let d = self.dynamics.get_or_insert_with(|| {
            let mut r = StaticsRenderer::new_with(
                device,
                queue,
                self.format,
                &ac_render::statics::StaticsScene::default(),
                self.prefs,
            );
            r.set_uploads(uploads);
            r
        });
        let base = d.next_object();
        d.add_scene(device, queue, scene);
        base
    }

    /// HH5: ONE dynamic's registration replaced on an accepted move
    /// (`collision.md` §3.8.1(h)) — its draws re-filed under `cells` in the
    /// dynamics list (`StaticsRenderer::set_object_cells`). 0 with no list or
    /// no such object.
    pub fn set_dynamic_cells(&mut self, object: usize, cells: &[u32]) -> usize {
        self.dynamics
            .as_mut()
            .map_or(0, |d| d.set_object_cells(object, cells))
    }

    /// PS2: one particle part's translucency on the dynamics list
    /// (`StaticsRenderer::set_part_translucency`). 0 with no list.
    pub fn set_dynamic_part_translucency(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object: usize,
        part: usize,
        t: f32,
    ) -> usize {
        self.dynamics.as_mut().map_or(0, |d| {
            d.set_part_translucency(device, queue, object, part, t)
        })
    }

    /// **Item FPS1** — one emitter's whole frame in ONE device write: its
    /// part poses, its anchor origin and every part's draw state together
    /// (`StaticsRenderer::set_particle_object`). It replaces
    /// `pose_dynamic_exact` + one `set_dynamic_part_nodraw` and one
    /// `set_dynamic_part_translucency` per mote, which cost one
    /// `Queue::write_buffer` call each.
    /// **Item EM2** — the dynamics list's `CPhysicsObj::CYpt` for `object`, as
    /// the last landscape draw's first pass wrote it (`StaticsRenderer::object_cypt`).
    /// Item SW3: `ShouldDrawParticles` reads it here, in place, per emitter. Item
    /// MM1 (0): `None` until a pass measured this device object.
    /// **Item SW4** — the dynamics list's per-object `CYpt` words, as a slice the sweep's
    /// `ShouldDrawParticles` indexes (`StaticsRenderer::object_measures`); empty with no list.
    pub fn dynamic_measures(&self) -> &[ac_render::statics::ObjMeasure] {
        self.dynamics.as_ref().map_or(&[], |d| d.object_measures())
    }

    pub fn dynamic_cypt(&self, object: usize) -> Option<f32> {
        self.dynamics.as_ref().and_then(|d| d.object_cypt(object))
    }

    pub fn set_dynamic_particle_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object: usize,
        parts: &[(Mat4, Mat4)],
        origin: [f32; 3],
        terms: &[(bool, f32)],
    ) -> usize {
        self.dynamics.as_mut().map_or(0, |d| {
            d.set_particle_object(device, queue, object, parts, origin, terms)
        })
    }

    /// **Item HH9** — the terrain renderer's device work since the last take:
    /// `(textures created, buffers created, queue writes)`. What
    /// `parity crossing-allocs` counts.
    pub fn take_terrain_device_counts(&self) -> (usize, usize, usize) {
        self.terrain.take_device_counts()
    }

    /// **Item SC2's sabotage knob**, for `parity part-origin` only: every
    /// renderer takes a slot with no drawing sphere for cell geometry (the
    /// pre-SC2 discriminator, A·R202). Production never calls it.
    pub fn set_objects_by_cone_pre_sc2(&mut self, on: bool) {
        self.statics.set_objects_by_cone_pre_sc2(on);
        if let Some(c) = self.cells.as_mut() {
            c.set_objects_by_cone_pre_sc2(on);
        }
        if let Some(d) = self.dynamics.as_mut() {
            d.set_objects_by_cone_pre_sc2(on);
        }
    }

    /// **Item PB1** — the pre-PB1 strict re-bake over `scene`'s texture map, for
    /// `parity portal-arrival`'s sabotage arm only. Production never calls it.
    pub fn rebake_terrain_textures_pre_pb1(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &CpuScene,
    ) -> Result<(), String> {
        self.terrain
            .rebake_textures_strict_pre_pb1(device, queue, &scene.textures)
            .map_err(|e| e.to_string())
    }

    /// **Item HH9** — `(composites held, of those unreferenced)` on the device.
    pub fn terrain_texture_residency(&self) -> (usize, usize) {
        self.terrain.texture_residency()
    }

    /// **Item HH9** — the pre-HH9 eviction, for `parity crossing-allocs`'s
    /// sabotage arm only. Production never calls it.
    pub fn evict_terrain_textures_pre_hh9(&mut self) -> usize {
        self.terrain.evict_unreferenced_textures_pre_hh9()
    }

    /// **Item FPS1** — the item-buffer `Queue::write_buffer` calls the dynamics
    /// list has made since the last take. What `parity emitter-writes` counts.
    pub fn take_dynamic_item_writes(&self) -> usize {
        self.dynamics.as_ref().map_or(0, |d| d.take_item_writes())
    }

    /// PS2d: mark a dynamics-list object as an emitter's hidden object
    /// (`PARTICLE_EMITTER_PS`, `envcell.md` §3.13.2.1(e)'s particle knee).
    pub fn set_dynamic_particle(&mut self, object: usize, on: bool) -> usize {
        self.dynamics
            .as_mut()
            .map_or(0, |d| d.set_object_particle(object, on))
    }

    /// Every dynamics-list slot's per-frame LOD / draw-frame state, read-only
    /// (`StaticsRenderer::debug_slots`) — what a check reads after `record`.
    pub fn debug_dynamic_slots(&self) -> Vec<ac_render::statics::SlotDebug> {
        self.dynamics
            .as_ref()
            .map_or_else(Vec::new, |d| d.debug_slots())
    }

    /// PS2: one particle part's NoDraw bit on the dynamics list.
    /// **Item RW1** — one dynamic part into (`on`) or out of its object's shadow cells: an
    /// emitter's slot on its emit / kill (`render/particles.md` §3.6).
    pub fn set_dynamic_part_shadowed(&mut self, object: usize, part: usize, on: bool) -> bool {
        self.dynamics
            .as_mut()
            .is_some_and(|d| d.set_part_shadowed(object, part, on))
    }

    /// **Item RW1** — every part of a dynamic object out of the cell lists (an emitter object
    /// at upload: its slots are all null until an emit).
    pub fn unshadow_dynamic_parts(&mut self, object: usize) {
        if let Some(d) = self.dynamics.as_mut() {
            d.unshadow_object_parts(object);
        }
    }

    pub fn set_dynamic_part_nodraw(&mut self, object: usize, part: usize, on: bool) -> usize {
        self.dynamics
            .as_mut()
            .map_or(0, |d| d.set_part_nodraw(object, part, on))
    }

    /// HH1b: REMOVE one object's draws from the dynamics list (its slots go
    /// dead; nothing it drew draws). Returns how many slots were marked.
    pub fn remove_dynamics(&mut self, object: usize) -> usize {
        self.dynamics
            .as_mut()
            .map_or(0, |d| d.remove_object(object))
    }

    /// **Item CR3** — a CELL CHANGE for uploaded dynamics: the objects' slots
    /// re-expressed in `cell`'s landblock in place, nothing re-created
    /// (`StaticsRenderer::set_objects_block`; `world/crossing.md` §1.2 — the
    /// player's `CPhysicsObj` changes cell and keeps its parts). Returns the
    /// slots re-celled; 0 with no list.
    pub fn reblock_dynamics(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        objects: &[usize],
        cell: u32,
    ) -> usize {
        self.dynamics
            .as_mut()
            .map_or(0, |d| d.set_objects_block(device, queue, objects, cell))
    }

    /// **Item RG1** — a REGROUP of uploaded dynamics, in place: each object re-filed under
    /// `tag` (0 = the landscape group) and `cells`, its light mode the cell's, nothing
    /// re-created (`StaticsRenderer::regroup_object`; `lighting.md` §3.6.3, `crossing.md`
    /// §1.2). Returns the draws re-filed.
    pub fn regroup_dynamics(
        &mut self,
        queue: &wgpu::Queue,
        objects: &[usize],
        tag: u32,
        cells: &[u32],
    ) -> usize {
        let Some(d) = self.dynamics.as_mut() else {
            return 0;
        };
        objects
            .iter()
            .map(|&o| d.regroup_object(queue, o, tag, cells))
            .sum()
    }

    /// **Item CR2** — several dynamics objects removed as one batch (one
    /// unreferenced-device scan): a leaving block's emitters.
    pub fn remove_dynamics_set(&mut self, objects: &[usize]) -> usize {
        self.dynamics
            .as_mut()
            .map_or(0, |d| d.remove_object_set(objects))
    }

    /// **Item HH13d — the dynamics list compacted IN PLACE** (HH1b's
    /// `StaticsRenderer::compact`, the body the landscape half has used at
    /// every half-dead sync since HH1b): the dead item slots are dropped and
    /// the live ones re-uploaded under their OBJECT indices, which do not
    /// move — `dyn_object_of`, the player's slot and his children's stay
    /// valid. Before HH13d a half-dead dynamics list was the tick's last
    /// whole-list rebuild reason. Answers how many slots were dropped.
    pub fn compact_dynamics(&mut self, queue: &wgpu::Queue) -> usize {
        self.dynamics.as_mut().map_or(0, |d| d.compact(queue))
    }

    /// **Item PF8** — the three renderers' device stores, for the crossing line.
    pub fn gpu_census(&self) -> String {
        format!(
            "landscape [{}]; cells [{}]; dynamics [{}]",
            self.statics.gpu_census(),
            self.cells
                .as_ref()
                .map_or_else(|| "none".to_string(), |c| c.gpu_census()),
            self.dynamics
                .as_ref()
                .map_or_else(|| "none".to_string(), |d| d.gpu_census()),
        )
    }

    /// **Item MM2 — S9's clock, once a frame before the draw** (`world/memory.md` S9 / S10):
    /// the device frame stamp advances and every world renderer takes `(now, stamp)`; each
    /// texture a draw binds is stamped with it (`StaticsRenderer::material_bind`).
    pub fn set_use_clock(&mut self, now: f64) {
        self.use_frame = self.use_frame.wrapping_add(1);
        let frame = self.use_frame;
        self.statics.set_use_clock(now, frame);
        for r in [
            &mut self.cells,
            &mut self.dynamics,
            &mut self.sky,
            &mut self.sky_after,
        ]
        .into_iter()
        .flatten()
        {
            r.set_use_clock(now, frame);
        }
    }

    /// **Item MM2 — `GraphicsResource::PurgeOldResources(age)`** (S10) over every world
    /// renderer's textures. Answers how many device copies were purged.
    pub fn purge_old_resources(&mut self, age: f64) -> usize {
        let mut n = self.statics.purge_old_resources(age);
        for r in [
            &mut self.cells,
            &mut self.dynamics,
            &mut self.sky,
            &mut self.sky_after,
        ]
        .into_iter()
        .flatten()
        {
            n += r.purge_old_resources(age);
        }
        // Item MM3: a device copy is the texture RECORD's, shared — one a later renderer's walk
        // purged leaves an earlier renderer's bind groups over it; they go now.
        self.statics.drop_stale_binds();
        for r in [
            &mut self.cells,
            &mut self.dynamics,
            &mut self.sky,
            &mut self.sky_after,
        ]
        .into_iter()
        .flatten()
        {
            r.drop_stale_binds();
        }
        n
    }

    /// **Item MM1 (tooling — the census's device-memory line)**: the allocator's
    /// COMMITTED bytes (every block it reserved, empty regions included) against the bytes
    /// the live objects use, and the block count — `world/memory.md` §3.6 X3 reads off the
    /// difference. `wgpu::Device::generate_allocator_report`; a backend with no report
    /// (Vulkan / GL at wgpu 25) says so. Prints only.
    pub fn device_memory_census(device: &wgpu::Device) -> String {
        match device.generate_allocator_report() {
            Some(r) => {
                let mb = |b: u64| b as f64 / 1_000_000.0;
                let empty = r.blocks.iter().filter(|b| b.allocations.is_empty()).count();
                format!(
                    "committed {:.1} MB in {} blocks ({} empty), allocated {:.1} MB to {} objects, reserved-and-unused {:.1} MB",
                    mb(r.total_reserved_bytes),
                    r.blocks.len(),
                    empty,
                    mb(r.total_allocated_bytes),
                    r.allocations.len(),
                    mb(r.total_reserved_bytes.saturating_sub(r.total_allocated_bytes)),
                )
            }
            None => "no allocator report on this backend".to_string(),
        }
    }

    /// HH1b: (dead slots, total slots) of the dynamics list — the caller's
    /// compaction cue (rebuild when too many are dead).
    pub fn dynamics_occupancy(&self) -> (usize, usize) {
        self.dynamics
            .as_ref()
            .map_or((0, 0), |d| (d.dead_slots(), d.slot_count()))
    }

    /// **Record one world frame.** The only body in the client that builds a
    /// `WorldPass`.
    ///
    /// `color_clear` is `Some` for a frame that owns its target and `None` for
    /// one drawing over something already painted (the windowed path when the
    /// portal-space tunnel has already cleared the surface).
    ///
    /// Every matrix and every clip is armed HERE, from the plan, rather than by
    /// the caller: the divergence this module exists to stop was a caller that
    /// armed three of the five. In particular `portal_stamp.set_view_proj` is
    /// armed here, and before this it was armed by `render-building` and by
    /// nothing else — the windowed path left the stamp's globals buffer at its
    /// zeroed creation value, which collapses every doorway polygon onto the
    /// origin. §4.3 (h) has therefore never drawn a pixel on screen, and that is
    /// consistent with B.11's row recording that its effect was ungated.
    // The device is the eighth argument since item W: the building stamp's
    // terrain-depth snapshot is sized to the target and made here, so a caller
    // cannot record a frame with the snapshot missing or the wrong size.
    ///
    /// **Item UB1:** after the passes are recorded, every buffer write the statics renderers
    /// took this frame (before `record` and inside it) lands in ONE upload, submitted here,
    /// before the caller submits `encoder`: the draws read exactly the bytes
    /// `queue.write_buffer` would have left (`ac_render::upload`).
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        color: &wgpu::TextureView,
        depth: &DepthTarget,
        color_clear: Option<wgpu::Color>,
        plan: &FramePlan,
    ) {
        self.record_passes(device, queue, encoder, color, depth, color_clear, plan);
        if !self.defer_uploads {
            self.uploads.lock().expect("frame uploads").submit();
        }
    }

    /// Item UB1: every write recorded since the last upload, as ONE command buffer for the
    /// caller to submit AHEAD of its frame's own in the same `submit` (`None` when nothing
    /// was written). The windowed frame calls it on every frame, drawn world or not.
    pub fn take_uploads(&self) -> Option<wgpu::CommandBuffer> {
        self.uploads.lock().expect("frame uploads").finish()
    }

    /// [`Self::record`]'s body: the passes, and the renderers' writes into the arena.
    #[allow(clippy::too_many_arguments)]
    fn record_passes(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        color: &wgpu::TextureView,
        depth: &DepthTarget,
        color_clear: Option<wgpu::Color>,
        plan: &FramePlan,
    ) {
        // `camera.md` §3.13: every renderer is handed the view-projection in
        // the VIEWER's block space and the viewer's cell, and rebuilds its
        // block-delta table against it — every frame, unconditionally
        // (§3.13.5), never on a cell change. The terrain's vertices are
        // block-local; its offset is `DrawBlock`'s identity-frame push.
        let viewer_cell = plan.viewer_cell;
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut rt = RecordTiming::default();
        let t_phase = std::time::Instant::now();
        self.terrain
            .set_view_proj(queue, plan.view_proj, viewer_cell);
        self.statics
            .set_view_proj(queue, plan.view_proj, &plan.sky, viewer_cell);
        if let Some(c) = &self.cells {
            c.set_view_proj(queue, plan.view_proj, &plan.sky, viewer_cell);
        }
        if let Some(d) = &self.dynamics {
            d.set_view_proj(queue, plan.view_proj, &plan.sky, viewer_cell);
        }
        // `render/lighting.md` §3.8.4: fog is a device state — one set of values
        // for every fixed-function triangle of the frame (terrain, objects,
        // cells, dynamics alike).
        self.terrain.set_fog(queue, &plan.fog);
        self.statics.set_fog(queue, &plan.fog);
        if let Some(c) = &self.cells {
            c.set_fog(queue, &plan.fog);
        }
        if let Some(d) = &self.dynamics {
            d.set_fog(queue, &plan.fog);
        }
        // Item BC1: the doorway stamp clipped to this frame's regions (`portals.md` §8.1 (d)).
        self.portal_stamp.set_view_clip(
            device,
            queue,
            plan.view_proj,
            viewer_cell,
            plan.cell_clip.as_ref(),
        );
        // `render/sky.md` §3.2: the sky pass's own device state — the far plane
        // ×4, fog forced to `m_override_enabled` (off), the sun and the ambient —
        // and §3.6's per-frame object state: the Frame `CalcFrame` built (the
        // quaternion alone, origin zero), the three terms, the UV delta. Every
        // object carries the viewer's cell, so its block term is zero and it
        // draws at the viewer's LANDBLOCK origin (§3.4(c)); `SKY_CELL` is that
        // one block on the device.
        // Item RW5: a pass's particle parts are posed from the sweep's write — once per write
        // (and once more for a rebuilt renderer), never per frame.
        let swept = plan.sky_particles.sweep;
        let sky_on = pose_sky_pass(
            queue,
            self.sky.as_mut(),
            &self.sky_objects,
            &plan.sky_draws,
            (self.sky_posed[0] != Some(swept)).then_some(&plan.sky_particles.parts[..]),
            plan,
        );
        if sky_on {
            self.sky_posed[0] = Some(swept);
        }
        // Pass 1, the same state (§3.2).
        let sky_after_on = pose_sky_pass(
            queue,
            self.sky_after.as_mut(),
            &self.sky_after_objects,
            &plan.sky_after_draws,
            (self.sky_posed[1] != Some(swept)).then_some(&plan.sky_particles.parts[..]),
            plan,
        );
        if sky_after_on {
            self.sky_posed[1] = Some(swept);
        }
        rt.ms_sky = ms(t_phase);
        let t_phase = std::time::Instant::now();
        // **`UpdateObjCell`, once a frame, before the objects are drawn**
        // (`world/envcell.md` §3.13.3 step 1).
        //
        // `RenderDeviceD3D::DrawObjCellForDummies` calls `UpdateObjCell` FIRST,
        // which walks the cell's shadow-object list calling
        // `CPhysicsObj::UpdateViewerDistance` on each and fans out to every
        // part — so `deg_level` is recomputed immediately before the cell's
        // objects draw, and `CPhysicsPart::Draw` then returns at
        // `gfxobj[deg_level] == NULL`. `UpdateObjCell` has exactly two call
        // sites image-wide, that one and `DrawBlock`, so the rule is the same
        // outdoors.
        //
        // It has to be per-frame and not a build-time filter: §3.13.4's reveal
        // flips *inside* a frame, because the examine viewport sets the global
        // for its own draw and restores a saved value.
        //
        // **All three lists** (WL3): the dynamics too — the player's own parts
        // are pinned at level 0 / mode 1 inside (`player_iid`, §3.13.2.1(d)),
        // and everything else, a wielded sword included, takes its LOD and its
        // billboard like any static.
        //
        // It lives HERE and not at a caller because a capture that skipped it
        // would be a picture of a path production does not run — and until this
        // module there were two callers and only one of them ran it.
        //
        // **Item LV1** — `DrawBlock`'s pass 1 runs `UpdateObjCell` only for a
        // cell whose `in_view` word is not `OUTSIDE`, and `LScape::draw` calls
        // `DrawBlock` only for such a block (`world/cells.md` §3.8.2(h) 5, (k)):
        // an object registered in no cell in view keeps the distance, level and
        // draw frame it holds. An EnvCell is always in view (`CObjCell::IsInView`
        // is the constant 1), so the cells renderer takes no gate.
        //
        // **Item PF4** — indoors, `DrawObjCellForDummies` runs `UpdateObjCell` for a cell it
        // DRAWS (`envcell.md` §3.13.2.1(k)): an object filed only in EnvCells this frame does
        // not draw is not re-measured (the frame that draws its cell measures it first).
        let mut drawn = std::mem::take(&mut self.drawn_env);
        drawn.clear();
        if let Some(clip) = &plan.cell_clip {
            drawn.extend(clip.drawn_cells().iter().copied());
        }
        for (_, clip) in &plan.building_clips {
            drawn.extend(clip.order().iter().copied());
        }
        // Item LW1: the degrade pass takes the cells as lists — the land
        // view's in-view cells (§3.8.2's word) and the drawn interiors — and
        // touches no object outside them. No land view: no land gating, every
        // land object measured (as the closure's `true` did before).
        let mut env_list = std::mem::take(&mut self.drawn_env_list);
        env_list.clear();
        env_list.extend(drawn.iter().copied());
        // Item DOOR7 (`envcell.md` §3.13.2.1(l)): the in-view land cells in the frame's
        // order, with the positions that decide which visit's arm each part draws with.
        let mut visits = std::mem::take(&mut self.visit_order);
        self.visit_order(plan, &mut visits);
        let land_visits = plan.land_view.is_some().then_some(&visits);
        // The statics renderer draws no pass 3 (the cells renderer is `DrawInside`'s).
        self.statics.update_degrades_where(
            &plan.viewer,
            &plan.degrades,
            land_visits,
            Some(&env_list[..]),
            false,
        );
        // `Render::viewer_pos` for the per-cell part sort (`portals.md`
        // §4.3.2(j)), measured as `envcell.md` §3.13.2.1 measures it.
        self.statics.set_viewer(plan.viewer);
        if let Some(c) = &self.cells {
            c.set_viewer(plan.viewer);
        }
        if let Some(d) = &self.dynamics {
            d.set_viewer(plan.viewer);
        }
        self.statics
            .set_cell_clip(plan.cell_clip.clone(), plan.base);
        // Item PF5 — `RenderDeviceD3D::DrawMesh`'s per-part `viewconeCheck` for the
        // landscape's objects (`render/pipeline.md` §3.9.9, §3.10.6.1(c)).
        self.statics
            .set_land_views(plan.viewer_cell, &plan.land_views);
        if let Some(d) = &self.dynamics {
            d.set_land_views(plan.viewer_cell, &plan.land_views);
        }
        // HH7 — `render/lighting.md` §3.4: `DrawEnvCell` burns a drawn room
        // whose cached count is not the list's. HH13c: and a MARKED building
        // interior drawn through its doorway on an outdoor frame.
        let t_burns = std::time::Instant::now();
        let mut burned = 0;
        if plan.indoor {
            burned += self.burn_drawn_rooms(queue, plan);
        }
        burned += self.burn_drawn_building_rooms(queue, plan);
        rt.rooms_burned = burned;
        // Item TP1e — `DrawEnvCell` → `minimize_envcell_lighting` (`lighting.md`
        // §3.6.5): every room this frame DRAWS arms the frame's dynamic list,
        // whole (§3.2.1(a): rebuilt every frame). A plan with no list (an
        // offline tool) keeps the list each room was composed under.
        if !plan.room_lights.is_empty() {
            rt.rooms_armed = self.arm_room_lights(device, queue, &plan.room_lights, Some(&drawn));
            // Item SG1 → PF4: the per-mesh selection runs AFTER recording, for exactly the
            // lit meshes the frame drew (below, before the flush).
        }
        rt.ms_burns = t_burns.elapsed().as_secs_f64() * 1000.0;
        if let Some(c) = &mut self.cells {
            // Item RW3 — W19 (`render/pipeline.md` §3.10.9; `envcell.md` §3.13.2.1(k)): the
            // cells renderer is `DrawInside`'s, drawn on an indoor frame only, and measured
            // over the cells that frame draws — never every slot, never outdoors.
            if plan.indoor {
                c.update_degrades_where(
                    &plan.viewer,
                    &plan.degrades,
                    None,
                    Some(&env_list[..]),
                    false,
                );
            }
            c.set_cell_clip(plan.cell_clip.clone(), plan.base);
        }
        if let Some(d) = &mut self.dynamics {
            // Item DOOR7: the dynamics list draws both halves of an indoor frame — its pass-3
            // visit is the frame's last writer (§3.13.2.1(l), indoor viewer 2).
            d.update_degrades_where(
                &plan.viewer,
                &plan.degrades,
                land_visits,
                Some(&env_list[..]),
                plan.indoor,
            );
            d.set_cell_clip(plan.cell_clip.clone(), plan.base);
            d.set_objects_unregioned(self.dynamics_unclipped);
        }
        self.drawn_env = drawn;
        self.drawn_env_list = env_list;
        self.visit_order = visits;
        let (bx, by, bw, bh) = plan.base;
        // The cells half is `DrawInside`'s (`portals.md` §5.6) and an OUTDOOR
        // frame never calls it: the rooms it can see are reached through the
        // building doorways (§4.3 (i)), and the landscape half already holds
        // those, tagged per cell (`scene::compose_scene`). Recording the cells
        // half on an outdoor frame would draw the character's rooms a second
        // time over the same depths.
        // `world/portals.md` §4.3.2(g): an OUTDOOR frame is drawn land cell by
        // land cell in the §4.3.2 order. The measurement knob keeps the old
        // batched order for the `world-shot` row's sabotage arm.
        rt.ms_degrades = ms(t_phase);
        let t_phase = std::time::Instant::now();
        // Item BW1 (`portals.md` §4.3 (j)): the same §4.3.2(g) loop on an INDOOR
        // frame whose doorway delivered an outside region — (c)'s whole landscape
        // pass, `DrawBuilding` included, under the outside views; a closed guard
        // plans no steps that draw (`land_steps` reads the same `land_view`).
        let interleave_on = !self.legacy_batched && self.square.is_some();
        let steps = if interleave_on {
            self.land_steps(device, queue, plan)
        } else {
            // Item MM3: the batched landscape's vertices into the terrain stream, this frame.
            self.terrain.set_batched(device, queue);
            Vec::new()
        };
        rt.steps = steps.len();
        // Item RW3 — W12: `DrawBuilding` measures each building's shell part (the no-arg
        // overload, `envcell.md` §3.13.2.1(h)) — every building the steps draw, in view or
        // not. With no interleave (the batched measurement knob) the in-view cells' shells.
        let mut shell_cells: Vec<u32> = Vec::new();
        if interleave_on {
            for step in &steps {
                if let ac_render::renderer::LandStep::Sort { buildings, .. } = step {
                    shell_cells.extend(
                        buildings
                            .iter()
                            .filter_map(|&b| plan.building_clips.get(b).map(|(key, _)| *key)),
                    );
                }
            }
        } else if let Some(v) = plan.land_view.as_ref() {
            v.in_view_cells(&mut shell_cells);
        }
        self.statics.measure_shells(&plan.viewer, &shell_cells);
        rt.ms_land_steps = ms(t_phase);
        let t_phase = std::time::Instant::now();
        // §5.3.1 (c): the chain law's emission sequence; §5.4: a doorway
        // facing away is neither walked nor stamped. **Item RR4** (`render/pipeline.md`
        // §3.10.9 W12): over the doorways of the buildings the steps DRAW only — `Draw(1)`
        // runs per drawn building — and only those are rebased and uploaded (`world/memory.md`
        // S11.1). The batched measurement knob draws every doorway at once, as it did.
        let viewpoint = ac_world::pview::Viewpoint {
            cell: plan.viewer_cell,
            origin: plan.viewer.frame.origin.to_array(),
        };
        let mut drawn_doors = std::mem::take(&mut self.land_scratch.stamp_drawn);
        let mut keys = std::mem::take(&mut self.land_scratch.stamp_keys);
        drawn_doors.clear();
        keys.clear();
        if interleave_on {
            keys.extend_from_slice(&shell_cells);
            keys.sort_unstable();
            keys.dedup();
            for key in &keys {
                let from = self.stamp_runs.partition_point(|(k, _)| k < key);
                let to = self.stamp_runs.partition_point(|(k, _)| k <= key);
                for (_, run) in &self.stamp_runs[from..to] {
                    let doors = &self.stamp_doorways[run.clone()];
                    drawn_doors.extend(
                        ac_world::pview::emission_order(doors, &viewpoint)
                            .into_iter()
                            .filter(|&i| ac_world::pview::doorway_faces(&doors[i], &viewpoint))
                            .map(|i| run.start + i),
                    );
                }
            }
        } else {
            drawn_doors.extend(0..self.stamp_doorways.len());
        }
        // Item BC2: inside an indoor frame's landscape pass the building stamp clips to the
        // walk's outside region polygons (`portals.md` §8.1 (d)); outdoors it is unclipped.
        let outside = plan
            .cell_clip
            .as_ref()
            .filter(|_| plan.indoor)
            .map(|c| (c.outside_regions(), c.stamp_viewport()));
        self.building_stamp.set_view_regions(
            device,
            queue,
            plan.view_proj,
            viewer_cell,
            outside,
            &drawn_doors,
        );
        self.land_scratch.stamp_drawn = drawn_doors;
        self.land_scratch.stamp_keys = keys;
        let cells = if plan.indoor {
            self.cells.as_ref()
        } else {
            None
        };
        rt.ms_doorways = ms(t_phase);
        // **Item TEXV1** — `render/sky.md` §3.6.2: `UpdateTexVelocity`'s totals, this frame's
        // `m_vUVDelta` per registered GfxObj, to every renderer that draws GfxObj subsets —
        // the landscape half, the cells, the dynamics, both sky passes: `RenderMeshSubset`
        // reads the mesh's flag per subset, whichever list drew it. (The terrain draws no
        // GfxObj: the registry is keyed by GfxObj DataId, which a landblock's mesh has not.)
        self.set_uv_deltas(&plan.uv);
        let t_phase = std::time::Instant::now();
        record_world(
            encoder,
            color,
            &depth.view,
            color_clear,
            &WorldPass {
                terrain: &self.terrain,
                statics: Some(&self.statics),
                cells,
                dynamics: self.dynamics.as_ref(),
                viewport: Some((bx as f32, by as f32, bw as f32, bh as f32)),
                landscape: plan.landscape,
                depth_clear_between: plan.depth_clear_between,
                portal_stamp: Some(&self.portal_stamp),
                // §4.3 (i)'s stamp is the building walk's — the outdoor
                // frame's. An indoor frame's outside is (c)'s guard and (h)'s
                // doorway stamp, above.
                building_stamp: (!plan.indoor).then_some(&self.building_stamp),
                interleave: interleave_on.then_some(Interleave {
                    steps: &steps,
                    scratch: &self.record_scratch,
                    stamp: &self.building_stamp,
                    buildings: &plan.building_clips,
                    shell_flush_pre_sc2: self.shell_flush_pre_sc2,
                }),
                cell_clip: plan.cell_clip.as_ref(),
                sky: if sky_on { self.sky.as_ref() } else { None },
                sky_after: if sky_after_on {
                    self.sky_after.as_ref()
                } else {
                    None
                },
                // Item PF5 — outdoors `DrawMesh` offers each sky mesh once under the
                // installed default view, and its `viewconeCheck` still runs
                // (`render/pipeline.md` §3.10.6.1(c): 7 sky parts rejected at the stance).
                sky_views: if plan.indoor {
                    plan.cell_clip.as_ref().map(|c| c.outside_views())
                } else {
                    (!plan.land_views.is_empty()).then_some(&plan.land_views[..])
                },
            },
        );
        rt.ms_passes = ms(t_phase);
        // Item CMPFIX1: a kept sort list rebuilt because a compaction renumbered its parts.
        let (land, env) = self.record_scratch.borrow_mut().take_epoch_rebuilds();
        if land + env > 0 && crate::present_log::enabled() {
            println!(
                "render: {land} land-cell + {env} EnvCell sort lists rebuilt from their filing on a part renumber (CMPFIX1)"
            );
        }
        // Item SG1 / PF4 — `DrawMeshInternal` → `minimize_object_lighting` (`lighting.md`
        // §3.6.1 / §3.6.3 / §3.2.2): once per lit object mesh DRAWN this frame in the cell pass,
        // over this frame's two lists, dynamic first. Its writes land before the submit, so the
        // draws just recorded read them; a mesh not drawn selects nothing.
        if plan.room_lights.is_empty() {
            self.statics.clear_lit_drawn();
            if let Some(c) = &self.cells {
                c.clear_lit_drawn();
            }
            if let Some(d) = &self.dynamics {
                d.clear_lit_drawn();
            }
        } else {
            rt.objects_relit = self.reselect_object_lights(device, queue, plan);
        }
        let t_phase = std::time::Instant::now();
        // `world/envcell.md` §3.13.1a: the billboard frames this frame chose —
        // the cell arm's at admission, else the per-object arms' — land before
        // the caller submits.
        self.statics.flush_draw_frames(queue);
        if let Some(c) = &mut self.cells {
            c.flush_draw_frames(queue);
        }
        if let Some(d) = &mut self.dynamics {
            d.flush_draw_frames(queue);
        }
        rt.ms_flush = ms(t_phase);
        self.last_record = rt;
    }

    /// The §4.3.2 order brought current for this frame (`LScape::update_viewpoint` →
    /// `calc_draw_order`, rebuilt only on §4.3.2(f)'s changes): `(load, radius, reference
    /// cell)`, `None` with no square or no land reference. Read by the degrade pass's
    /// [`VisitOrder`] and by [`Self::land_steps`] — one order, one update per frame.
    fn update_draw_order(&mut self, plan: &FramePlan) -> Option<(u32, i32, u32)> {
        let (load, r) = self.square?;
        // §4.3.2(e)'s reference point is the viewer's LAND cell; an indoor viewer
        // (item BW1) references the land cell under the camera — `Position::
        // outside_cell_id` of `Render::viewer_pos` — as `LScape::draw` reads it.
        let viewer = if ac_types::position::is_outdoor_cell(plan.viewer_cell) {
            plan.viewer_cell
        } else {
            plan.viewer.outside_cell_id()?
        };
        let low = viewer & 0xFFFF;
        if !(1..=0x40).contains(&low) {
            return None;
        }
        let mid = 2 * r + 1;
        let (lbx, lby) = ((load >> 8) as i32, (load & 0xFF) as i32);
        let (vbx, vby) = ((viewer >> 24) as i32, ((viewer >> 16) & 0xFF) as i32);
        // §4.3.2(e): `viewer_b_xoff = mid_radius + (viewer block − load block)`.
        let vslot = (vbx - lbx + r, vby - lby + r);
        self.order.update(viewer, vslot, mid, |(sx, sy)| {
            ac_world::lscape::block_detail(sx - r, sy - r).side_cell_count() as i32
        });
        Some((load, r, viewer))
    }

    /// **Item DOOR7** — the frame's `UpdateObjCell` visits in retail's order
    /// (`world/envcell.md` §3.13.2.1(l)) into `out`: `DrawBlock`'s loop 1 (the in-view land
    /// cells, blocks far → near, each block's `draw_array` order — the walk that replaced
    /// `LandView::in_view_cells` here), every drawn block's cell positions (loop 2), each
    /// building clip's interior cells at its land cell's position (`DrawSortCell` runs the
    /// building first), and the indoor walk's cells (pass 3). No square (the batched
    /// measurement knob's world-shot callers): the in-view list unordered, no positions.
    fn visit_order(&mut self, plan: &FramePlan, out: &mut VisitOrder) {
        out.land.clear();
        out.ranks.clear();
        out.building_cells.clear();
        out.pass3_cells.clear();
        let Some((load, r, _)) = self.update_draw_order(plan) else {
            if let Some(v) = plan.land_view.as_ref() {
                v.in_view_cells(&mut out.land);
            }
            return;
        };
        let mid = 2 * r + 1;
        let (lbx, lby) = ((load >> 8) as i32, (load & 0xFF) as i32);
        out.origin = (lbx - r, lby - r);
        out.mid = mid;
        out.ranks.resize((mid * mid * 64) as usize, u32::MAX);
        let mut at = 0u32;
        for &(sx, sy) in &self.order.blocks {
            let (bx, by) = (lbx - r + sx, lby - r + sy);
            if !(0..=254).contains(&bx) || !(0..=254).contains(&by) {
                continue;
            }
            let bw = ((bx as u32) << 8) | by as u32;
            // `world/cells.md` §3.8.2(h) 5 / (k): an OUTSIDE block draws nothing.
            if plan
                .land_view
                .as_ref()
                .is_some_and(|v| v.block(bw) == ac_world::inview::Bounding::Outside)
            {
                continue;
            }
            let Some(cs) = self.order.cells_of((sx, sy)) else {
                continue;
            };
            let base = ((sx * mid + sy) * 64) as usize;
            for &(cx, cy) in cs {
                let k = cx as usize * 8 + cy as usize;
                let id = (bw << 16) | (k as u32 + 1);
                out.ranks[base + k] = at;
                at += 1;
                if plan
                    .land_view
                    .as_ref()
                    .map_or(true, |v| v.cell(id) != ac_world::inview::Bounding::Outside)
                {
                    out.land.push(id);
                }
            }
        }
        for (key, clip) in &plan.building_clips {
            let Some(b) = out.rank(*key) else {
                continue;
            };
            for &cell in clip.order() {
                let e = out.building_cells.entry(cell).or_insert(b);
                *e = (*e).min(b);
            }
        }
        if plan.indoor {
            if let Some(clip) = &plan.cell_clip {
                out.pass3_cells.extend(clip.drawn_cells().iter().copied());
            }
        }
    }

    /// Plan this frame's `world/portals.md` §4.3.2(g) loop: the §4.3.2 order
    /// over the resident square (blocks far → near, each block's cells far →
    /// near, rebuilt only on the changes §4.3.2(f) names), installed as the
    /// terrain's index order, and the steps — the terrain of every cell, and a
    /// `DrawSortCell` wherever the cell holds a building, a registered object
    /// or the player.
    ///
    /// Each block's cells are its band's grid (`world/cells.md` §3.10): the
    /// order runs over `n × n` with `n` the slot's `side_cell_count`
    /// (§4.3.2(e)'s `step = 8 / n`), and reduced cell `(i, j)` carries the id
    /// `block | (i·8 + j + 1)` (`world/envcell.md`'s `ConstructPolygons`
    /// tail). A reduced cell holds no object (§3.10(i)), so it only ever
    /// draws its terrain.
    pub fn land_steps(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &FramePlan,
    ) -> Vec<LandStep> {
        let Some((load, r, viewer)) = self.update_draw_order(plan) else {
            return Vec::new();
        };
        let (lbx, lby) = ((load >> 8) as i32, (load & 0xFF) as i32);
        let (vbx, vby) = ((viewer >> 24) as i32, ((viewer >> 16) & 0xFF) as i32);
        // **Item LV1** — `world/cells.md` §3.8.2(h) 5 / (k): `LScape::draw`
        // calls `DrawBlock` only where the block's `in_view` word is not
        // `OUTSIDE` (an OUTSIDE block draws nothing — terrain, pass 1 and the
        // object pass alike); `DrawBlock` draws the TERRAIN of a cell only
        // where the cell's word is not `OUTSIDE`, and its objects for every
        // cell (`alwaysDrawObjects`). `(id, terrain slot if drawn, in view)`.
        let block_in = |bw: u32| {
            plan.land_view
                .as_ref()
                .map_or(true, |v| v.block(bw) != ac_world::inview::Bounding::Outside)
        };
        let cell_in = |id: u32| {
            plan.land_view
                .as_ref()
                .map_or(true, |v| v.cell(id) != ac_world::inview::Bounding::Outside)
        };
        let o = plan.viewer.frame.origin;
        let mut scratch = std::mem::take(&mut self.land_scratch);
        // Item RR4: the frame's buildings by key — a cell's are one sorted range.
        let buildings = &mut scratch.buildings;
        buildings.clear();
        buildings.extend(
            plan.building_clips
                .iter()
                .enumerate()
                .map(|(i, (key, _))| (*key, i)),
        );
        buildings.sort_unstable();
        let player = self
            .dynamics
            .as_ref()
            .and_then(|d| d.player_registration())
            .unwrap_or_default();
        // **Item RR4** — `DrawBlock` walks its `draw_array` by pointer (`render/pipeline.md`
        // §3.10.9 W10): each block's terrain slot and object / shell slot arrays are looked up
        // ONCE, and its cells are read from them by index — no hash probe per cell or step.
        // **Item RR1** — each renderer's object-list slot for the cell rides on its step, so
        // the draw walk reads the list by index (W13).
        let cells = &mut scratch.cells;
        cells.clear();
        for &(sx, sy) in &self.order.blocks {
            let (bx, by) = (lbx - r + sx, lby - r + sy);
            if !(0..=254).contains(&bx) || !(0..=254).contains(&by) {
                continue;
            }
            let bw = ((bx as u32) << 8) | by as u32;
            if !block_in(bw) {
                continue;
            }
            let Some(cs) = self.order.cells_of((sx, sy)) else {
                continue;
            };
            let tslot = self.terrain.block_slot(bw);
            let lists = [
                self.statics.land_block(bw),
                self.dynamics
                    .as_ref()
                    .map(|d| d.land_block(bw))
                    .unwrap_or_default(),
            ];
            // Item PF4 — `landPolysDraw`'s eye-side test (`cells.md` §3.9(d)): a cell
            // whose two triangles both face away submits no terrain (its objects still
            // take their step below). The eye in this block's frame.
            let eye = o + glam::Vec3::new(
                ((vbx - bx) as f32) * 192.0,
                ((vby - by) as f32) * 192.0,
                0.0,
            );
            for &(cx, cy) in cs {
                let k = cx as usize * 8 + cy as usize;
                let id = (bw << 16) | (k as u32 + 1);
                let in_view = cell_in(id);
                let t = if in_view {
                    tslot
                        .and_then(|s| self.terrain.cell_in(s, cx as u8, cy as u8))
                        .filter(|&t| self.terrain.cell_faces_eye(t, eye))
                } else {
                    None
                };
                let objects = [lists[0].list(k), lists[1].list(k)];
                let b_from = buildings.partition_point(|(key, _)| *key < id);
                let b_to = buildings.partition_point(|(key, _)| *key <= id);
                let sort = b_from < b_to
                    || objects.iter().any(Option::is_some)
                    || lists[0].shells(k)
                    || lists[1].shells(k)
                    || player.contains(&id);
                cells.push(LandVisit {
                    id,
                    t,
                    in_view,
                    objects,
                    buildings: b_from..b_to,
                    sort,
                });
            }
        }
        let ordered = &mut scratch.ordered;
        ordered.clear();
        ordered.extend(cells.iter().filter_map(|c| c.t));
        self.terrain.set_order(device, queue, ordered);
        let mut steps = Vec::new();
        let (mut pos, mut from) = (0usize, 0usize);
        for c in cells.iter() {
            if c.t.is_some() {
                pos += 1;
            }
            if c.sort {
                if from < pos {
                    steps.push(LandStep::Terrain { from, to: pos });
                    from = pos;
                }
                steps.push(LandStep::Sort {
                    cell: c.id,
                    buildings: buildings[c.buildings.clone()]
                        .iter()
                        .map(|&(_, i)| i)
                        .collect(),
                    in_view: c.in_view,
                    objects: c.objects,
                });
            }
        }
        if from < pos {
            steps.push(LandStep::Terrain { from, to: pos });
        }
        self.land_scratch = scratch;
        steps
    }

    /// [`WorldGpu::record`] into an offscreen target, read back as tightly
    /// packed RGBA8 rows — **`--world-shot`'s picture, and the gate's**.
    ///
    /// It passes [`WorldGpu::record`] itself to the capture helper, so there is
    /// no second recording body that could fall behind the first.
    pub fn capture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &FramePlan,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, HeadlessError> {
        self.capture_with_depth(device, queue, plan, width, height, false)
            .map(|(px, _)| px)
    }

    /// [`WorldGpu::capture`] with the frame's DEPTH read back beside its
    /// colour (`ac_render::headless::capture_with_depth`) — the same
    /// `record`, so the depths are the picture's.
    pub fn capture_with_depth(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &FramePlan,
        width: u32,
        height: u32,
        want_depth: bool,
    ) -> Result<(Vec<u8>, Vec<f32>), HeadlessError> {
        self.capture_with_depth_then(device, queue, plan, width, height, want_depth, |_, _, _| {})
    }

    /// [`WorldGpu::capture_with_depth`] with `after` recorded into the same target once the
    /// world's passes are, with the depth they left (item EXT19: the host markers' pass in
    /// `--world-shot`, depth-tested).
    #[allow(clippy::too_many_arguments)]
    pub fn capture_with_depth_then(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        plan: &FramePlan,
        width: u32,
        height: u32,
        want_depth: bool,
        after: impl FnOnce(
            &mut wgpu::CommandEncoder,
            &wgpu::TextureView,
            &ac_render::renderer::DepthTarget,
        ),
    ) -> Result<(Vec<u8>, Vec<f32>), HeadlessError> {
        let format = self.format;
        let (mut px, depth) = capture_with_depth(
            device,
            queue,
            format,
            width,
            height,
            want_depth,
            |encoder, color, depth| {
                // Item UB1: a capture lands its upload itself, whatever the window defers.
                self.record_passes(
                    device,
                    queue,
                    encoder,
                    color,
                    depth,
                    Some(CLEAR_COLOR),
                    plan,
                );
                self.uploads.lock().expect("frame uploads").submit();
                after(encoder, color, depth);
            },
        )?;
        if matches!(
            format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        ) {
            for p in px.chunks_exact_mut(4) {
                p.swap(0, 2);
            }
        }
        Ok((px, depth))
    }
}

/// §4.3 (h)'s polygons for a scene: the indoor frame's blank portals, and
/// nothing for an outdoor scene (which has no `EnvCell` frame of its own).
fn stamp_polys(dats: &Dats, scene: &CpuScene) -> Vec<StampPoly> {
    match &scene.indoor {
        Some(f) => outside_portal_polys(dats, f),
        None => Vec::new(),
    }
}

/// §5.5 pass 1's polygons for a scene: every building doorway of the
/// landscape half (`BuildingScene::portals`, world space), keyed by its
/// BUILDING's land cell (`physics/collision.md` §3.8.1(f)) — the cell whose
/// `DrawSortCell` stamps it (`world/portals.md` §4.3.1(2)).
fn building_stamp_polys(scene: &CpuScene) -> Vec<StampPoly> {
    scene
        .buildings
        .portals
        .iter()
        .filter(|p| p.verts.len() >= 3)
        .map(|p| StampPoly {
            clip_cell: p.building,
            block: p.cell,
            verts: p.verts.clone(),
        })
        .collect()
}

/// The doorways [`building_stamp_polys`] stamps, in the same order and under
/// the same filter — so the stamp's polygon `i` is doorway `i` here.
fn stamp_doorways_of(scene: &CpuScene) -> Vec<ac_world::pview::BuildingPortal> {
    scene
        .buildings
        .portals
        .iter()
        .filter(|p| p.verts.len() >= 3)
        .cloned()
        .collect()
}

/// **Item RR4** — `doorways` as runs of one building's doorways (`building_portals` keeps a
/// building's doorways contiguous), `(building key, run)` sorted by key then run.
fn stamp_runs_of(
    doorways: &[ac_world::pview::BuildingPortal],
) -> Vec<(u32, std::ops::Range<usize>)> {
    let mut runs = Vec::new();
    let mut start = 0;
    while start < doorways.len() {
        let key = doorways[start].building;
        let mut end = start + 1;
        while end < doorways.len() && doorways[end].building == key {
            end += 1;
        }
        runs.push((key, start..end));
        start = end;
    }
    runs.sort_by_key(|(k, r)| (*k, r.start));
    runs
}

/// The resident square §4.3.2 orders: the load point's block word and
/// `mid_radius`. `None` for a scene with no landscape.
fn square_of(scene: &CpuScene) -> Option<(u32, i32)> {
    scene
        .lscape
        .load_point()
        .map(|l| (l, scene.lscape.mid_radius()))
}

/// Everything one world frame decides before it draws — and the whole of it, so
/// that a caller holding a [`FramePlan`] cannot be missing a decision.
#[derive(Clone)]
pub struct FramePlan {
    /// World → clip for this frame.
    pub view_proj: Mat4,
    /// `lighting.md` §3.6.1's regime, which is a property of the PASS.
    pub sky: SkyParams,
    /// The framebuffer rect the 3-D viewport occupies, already clamped to the
    /// target: `RenderUI::ComputeGameViewport` (`ui/framework.md` §3.6).
    pub base: (u32, u32, u32, u32),
    /// `portals.md` §4.3 (c)+(d).
    pub landscape: LandscapeGuard,
    /// §4.3 (g)'s depth-only clear between the landscape half and the cells.
    pub depth_clear_between: bool,
    /// §5.6 / §5.4's walk, in the device's form.
    pub cell_clip: Option<CellClip>,
    /// OUTDOORS, per building — keyed by its LAND cell (`physics/collision.md`
    /// §3.8.1(f)) — the clip its OWN doorways' walk produced: what
    /// `DrawBuilding` draws at that cell's turn in `world/portals.md` §4.3.2's
    /// order (§4.3 (i), §5.4). Empty indoors.
    pub building_clips: Vec<(u32, CellClip)>,
    /// `Render::viewer_pos` — the `Position` §3.13.6's degrade anchor measures
    /// to (one `get_offset` per part), and the render space's origin.
    pub viewer: Position,
    pub degrades: ac_render::lod::LodFrame,
    /// `render/lighting.md` §3.8: the fog states and the eye they measure from —
    /// the render space's own origin offset, `Render::viewer_pos`'s block-local
    /// origin.
    pub fog: ac_render::fog::FogFrame,
    /// `render/sky.md` §3.2: the sky passes' `SetFFFogEnable(m_override_enabled)` —
    /// fog on for the sky only under the admin override (§3.10.2, item SN4).
    pub sky_fog: bool,
    /// `render/sky.md` §3.2: the sky pass's view-projection — the same view,
    /// `Render::zfar × 4.0f` for its far plane ([`SKY_ZFAR_SCALE`]).
    pub sky_view_proj: Mat4,
    /// The sky pass's light. `useSunlightSet(1)` runs before `LScape::draw` on
    /// the outdoor frame AND before an indoor frame's outside view (§3.3), so
    /// the sky always takes the sun and the ambient.
    pub sky_light: SkyParams,
    /// `GameSky::Draw(0)`'s objects, their Frames and their three terms (§3.6),
    /// each origin as `GameSky::UpdatePosition` leaves it (§3.4(b)).
    pub celestial: Vec<CelestialObject>,
    /// `GameSky::Draw(1)`'s — `after_sky_cell`, placed the same way.
    pub celestial_after: Vec<CelestialObject>,
    /// Pass 0's objects (`GameSky::Draw(0)`'s `sky_obj`), each with the frame and terms
    /// `GameSky::UseTime` set this frame. **Item RW5:** objects only — their emitters'
    /// particle parts are [`Self::sky_particles`], the sweep's; the renderer holds each
    /// object followed by its children's parts, `DrawRecursive`'s order
    /// (`render/particles.md` §3.10 item 4).
    pub sky_draws: Vec<SkyDraw>,
    /// Pass 1's objects — `after_sky_cell`'s, in array order. The cell's part list is
    /// `insertion_sort`ed by the draw itself (`StaticsRenderer::record_sky_cell`).
    pub sky_after_draws: Vec<SkyDraw>,
    /// **Item RW5** — the sky emitters' particle parts as the last sweep wrote them.
    pub sky_particles: SkyParticles,
    /// `m_vUVDelta` per GfxObj (§3.6.2).
    pub uv: Vec<(DataId, [f32; 2])>,
    /// `LScape`'s stored lighting — what `calc_lighting` lights the terrain
    /// with (`render/lighting.md` §3.7.1). `None`: no light tick has run.
    pub lighting: Option<Lighting>,
    /// **Item TP1e** — the frame's dynamic light list (`dynlight::frame_dynamic_list`,
    /// `lighting.md` §3.2.1(a)), which every drawn cell ROOM arms whole in
    /// [`WorldGpu::record`] (§3.6.5). Filled by the App from its own state; empty
    /// from [`plan_frame`], so a tool with no world objects keeps the compose's list.
    pub room_lights: Vec<ac_world::block::BlockLight>,
    /// **Item SG1** — the frame's STATIC list (`lighting.md` §3.4.2(c): the entered
    /// cell's visible set by player distance, capped — `world_lights` as
    /// `ChangePosition` built it), which every object mesh selects from after
    /// [`Self::room_lights`] (§3.6.3). Filled by the App beside `room_lights`.
    pub object_lights: Vec<ac_world::block::BlockLight>,
    /// Is this an INDOOR frame — `pipeline.md` §3.6's `RenderNormalMode`
    /// split, taken on the **viewer's** cell ([`FrameInputs::viewer_cell`]) and
    /// not the character's. An outdoor viewer behind a body standing in a
    /// doorway plans an OUTDOOR frame: `LScape::draw` over the whole viewport,
    /// the rooms through §4.3 (i)'s building path. [`WorldGpu::record`] reads
    /// it for one thing — the cells half is `DrawInside`'s and is recorded only
    /// on an indoor frame.
    pub indoor: bool,
    /// The cell the camera stands in — `camera.md` §3.11's `viewer_cell`.
    pub viewer_cell: u32,
    /// The cell §5.6's walk was seeded from. The viewer's cell on an indoor
    /// frame; when the viewer's interior cell is not in the frame's population
    /// the character's cell, said so in the log line. 0 on an outdoor frame,
    /// whose walk starts at the building doorways (§5.4) and not at a cell.
    pub start_cell: u32,
    /// How many cells the walk drew, and how many were resident — the two
    /// numbers a live capture prints so the picture has a witness beside it.
    pub drawn_cells: usize,
    pub resident_cells: usize,
    /// **Item LV1** — the land cells' `in_view` words this frame's landscape
    /// draw writes (`world/cells.md` §3.8.2(h), `LScape::draw_check_blocks`):
    /// per view of `PortalList` — outdoors the one default view (§3.8.2(a),
    /// (b)); indoors seeing out each view of `PView::outside_view` — over the
    /// resident square about the load point. `None` when no landscape draw
    /// runs this frame (an indoor frame with no outside view, or no square),
    /// in which case every word keeps its last value ([`crate::play::app::App::land_view`]).
    /// Read by [`WorldGpu::land_steps`] (the terrain draw, `DrawBlock`'s pass 1),
    /// [`WorldGpu::record`] (`UpdateObjCell`) and `ShouldDrawParticles`.
    pub land_view: Option<ac_world::inview::LandView>,
    /// **Item PF5** — the views the landscape's OBJECT meshes are offered under
    /// (`render/pipeline.md` §3.9.9, `world/envcell.md` §3.11.3): outdoors the one
    /// default view (`PortalList` NULL — the mesh is offered once under the installed
    /// view), indoors seeing out each view of `PView::outside_view`. The same plane
    /// sets [`Self::land_view`] was built from; empty when no landscape draw runs.
    pub land_views: Vec<Vec<glam::Vec4>>,
}

/// The inputs [`plan_frame`] needs. A struct rather than nine arguments because
/// the point of the module is that this list is the WHOLE input: anything a
/// frame decides from something not in here is a decision two callers can take
/// differently.
pub struct FrameInputs<'a> {
    pub dats: &'a Dats,
    pub scene: &'a CpuScene,
    /// The character stands in an interior cell. Kept as a caller-supplied flag
    /// rather than read off `scene.indoor`, because it is the flag the whole
    /// binary already branches on and the two must not be allowed to disagree.
    ///
    /// **It is the LOADING side's flag, not the drawing side's.** It picks the
    /// lighting regime (`portals.md` §4.2(b) is `CellManager::ChangePosition`'s,
    /// taken on the character's cell) and nothing else here; which frame is
    /// planned — indoor or outdoor — is [`Self::viewer_cell`]'s.
    pub indoor: bool,
    /// `CellManager`'s `load_pos.objcell_id` — the cell the scene was built for
    /// (`portals.md` §4.1 step 9).
    pub scene_cell: u32,
    /// The CAMERA's pose — `Render::viewer_pos.frame`, **block-local** to
    /// [`Self::viewer_cell`]'s landblock (`camera.md` §3.13.1 item 12). §5.3's
    /// three-way is against the camera's viewpoint, never the player's.
    pub cam: ac_dat::setup::Frame,
    /// **The cell the CAMERA stands in** — `camera.md` §3.11's `viewer_cell`,
    /// the `curr_cell` the viewer sweep ended in, which `pipeline.md` §3.6
    /// reads to choose the frame: a landblock id draws `LScape::draw` over the
    /// whole viewport, an `EnvCell` id draws `DrawInside(cell)` **on that
    /// cell**. The threshold roadmap row is the case where the two cells differ:
    /// the body in a doorway cell and the chase camera outdoors behind it, and a
    /// walk seeded from the body's cell found its outside portal facing away,
    /// drew no building shell and no terrain, and put sky everywhere the door
    /// frame was not. Computed by [`viewer_cell`]; both the window and the
    /// captures pass it, so a gate reaches the same frame the window does.
    pub viewer_cell: u32,
    pub base: (u32, u32, u32, u32),
    pub fov_y: f32,
    /// The aspect the projection is built at — the game viewport's, which is
    /// not always [`FrameInputs::base`]'s (the rect is clamped to the surface).
    pub aspect: f32,
    /// The near plane — `Render::znear`: `0.1` on the `SetFOVRad` path, and
    /// `set_vdst`'s `0.25·d` below 0.4 during a portal-space fade
    /// (`world/portalspace.md` §1.2.4). [`lens`] answers both.
    pub znear: f32,
    pub zfar: f32,
    pub degrades: ac_render::lod::LodFrame,
    /// This frame's fog, light and sky — the window's
    /// [`crate::play::app::App::atmosphere`], [`atmosphere_at`] for a replay,
    /// [`Atmosphere::default`] for a tool that runs no clock.
    pub atmosphere: Atmosphere,
}

/// `lighting.md` §3.6.1's pass rule with `portals.md` §4.2(b)'s ambient inside
/// it: outdoors the region's sun and ambient; indoors no sun at all, and the
/// region's ambient for a cell that can see out against a flat
/// `DUNGEON_LIGHT_MINIMUM` for one that cannot (item DOOR5: whose world flush still takes
/// `world_lights`' last sun, `material.md` §3.6). The region's values are
/// `world_lights` (§3.6.7) once a light tick has written them; `None` — a tool
/// that runs no clock — keeps `SkyParams`' harness values.
pub fn sky_of(indoor: bool, seen_outside: bool, lights: Option<&WorldLights>) -> SkyParams {
    match (indoor, seen_outside, lights) {
        (false, _, Some(w)) => SkyParams::from_world_lights(w),
        (false, _, None) => SkyParams::default(),
        (true, true, Some(w)) => SkyParams::indoor_from_world_lights(w),
        (true, true, None) => SkyParams::indoor(),
        (true, false, Some(w)) => SkyParams::dungeon_from_world_lights(w),
        (true, false, None) => SkyParams::dungeon(),
    }
}

/// The frame's lens: what `CreatureMode::Render` / `SmartBox::RenderNormalMode`
/// hand the device (`world/portalspace.md` §1.2, §3.5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lens {
    /// A FULL VERTICAL angle in radians (§1.2.2).
    pub fov_y: f32,
    /// `Render::znear` (§1.2.4).
    pub znear: f32,
    /// `Render::zfar` — never touched by the portal-space path (§1.2.4): the
    /// world's constant, the same number in every state of the ladder.
    pub zfar: f32,
}

/// **The lens, in one place** (`world/portalspace.md` §1.2 + §3.5's override
/// arm). With no override armed it is §1.2's third arm — `SetFOVRad(
/// Render.FieldOfView / (aspect − 0.1))`, `znear` 0.1 — and while the ladder's
/// fade holds `SetOverrideFovDistance(true, d)` it is `Render::set_vdst(d)`:
/// `fovY = 2·atan(1/d)`, `znear` riding down with `d`. The far plane is the
/// world's either way. The window's plan, the pick ray, the tunnel's projection
/// and the captures all take it from here, so a gate that walks the ladder
/// through this function sees the lens the frame draws with.
pub fn lens(
    prefs: &crate::display::RenderPreferences,
    override_fov_distance: Option<f32>,
    aspect: f32,
) -> Lens {
    match override_fov_distance {
        Some(d) => {
            let v = crate::portalspace::set_vdst(d);
            Lens {
                fov_y: v.fov_y,
                znear: v.znear,
                zfar: crate::play::world::WORLD_ZFAR,
            }
        }
        None => Lens {
            fov_y: prefs.fov_y(aspect),
            znear: ac_render::convert::ZNEAR,
            zfar: crate::play::world::WORLD_ZFAR,
        },
    }
}

/// `render/sky.md` §3.2: `GameSky::Draw` multiplies the live `Render::zfar` by
/// the `4.0f` at its own address for both passes and restores it after.
pub const SKY_ZFAR_SCALE: f32 = 4.0;

/// The landblock every sky object is filed in on the device. `render/sky.md`
/// §3.4(c): each sky object is stamped with the VIEWER's `objcell_id`, so its
/// block term is zero by construction and it draws at the viewer's landblock
/// origin; the sky renderer is handed this one id as both the objects' cell and
/// the viewer's, which is the same zero.
pub const SKY_CELL: u32 = 0x0000_0001;

/// **A sky pass's objects this frame** (item WX3; item RW5: objects only): each placed
/// object's frame and terms, in array order.
pub fn sky_draws(objects: &[CelestialObject]) -> Vec<SkyDraw> {
    objects
        .iter()
        .map(|o| {
            let q = o.frame.quat();
            SkyDraw {
                id: SkyEntry::Object(o.serial),
                gfx: o.gfx,
                frame: ac_dat::setup::Frame {
                    origin: o.frame.origin.to_array(),
                    quat: [q.w, q.x, q.y, q.z],
                },
                scale: 1.0,
                terms: o.terms,
            }
        })
        .collect()
}

/// One sky particle part as its renderer slot draws it: the sprite, the frame, the uniform
/// scale, and the translucency through the same setter (§3.6.1; a free slot NoDraw).
fn particle_draw(p: &SkyParticle) -> SkyDraw {
    SkyDraw {
        id: SkyEntry::Particle {
            owner: p.owner,
            emitter: p.emitter,
            generation: p.generation,
            slot: p.slot,
        },
        gfx: p.sprite,
        frame: p.frame,
        scale: p.scale,
        terms: ac_world::sky::PartTerms {
            translucency: if p.visible { p.trans } else { 0.0 },
            no_draw: !p.visible,
            ..ac_world::sky::PartTerms::DEFAULT
        },
    }
}

/// **A sky pass renderer's structure** (item WX3, `render/particles.md` §3.10 item 4): each
/// object, then its emitters' particle parts — `DrawRecursive(obj)` draws the object's
/// parts, then its children. Built only when the renderer may need rebuilding (item RW5).
fn sky_structure(objects: &[SkyDraw], particles: &[SkyParticle]) -> Vec<SkyDraw> {
    let mut v = Vec::new();
    for o in objects {
        v.push(o.clone());
        if let SkyEntry::Object(serial) = o.id {
            v.extend(
                particles
                    .iter()
                    .filter(|p| p.owner == serial)
                    .map(particle_draw),
            );
        }
    }
    v
}

/// **One sky pass's per-frame state** (`render/sky.md` §3.2) — the far plane
/// ×4, fog forced to `m_override_enabled` (off), the sun and the ambient — and
/// §3.6's per-object state: the Frame (`CalcFrame`'s quaternion, the origin
/// `UpdatePosition` wrote, §3.4(b)), the three terms, the UV delta. Every
/// object carries the viewer's cell, so its block term is zero (§3.4(c));
/// `SKY_CELL` is that one block on the device. **Item RW5:** `particles` is the
/// sweep's write when this pass has not posed it yet — the particle parts are
/// posed then and only then. `false`: nothing to draw.
fn pose_sky_pass(
    queue: &wgpu::Queue,
    sky: Option<&mut StaticsRenderer>,
    held: &[(SkyEntry, SkyParts)],
    objects: &[SkyDraw],
    particles: Option<&[SkyParticle]>,
    plan: &FramePlan,
) -> bool {
    let Some(sky) = sky else {
        return false;
    };
    let n_objects = held
        .iter()
        .filter(|(s, _)| matches!(s, SkyEntry::Object(_)))
        .count();
    if held.is_empty() || n_objects != objects.len() {
        return false;
    }
    sky.set_view_proj(queue, plan.sky_view_proj, &plan.sky_light, SKY_CELL);
    sky.set_fog(
        queue,
        &ac_render::fog::FogFrame {
            state: ac_render::fog::FogState {
                enabled: plan.sky_fog,
                ..plan.fog.state
            },
            eye: plan.fog.eye,
        },
    );
    let mut next_object = objects.iter();
    let mut children = None;
    for (i, (entry, parts)) in held.iter().enumerate() {
        match entry {
            SkyEntry::Object(serial) => {
                let Some(o) = next_object.next() else {
                    break;
                };
                pose_sky_entry(queue, sky, i, o, parts);
                children = particles.map(|ps| {
                    let serial = *serial;
                    ps.iter().filter(move |p| p.owner == serial)
                });
            }
            SkyEntry::Particle { .. } => {
                if let Some(p) = children.as_mut().and_then(|c| c.next()) {
                    pose_sky_entry(queue, sky, i, &particle_draw(p), parts);
                }
            }
        }
    }
    // `UpdateViewerDistanceRecursive` before `DrawRecursive` (pass 0);
    // `DrawObjCellForDummies`' `UpdateObjCell` (pass 1).
    sky.update_degrades(
        &Position::new(LandcellId(SKY_CELL), plan.viewer.frame),
        &plan.degrades,
    );
    sky.flush_draw_frames(queue);
    true
}

/// One sky renderer object's pose and terms: `o`'s frame composed with its parts' own.
fn pose_sky_entry(
    queue: &wgpu::Queue,
    sky: &mut StaticsRenderer,
    i: usize,
    o: &SkyDraw,
    parts: &SkyParts,
) {
    let obj = o.frame;
    let m = ac_render::convert::model_to_world_ac(&obj, [o.scale; 3]);
    let r = ac_render::convert::model_rotation(&obj);
    let poses: Vec<(Mat4, Mat4)> = parts
        .iter()
        .map(|(f, s)| {
            (
                m * ac_render::convert::model_to_world_ac(f, *s),
                r * ac_render::convert::model_rotation(f),
            )
        })
        .collect();
    sky.set_object_pose(queue, i, &poses, obj.origin);
    // Its GfxObjs' `m_vUVDelta` (§3.6.2) is the draw's per-subset read of the one registry
    // (`WorldGpu::set_uv_deltas`, item TEXV1) — not a per-object write.
    sky.set_sky_object(queue, i, &o.terms);
}

/// The world's light and sky for one frame — what `LScape::UseTime` and
/// `Render::world_lights` hold (`render/sky.md` §3.6–§3.7, `render/lighting.md`
/// §3.6.7/§3.8/§3.9).
#[derive(Debug, Clone)]
pub struct Atmosphere {
    pub fog: ac_render::fog::FogState,
    /// The sky passes' forced fog enable (`m_override_enabled` through the device's
    /// disable bits, `render/sky.md` §3.2 / §3.10.2).
    pub sky_fog: bool,
    /// `LScape`'s four stored values from the last light tick.
    pub lighting: Option<Lighting>,
    pub lights: WorldLights,
    /// `GameSky::Draw(0)`'s objects, in array order.
    pub sky: Vec<CelestialObject>,
    /// `GameSky::Draw(1)`'s — `after_sky_cell` — empty unless
    /// `weather_enabled` and the PLAYER is outside (`render/sky.md` §3.2).
    pub sky_after: Vec<CelestialObject>,
    /// Item WX3: every particle slot of every sky object's emitters — item RW5: as the
    /// last sweep wrote them.
    pub sky_particles: SkyParticles,
    /// `m_vUVDelta` per registered GfxObj.
    pub uv: Vec<(DataId, [f32; 2])>,
}

impl Default for Atmosphere {
    /// A tool with no clock: fog off, no landscape lighting (the terrain unlit,
    /// objects under `SkyParams`' harness values), no sky pass.
    fn default() -> Self {
        Self {
            fog: ac_render::fog::FogState::OFF,
            sky_fog: false,
            lighting: None,
            lights: WorldLights::default(),
            sky: Vec::new(),
            sky_after: Vec::new(),
            sky_particles: SkyParticles::default(),
            uv: Vec::new(),
        }
    }
}

/// One land block's packed vertex colours under `l` — `calc_lighting`, then
/// `landPolyDraw`'s pack (`render/lighting.md` §3.7.1).
pub fn land_colors(mesh: &ac_world::terrain::TerrainMesh, l: &Lighting) -> Vec<[u8; 4]> {
    ac_render::lighting::calc_lighting(mesh, l)
        .into_iter()
        .map(ac_render::lighting::pack_land_color)
        .collect()
}

/// `PlayerModule::DisableDistanceFog` — bit 21 of `options2_`
/// (`render/lighting.md` §3.8.3).
pub const DISABLE_DISTANCE_FOG: u32 = 0x0020_0000;

/// `options2_` as the 11.6096 `PlayerModule` constructor seeds it (§3.8.3) —
/// what `CPlayerModule::OnInitialize` reads before a server's module arrives.
pub const PLAYER_MODULE_OPTIONS2_SEED: u32 = 0x0294_8700;

/// `LScape::m_fFogEnabled = !PlayerModule::DisableDistanceFog()` (§3.8.3): the
/// player module's `options2`, else the constructor's seed — the bit is clear in
/// both, so distance fog is ON out of the box.
pub fn distance_fog_enabled(options2: Option<u32>) -> bool {
    options2.unwrap_or(PLAYER_MODULE_OPTIONS2_SEED) & DISABLE_DISTANCE_FOG == 0
}

/// The atmosphere a frame drawn at `cur_time` carries on the FIRST
/// `LScape::UseTime` after entry — `render/lighting.md` §3.9 point 4: both
/// clocks are due at once, so the fog block and the light tick both run: the
/// sky objects as `GameSky` leaves them, the light tick's values into
/// `world_lights`, the fog with the seeded module's switch. No sweep has run,
/// so no texture has scrolled. What a replay with no session reaches — a
/// harness input, not a retail claim.
pub fn atmosphere_at(dats: &Dats, cur_time: f64) -> Atmosphere {
    atmosphere_for(dats, cur_time, true)
}

/// [`atmosphere_at`] with the player's side of `is_player_outside()` named —
/// `weather_enabled` as it loads (on, `render/sky.md` §3.10), so a Rainy
/// group's weather objects are made; pass 1 only for a player outside.
pub fn atmosphere_for(dats: &Dats, cur_time: f64, player_outside: bool) -> Atmosphere {
    let weather = ac_world::sky::WeatherEnabled::default().0;
    let mut time = ac_world::sky::LScapeTime::default();
    let mut fog = ac_render::fog::FogDevice::default();
    let region = dats.region();
    let tick = time.use_time(
        &region.game_time,
        region.sky.as_ref(),
        cur_time,
        true,
        weather,
        distance_fog_enabled(None),
    );
    if let Some(f) = tick.fog {
        fog.apply_fog_tick(distance_fog_enabled(None), f);
    }
    let mut lights = WorldLights::default();
    if let Some(l) = &tick.lighting {
        lights.set_landscape_lighting(l, false);
    }
    Atmosphere {
        fog: fog.state(),
        sky_fog: false,
        lighting: tick.lighting,
        lights,
        sky: time.sky.pass0(weather, false).cloned().collect(),
        sky_after: if player_outside {
            time.sky.pass1(weather).cloned().collect()
        } else {
            Vec::new()
        },
        sky_particles: SkyParticles::default(),
        uv: Vec::new(),
    }
}

/// **Take every per-frame decision.** No window, no device, no `Gfx`.
///
/// The indoor/outdoor split is the VIEWER's (`pipeline.md` §3.6: *"Outdoor
/// (`objcell_id & 0xFFFF < 0x100`, a landblock): `LScape::draw` … Indoor (an
/// EnvCell): `DrawInside` on the viewer cell"*), and the indoor walk is seeded
/// from the viewer's cell — `portals.md` §5.6's `DrawInside(cell)` pushes the
/// seed view on the cell it is handed, and §3.6 hands it the viewer's. Until
/// the threshold row both were taken from the CHARACTER: a body in a doorway
/// cell with the chase camera outdoors planned an indoor frame seeded from the
/// doorway, whose outside portal `InitCell` marked `inflag` (the viewer on the
/// wrong side of it), so the landscape guard closed on everything but a strip
/// through the other portal and the frame was sky where the building and the
/// ground should be.
pub fn plan_frame(i: &FrameInputs<'_>) -> FramePlan {
    // `update_viewpoint(Position&)`: the view translation is `−G·o` with `o`
    // the viewer's BLOCK-LOCAL origin (`camera.md` §3.13.1 item 13); the
    // matrix therefore maps the viewer's block space, and every walk below is
    // fed that same space through `Viewpoint`.
    let view_proj = ac_render::convert::view_to_clip_near(i.fov_y, i.aspect, i.znear, i.zfar)
        * ac_render::convert::view_from_world(&i.cam);
    // `render/sky.md` §3.2: the sky passes' projection, the far plane ×4.
    let sky_view_proj =
        ac_render::convert::view_to_clip_near(i.fov_y, i.aspect, i.znear, i.zfar * SKY_ZFAR_SCALE)
            * ac_render::convert::view_from_world(&i.cam);
    // `render/sky.md` §3.4(b): `GameSky::UpdatePosition(viewer)` — a weather
    // object at the VIEWER's own block-local origin (z −120 unless
    // `properties & 8`), every other object where the sky tick left it.
    let viewer_origin = ac_types::frame::Vec3::from(i.cam.origin);
    let placed = |list: &[CelestialObject]| -> Vec<CelestialObject> {
        list.iter()
            .map(|o| CelestialObject {
                frame: ac_world::sky::update_position(o, viewer_origin),
                ..o.clone()
            })
            .collect()
    };
    let lights = i
        .atmosphere
        .lighting
        .is_some()
        .then_some(&i.atmosphere.lights);
    ac_render::space::check_render_coord(i.cam.origin);
    let viewpoint = Viewpoint {
        cell: i.viewer_cell,
        origin: i.cam.origin,
    };
    // An interior viewer cell the frame has no population for — the character
    // outdoors and the camera in a cell no resident building claims — is an
    // outdoor frame: there is nothing to walk from, and an unclipped indoor
    // frame would draw every resident room through its walls.
    let viewer_indoor = !is_outdoor_cell(i.viewer_cell)
        && (i.scene.indoor.is_some() || i.scene.buildings.cells.contains(&i.viewer_cell));
    let mut start_cell = 0;
    // Item BW1 (`portals.md` §4.3 (j)): the indoor walk's `outside` polygons — the
    // screen-space regions the landscape pass AND every building's portal pass run
    // under (`Render::PortalList = &outside_view`).
    let mut outside_regions: Vec<ac_world::pview::Poly2> = Vec::new();
    let (clip, drawn, resident) = if viewer_indoor {
        // §5.8's bound is the frame's own stab set — the character's, since
        // `CellManager` loads around the character (§4.1) — and the viewer's
        // cell is normally in it: a chase camera sits a few metres from the
        // body, through at most a portal or two. When it is not (the camera
        // pushed through a wall into a cell the stab list never named — this
        // client has no `update_viewer` sweep to stop it), the walk cannot be
        // seeded there (`construct_view` returns nothing for a start outside
        // the scene), so it is seeded from the character's cell instead and
        // `start_cell` says so. An OUTDOOR character with the camera in a
        // building takes the same walk over §4.3 (i)'s building cells, which
        // is the population the outdoor scene made resident.
        let borrowed;
        let frame = match i.scene.indoor.as_ref() {
            Some(f) => f,
            None => {
                borrowed = crate::scene::IndoorFrame {
                    cells: i.scene.buildings.cells.clone(),
                    lights: Vec::new(),
                };
                &borrowed
            }
        };
        start_cell = if frame.cells.contains(&i.viewer_cell) {
            i.viewer_cell
        } else {
            i.scene_cell
        };
        let resident = frame.cells.len();
        match portal_clip(
            i.dats,
            frame,
            ac_types::DataId::new(start_cell),
            viewpoint,
            view_proj,
            i.base,
        ) {
            Some((c, list)) => {
                outside_regions = list.outside.clone();
                (Some(c), list.cells.len(), resident)
            }
            None => (None, 0, resident),
        }
    } else {
        // B.11: the same three-way, against the same camera, from outside.
        let resident = i.scene.buildings.cells.len();
        match crate::buildings::building_clip(
            i.dats,
            &i.scene.buildings,
            viewpoint,
            view_proj,
            i.base,
        ) {
            Some((c, list)) => (Some(c), list.cells.len(), resident),
            None => (None, 0, resident),
        }
    };
    let landscape = landscape_guard_of(clip.as_ref(), i.base);
    // `portals.md` §4.3 (i) outdoors; (j) indoors (item BW1): when the doorway
    // delivers an outside region, (c)'s whole landscape pass runs — (i)'s chain
    // included, every building's portal pass clipped to the outside view polygons
    // (the building the viewer stands in too; its shell is back-facing). No
    // outside region → no landscape pass → no building pass.
    let mut building_clips = if viewer_indoor {
        if outside_regions.is_empty() {
            Vec::new()
        } else {
            crate::buildings::building_clips_in(
                i.dats,
                &i.scene.buildings,
                &i.scene.lscape,
                viewpoint,
                view_proj,
                i.base,
                &outside_regions,
            )
        }
    } else {
        crate::buildings::building_clips(
            i.dats,
            &i.scene.buildings,
            &i.scene.lscape,
            viewpoint,
            view_proj,
            i.base,
        )
    };
    // `Render::viewer_pos` VERBATIM (item SI1) — built here because the
    // `in_view` writer below reads its forward row.
    let viewer = Position::new(LandcellId(i.viewer_cell), {
        let [w, x, y, z] = i.cam.quat;
        let o = Vec3::from(i.cam.origin);
        AcFrame::new(o, ac_types::frame::Quat::new(w, x, y, z))
            .unwrap_or_else(|| AcFrame::from_origin(o))
    });
    // **Item LV1 — `LScape::draw_check_blocks`** (`world/cells.md` §3.8.2(a),
    // (h)): `PortalList` is the one default view outdoors
    // (`Render::set_default_view` — the viewport rectangle's five planes,
    // §3.8.2(b), `convert::default_view_planes`), and indoors seeing out the
    // views `PView::DrawCells` accumulated in `outside_view` (the portal
    // polygons' planes, near plane first — `CellClip::outside_views`). No view
    // means `LScape::draw` is not called this frame (§4.3 (c)) and the words
    // keep their last value.
    let views: Vec<Vec<ac_world::inview::Plane>> = if viewer_indoor {
        clip.as_ref()
            .map(|c| {
                c.outside_views()
                    .iter()
                    .map(|v| v.iter().map(|p| p.to_array()).collect())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        let (_, _, w, h) = i.base;
        vec![ac_render::convert::default_view_planes(
            viewer.frame.forward(),
            Vec3::from(i.cam.origin),
            w as f32,
            h as f32,
            view_proj,
        )
        .iter()
        .map(|p| p.to_array())
        .collect()]
    };
    let land_view = if views.is_empty() {
        None
    } else {
        land_view_of(&i.scene.lscape, i.viewer_cell, &views)
    };
    // Item BW1: `LScape::draw` calls `DrawBlock` — and so `DrawSortCell` →
    // `DrawBuilding` — only for a block whose `in_view` word is not `OUTSIDE`
    // (`world/cells.md` §3.8.2(h) 5 / (k); the outdoor frame's `land_steps` gate).
    // The indoor look-out pass keeps the same gate over the outside views' grid, so
    // a building in a block the outside views never reach draws no room (its
    // doorway can still survive the region clip at a distance the grid rejects).
    if viewer_indoor {
        if let Some(v) = &land_view {
            building_clips
                .retain(|(key, _)| v.block(key >> 16) != ac_world::inview::Bounding::Outside);
        }
    }
    let land_views: Vec<Vec<glam::Vec4>> = views
        .iter()
        .map(|v| v.iter().map(|p| glam::Vec4::from_array(*p)).collect())
        .collect();
    FramePlan {
        view_proj,
        sky: sky_of(i.indoor, i.scene.seen_outside, lights),
        base: i.base,
        landscape,
        // §4.3 (g) sits INSIDE (c)'s guard: only a frame whose landscape half
        // actually ran through a portal region needs the clear.
        depth_clear_between: viewer_indoor && matches!(landscape, LandscapeGuard::Outside(..)),
        cell_clip: clip,
        building_clips,
        // `Render::viewer_pos` VERBATIM — the cell and the whole frame, rotation
        // included: `update_viewpoint(Position&)` copies its argument
        // (`camera.md` §3.13.2), and `Render::Xaxis` / `Zaxis` — the rows the
        // selection indicator's corners are built on (`panels.md` §6.9.6 step
        // 5) — are this rotation's. Item SI1: before it the plan kept the
        // origin alone.
        viewer,
        degrades: i.degrades,
        fog: ac_render::fog::FogFrame {
            state: i.atmosphere.fog,
            eye: i.cam.origin,
        },
        sky_fog: i.atmosphere.sky_fog,
        sky_view_proj,
        sky_light: sky_of(false, true, lights),
        sky_draws: sky_draws(&placed(&i.atmosphere.sky)),
        sky_after_draws: sky_draws(&placed(&i.atmosphere.sky_after)),
        sky_particles: i.atmosphere.sky_particles.clone(),
        celestial: placed(&i.atmosphere.sky),
        celestial_after: placed(&i.atmosphere.sky_after),
        uv: i.atmosphere.uv.clone(),
        lighting: i.atmosphere.lighting,
        room_lights: Vec::new(),
        object_lights: Vec::new(),
        indoor: viewer_indoor,
        viewer_cell: i.viewer_cell,
        start_cell,
        drawn_cells: drawn,
        resident_cells: resident,
        land_view,
        land_views,
    }
}

/// **Item LV1 — the writer's inputs from the resident square** (`world/cells.md`
/// §3.8.2(g)–(j)): slot `(i, j)`'s block-frame origin is `((i − viewer_b_xoff)·192,
/// (j − viewer_b_yoff)·192)` with `viewer_b_xoff = mid_radius + (viewer block −
/// load block)` (`portals.md` §4.3.2(e)); each resident slot hands the writer
/// its `[min_zval, max_zval]` (`get_land_limits`, held on the block since its
/// `generate`) and its `side_cell_count`; a slot the square holds no block for
/// is null. `None` with no load point (§4.2's sealed-interior arm: no
/// landscape at all).
pub fn land_view_of(
    lscape: &ac_world::lscape::LScape,
    viewer_cell: u32,
    views: &[Vec<ac_world::inview::Plane>],
) -> Option<ac_world::inview::LandView> {
    let load = lscape.load_point()?;
    let r = lscape.mid_radius();
    let mid = 2 * r + 1;
    let (lbx, lby) = ((load >> 8) as i32, (load & 0xFF) as i32);
    let (vbx, vby) = (
        (viewer_cell >> 24) as i32,
        ((viewer_cell >> 16) & 0xFF) as i32,
    );
    let vslot = (vbx - lbx + r, vby - lby + r);
    let mut slots = Vec::with_capacity((mid * mid) as usize);
    for sx in 0..mid {
        for sy in 0..mid {
            let (bx, by) = (lbx - r + sx, lby - r + sy);
            let slot = if (0..=254).contains(&bx) && (0..=254).contains(&by) {
                let bw = ((bx as u32) << 8) | by as u32;
                lscape.get(bw).map(|b| ac_world::inview::SlotInput {
                    min_zval: b.min_zval,
                    max_zval: b.max_zval,
                    side_cell_count: b.detail.side_cell_count(),
                })
            } else {
                None
            };
            slots.push(slot);
        }
    }
    Some(ac_world::inview::draw_check_blocks(
        views, load, r, vslot, &slots,
    ))
}

/// **`camera.md` §3.11's `viewer_cell`** — the cell the drawn viewer stands in,
/// which `pipeline.md` §3.6 reads to choose between `LScape::draw` and
/// `DrawInside(cell)`.
///
/// Retail gets it for free: `SmartBox::update_viewer` sweeps a 0.3 m sphere
/// from the pivot out to the sought eye through `CTransition`, and
/// `sphere_path.curr_cell` at the end of that sweep IS the viewer's cell — the
/// camera crossed the cell→cell portals the body would have. **So does this
/// client now: [`update_viewer`] is that sweep, and production reads its cell.**
/// This function is what is left for a camera that was PLACED rather than
/// swept — a pose a parity row or a capture puts down by hand, and the frame
/// before the first sweep has run — so the cell is **asked of the position**:
/// the resident interior cell whose boundary (`bsp.md` §3.3's cell BSP,
/// `point_inside_cell`) contains the camera, tried on the character's own cell
/// first. No cell means the camera is outdoors — the outdoor landcell under it
/// — **but only when outdoors is reachable from where the character stands**:
/// on the landscape, or in a cell that `seen_outside` says can see out.
///
/// **That last clause is DERIVED, not §3.11's.** What §3.11 says about a
/// camera that leaves every cell is that it cannot: the sweep is a
/// `CTransition` with `PATH_CLIPPED`, so the eye stops at the first wall and
/// reaches the outdoors only through a doorway's `0xFFFFFFFF` portal; when
/// the sweep fails outright, `AdjustPosition(sought)` names the sought eye's
/// own cell, and when that fails too the viewer snaps to the player. A camera
/// that is PLACED rather than swept can sit in the void behind a sealed
/// dungeon wall, a position retail never draws from, and the choice here — the
/// character's cell, so the frame stays the room and not a landblock ring seen
/// from underground — is this client's, made where the sweep would have made
/// it unnecessary, and filed with the sweep itself (`client/BACKLOG.md`).
///
/// `cam` is the camera's `Position` — its cell and its block-local origin.
pub fn viewer_cell(
    land: &dyn ac_physics::collide::Landscape,
    cam: &Position,
    player_cell: u32,
    seen_outside: bool,
) -> u32 {
    let contains = |id: u32| cell_contains(land, id, cam);
    if !is_outdoor_cell(player_cell) && contains(player_cell) {
        return player_cell;
    }
    if let Some(id) = land
        .resident_env_cells()
        .into_iter()
        .find(|id| *id != player_cell && contains(*id))
    {
        return id;
    }
    if !is_outdoor_cell(player_cell) && !seen_outside {
        return player_cell;
    }
    outdoor_cell_at(cam).unwrap_or(player_cell)
}

/// Does the resident interior cell `id` contain the `Position` `p`? Its
/// boundary is the cell BSP (`bsp.md` §3.3), in the cell's own frame — the
/// point taken there by one block delta and one `globaltolocal`
/// (`Position::localtolocal`, `camera.md` §3.13.1 item 18).
fn cell_contains(land: &dyn ac_physics::collide::Landscape, id: u32, p: &Position) -> bool {
    let Some(ec) = land.env_cell(id) else {
        return false;
    };
    let in_block = get_block_offset(id, p.objcell.raw()) + p.frame.origin;
    let local = ec.frame.global_to_local_vec(in_block - ec.frame.origin);
    ac_physics::collide::bsp::point_inside_cell(&ec.cell_bsp, local)
}

/// `SmartBox::SmartBox`'s `viewer_sphere`: centre (0, 0, 0), **radius 0.3**
/// (`camera.md` §3.11 `[A8]`).
pub const VIEWER_SPHERE_RADIUS: f32 = 0.3;

/// Where the camera is DRAWN this frame — [`update_viewer`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewer {
    /// The drawn eye — `Render::viewer_pos`, a `Position`: the sweep's
    /// `curr_cell` and the block-local origin in it (`camera.md` §3.13.1 items
    /// 11–12).
    pub pos: Position,
    /// `SmartBox::viewer_cell`; `None` on §3.11's third arm.
    pub cell: Option<u32>,
    /// `set_viewer(.., snap = 1)` — the sought position is reset to [`Self::pos`]
    /// as well, which is how the "everything failed" arm kills the lerp.
    pub snap: bool,
    /// §3.11.1's step count of the sweep that placed it; 0 when none ran.
    pub steps: usize,
    /// Arm 1: the sweep placed the eye (a zero-length sweep is still arm 1).
    pub swept: bool,
    /// Arm 1 only: a step was rejected — §3.4's `PATH_CLIPPED` stop fired.
    pub stopped: bool,
    /// Arm 1 only: `PERFECT_CLIP_OI` moved the eye onto a contact
    /// (`ADJUSTED_TS`, `collision.md` §3.3.1).
    pub clipped: bool,
}

/// Which of §3.11's outcomes placed the drawn eye — `--debug-line`'s sweep
/// state. The names are §3.11's and `collision.md` §3.3.1's; which arm a frame
/// took is a report, and nothing decides on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepState {
    /// Arm 1, and the sweep reached the sought eye untouched.
    Free,
    /// Arm 1, a step rejected by §3.4's `PATH_CLIPPED` stop with no clip.
    PathClipped,
    /// Arm 1, `PERFECT_CLIP_OI` rested the eye ON a contact (`ADJUSTED_TS`).
    Perfect,
    /// Arm 2: the sweep failed and `AdjustPosition(sought)` placed the eye.
    Adjusted,
    /// Arm 3: the player's own position, `snap = 1`.
    Snapped,
}

impl SweepState {
    pub fn name(self) -> &'static str {
        match self {
            SweepState::Free => "free",
            SweepState::PathClipped => "path-clipped",
            SweepState::Perfect => "perfect",
            SweepState::Adjusted => "adjusted",
            SweepState::Snapped => "snap",
        }
    }
}

impl Viewer {
    /// Which §3.11 outcome this is.
    pub fn state(&self) -> SweepState {
        if self.snap {
            SweepState::Snapped
        } else if !self.swept {
            SweepState::Adjusted
        } else if self.clipped {
            SweepState::Perfect
        } else if self.stopped {
            SweepState::PathClipped
        } else {
            SweepState::Free
        }
    }
}

/// **`camera.md` §3.11 — `SmartBox::update_viewer`**, once per render frame:
/// sweep the 0.3 m eye sphere from the pivot point to the sought eye through
/// `ac_physics`' transition machine under `state` (production passes
/// [`ac_physics::collide::transition::object_info::VIEWER`], `0x5C`), and draw
/// the camera where it stopped. The camera is **pulled in** by geometry and
/// never goes through anything; there is no separate occlusion ray.
///
/// Every position is a `Position` (`camera.md` §3.13.1 items 9–11): `pivot`
/// is the pivot part's frame plus the manager's pivot offset, in the PLAYER's
/// block; `sought` is `viewer_sought_position`, what the §3.4 lerp last
/// produced, in the cell of the drawn viewer the last quantum stepped from
/// (`camera.md` §3.13.3.1). §3.13.5: this body calls
/// `Position::localtoglobal` exactly once, re-expressing `sought` in the
/// pivot's cell before it builds `from`/`to` — every frame, unconditionally,
/// with no rebase-on-transition path. The three outcomes are §3.11's, in order:
///
/// 1. the sweep succeeds — the eye is its `curr_pos`, the cell its `curr_cell`;
/// 2. it fails and [`adjust_position`] places the sought eye — drawn there;
/// 3. neither — the player's own position, with `snap`.
///
/// **The start cell** (§3.11, `collision.md` §3.12.1(e)): a player with no cell
/// snaps; outdoors the viewer inherits `player->cell` — no pick at all; indoors
/// it is `AdjustPosition(F, viewer_sphere.center)` on the pivot —
/// [`adjust_position`], `find_visible_child_cell` over the player's cell and its
/// stab list — falling back to `player->cell` when that returns 0.
///
/// This machine never fails a transition outright (a blocked step is not a
/// failed transition, `collision.md` §3.7), so arms 2 and 3 are reached today
/// only when no start cell can be found at all. They are wired, not exercised.
pub fn update_viewer(
    land: &dyn ac_physics::collide::Landscape,
    player: &Position,
    pivot: &Position,
    sought: &Position,
    state: u32,
) -> Viewer {
    let player_cell = player.objcell.raw();
    let snapped = Viewer {
        pos: *player,
        cell: None,
        snap: true,
        steps: 0,
        swept: false,
        stopped: false,
        clipped: false,
    };
    // §3.11's second line: a player with no cell (this surface does not hold
    // it) is the snap arm.
    let has_cell = if is_outdoor_cell(player_cell) {
        land.cell(player_cell).is_some()
    } else {
        land.env_cell(player_cell).is_some()
    };
    if !has_cell {
        return snapped;
    }
    // §3.12.1(e): "if the player is outdoors the viewer simply inherits
    // `player->cell` — no pick at all; otherwise it calls
    // `CPhysicsObj::AdjustPosition` on the pivot frame with
    // `viewer_sphere.center` as the offset, falling back to `player->cell`
    // when that returns 0."
    let cell = if is_outdoor_cell(player_cell) {
        player_cell
    } else {
        adjust_position(land, pivot).unwrap_or(player_cell)
    };
    // §3.11, verbatim: `from = Position(cell, F)` — the pivot's frame with the
    // start cell stamped on it — and `to = Position(cell, sought rebased into
    // from's cell)`: the ONE `Position::localtoglobal` of §3.13.5, delta then
    // add, every frame.
    let from = Position::new(LandcellId(cell), pivot.frame);
    let to = Position::new(
        LandcellId(cell),
        AcFrame::from_origin(from.localtoglobal(sought)),
    );
    match ac_physics::collide::transition::viewer_transition(
        state,
        VIEWER_SPHERE_RADIUS,
        &from,
        &to,
        land,
    ) {
        Some(v) => {
            // `set_viewer(&curr_pos, 0)` — the sweep's `curr_pos` VERBATIM: nothing runs
            // on it between `find_valid_position` and `set_viewer` (`camera.md`
            // §3.13.3.1 item 3, A·R388; item CA3). Any renormalising is the sweep's own:
            // `adjust_check_pos`'s block shift on each committed cell, and the guarded
            // `adjust_to_outside` in `check_other_cells`' no-cell arm (`collision.md`
            // §3.12.1(d) arm 2, `Transition::commit_pick`).
            let p = v.position;
            Viewer {
                // Item CV1 — `collision.md` §3.12.1 (e): `viewer_cell := sphere_path.curr_cell`,
                // NULL after a no-cell commit (§3.12.1 (d)).
                cell: (!v.cell_null).then(|| p.objcell.raw()),
                pos: p,
                snap: false,
                steps: v.num_steps,
                swept: true,
                stopped: v.stopped,
                clipped: v.clipped,
            }
        }
        None => match adjust_position(land, sought) {
            Some(c) => Viewer {
                // `set_viewer(sought)` with `viewer_cell = cell2`: the sought
                // `Position` as it is, the cell beside it.
                pos: Position::new(
                    LandcellId(c),
                    AcFrame::from_origin(
                        get_block_offset(c, sought.objcell.raw()) + sought.frame.origin,
                    ),
                ),
                cell: Some(c),
                snap: false,
                steps: 0,
                swept: false,
                stopped: false,
                clipped: false,
            },
            None => snapped,
        },
    }
}

/// `CPhysicsObj::AdjustPosition` as `collision.md` §3.12.1(e) states it, for
/// the `Position` `p` — which cell holds it. The cell `p` carries is the one
/// the search starts from.
///
/// **An interior id** — `CEnvCell::find_visible_child_cell`: "the cell itself
/// first (`point_in_cell`), then every id in the cell's `stab_list` looked up
/// in `CEnvCell::visible_cell_table` and asked `point_in_cell`" — first hit
/// wins. The candidate set is NOT the transition's `CELLARRAY`: the camera
/// reaches cells the body's portal closure would not, by a different rule.
/// "When no candidate claims the point it reads `CObjCell::seen_outside` and
/// only then calls `Position::adjust_to_outside` and returns the landcell.
/// With `seen_outside` clear — a true dungeon — it returns 0 and the caller
/// keeps what it had." A cell this surface does not hold is a NULL
/// `GetVisible` and answers nothing.
///
/// **The band and the outdoor arm** (item CV1, `collision.md` §3.10 step 1, which
/// §3.3.2 names as `AdjustPosition`'s statement): the cell id's low word must lie in
/// `0x1–0x40` (outdoor), `0x100–0xFFFD` (indoor) or be `0xFFFF` (the whole block) — any
/// other id fails; an outdoor id ⇒ `adjust_to_outside` + `GetVisible(cell)`: the landcell
/// under the point, when this surface holds it.
pub fn adjust_position(land: &dyn ac_physics::collide::Landscape, p: &Position) -> Option<u32> {
    let start = p.objcell.raw();
    let low = start & 0xFFFF;
    // [DERIVED — `collision.md` §3.10 step 1 (item CV1): `0xFFFF` passes the band; which arm it
    // takes is not spelled out — ours renormalises it with the outdoor arm's `adjust_to_outside`.]
    let outdoor = (0x1..=0x40).contains(&low) || low == 0xFFFF;
    if !outdoor && !(0x100..=0xFFFD).contains(&low) {
        return None;
    }
    if outdoor {
        return outdoor_cell_at(p).filter(|id| land.cell(*id).is_some());
    }
    let ec = land.env_cell(start)?;
    if cell_contains(land, start, p) {
        return Some(start);
    }
    if let Some(id) = ec
        .stab_list
        .iter()
        .copied()
        .find(|id| cell_contains(land, *id, p))
    {
        return Some(id);
    }
    if ec.seen_outside {
        return outdoor_cell_at(p);
    }
    None
}

/// The landcell id under a `Position` — `Position::get_outside_cell_id`
/// (`physics/frame.md` §3.6, `camera.md` §3.13.4): the cell re-derived from the
/// block-local origin, across block seams when the origin has spilled. `None`
/// off the map.
pub fn outdoor_cell_at(p: &Position) -> Option<u32> {
    p.outside_cell_id()
}

/// `RenderUI::ComputeGameViewport` clamped to a target of `(w, h)` — the rect
/// both the window and a capture put in [`FrameInputs::base`], computed once so
/// they cannot compute it differently.
pub fn clamp_viewport(view: (i32, i32, i32, i32), w: u32, h: u32) -> (u32, u32, u32, u32) {
    let (vx, vy, vw, vh) = view;
    let x = (vx.max(0) as u32).min(w.saturating_sub(1));
    let y = (vy.max(0) as u32).min(h.saturating_sub(1));
    let cw = (vw.max(1) as u32).min(w - x).max(1);
    let ch = (vh.max(1) as u32).min(h - y).max(1);
    (x, y, cw, ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_clamps_into_the_target() {
        assert_eq!(clamp_viewport((0, 0, 800, 600), 800, 600), (0, 0, 800, 600));
        // A rect wider than the surface (a resize mid-flight) is trimmed, never
        // allowed to name pixels the attachment does not have.
        assert_eq!(
            clamp_viewport((0, 0, 4000, 4000), 800, 600),
            (0, 0, 800, 600)
        );
        // A degenerate rect still names at least one pixel.
        assert_eq!(clamp_viewport((0, 0, 0, 0), 800, 600), (0, 0, 1, 1));
        // An origin past the edge is pulled back inside it.
        assert_eq!(
            clamp_viewport((900, 700, 10, 10), 800, 600),
            (799, 599, 1, 1)
        );
    }

    /// `camera.md` §3.11 / `pipeline.md` §3.6: the frame's cell is the
    /// CAMERA's. Two synthetic rooms in Holtburg's block — a 10 m room and a
    /// 1 m threshold against its east wall, the threshold `seen_outside` — and
    /// the character standing in the threshold throughout.
    #[test]
    fn the_viewer_cell_is_asked_of_the_camera_not_the_character() {
        use ac_physics::collide::FlatLandscape;
        use ac_types::frame::Frame;
        let block = 0xA9B4_0000u32;
        let (room, threshold) = (block | 0x016A, block | 0x016E);
        let mut land = FlatLandscape::slope(block | 1, 0.0, Vec3::Z);
        land.add_room(
            room,
            Frame::from_origin(Vec3::new(10.0, 10.0, 0.0)),
            10.0,
            3.0,
            0.0,
        );
        land.add_room(
            threshold,
            Frame::from_origin(Vec3::new(20.0, 14.0, 0.0)),
            1.0,
            3.0,
            0.0,
        );
        // Every camera is a `Position` in the block: block-local origins, the
        // block's own landcell id beside them.
        let at = |p: Vec3| Position::new(LandcellId(block | 1), AcFrame::from_origin(p));
        let in_room = at(Vec3::new(15.0, 15.0, 1.5));
        let in_threshold = at(Vec3::new(20.5, 14.5, 1.5));
        let outside = at(Vec3::new(25.0, 14.5, 1.5));
        // The camera in the room behind the body: the room, not the threshold.
        assert_eq!(viewer_cell(&land, &in_room, threshold, true), room);
        // The camera beside the body: the body's own cell.
        assert_eq!(
            viewer_cell(&land, &in_threshold, threshold, true),
            threshold
        );
        // The camera outdoors behind the body: the landcell under it — block
        // A9B4, land cell (1, 0) → 1·8 + 0 + 1.
        assert_eq!(viewer_cell(&land, &outside, threshold, true), 0xA9B4_0009);
        assert_eq!(outdoor_cell_at(&outside), Some(0xA9B4_0009));
        // The same camera position with the body in a SEALED cell is not
        // outdoors — it is through a wall — and the frame stays on the body.
        assert_eq!(viewer_cell(&land, &outside, threshold, false), threshold);
        // The body outdoors and the camera in a room: the room.
        assert_eq!(viewer_cell(&land, &in_room, block | 1, true), room);
        // The body outdoors and the camera outdoors: the landcell.
        assert_eq!(viewer_cell(&land, &outside, block | 1, true), 0xA9B4_0009);
        // Off the map — an origin that has spilled west of block 0 — the
        // body's cell stands.
        let off_map = Position::new(
            LandcellId(0x0000_0001),
            AcFrame::from_origin(Vec3::new(-5.0, -5.0, 0.0)),
        );
        assert_eq!(viewer_cell(&land, &off_map, block | 1, true), block | 1);
    }

    #[test]
    fn the_regime_is_a_property_of_the_pass() {
        let same = |a: &SkyParams, b: &SkyParams| {
            a.dir_to_sun == b.dir_to_sun && a.sun_color == b.sun_color && a.ambient == b.ambient
        };
        // Outdoors, `seen_outside` is irrelevant — the outdoor arm is the one
        // §4.2's `outdoor || cell->seen_outside` is named after.
        assert!(same(&sky_of(false, false, None), &SkyParams::default()));
        assert!(same(&sky_of(false, true, None), &SkyParams::default()));
        assert!(same(&sky_of(true, true, None), &SkyParams::indoor()));
        assert!(same(&sky_of(true, false, None), &SkyParams::dungeon()));
        // The three are genuinely different regimes — a helper that returned
        // one of them always would pass the three checks above.
        assert!(!same(&SkyParams::default(), &SkyParams::indoor()));
        assert!(!same(&SkyParams::indoor(), &SkyParams::dungeon()));
    }
}

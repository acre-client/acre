//! Drawing a loaded block's LBI statics with the real material layer:
//! `ac-world`'s instantiated meshes, placed as BLOCK-LOCAL `Position`s and
//! related to the viewer's block by one `get_block_offset` per object per frame
//! (`render/camera.md` §3.13; `cells.md` §3.6, objects.md §3.6/§3.8), painted per subset by the
//! CSurface binding law (material.md §3.4), lit by the static burn-in
//! (lighting.md §3.4), with masked subsets deferred to the two alpha lists
//! and flushed clip-first in insertion order after all opaque geometry
//! (material.md §3.5/§3.6 — **no sort**).
//!
//! Spec-backed: the geometry (objects.md §3.1–§3.5), per-part model
//! matrices (`convert`), per-subset materials off the §3.5 subset table
//! (solid colour / textured / clipmap, blend classes, alpha-test refs,
//! translucency alpha, depth-write law, WRAP-iff-stippled addressing), the
//! §3.6 defer/flush order with the 3,000 caps, and the burn-in arithmetic.
//!
//! Stated placeholders (ledger; own-render reference rung): the fragment
//! **composition** — `base × clamp(ambient + sun·N·L + burn + luminosity)
//! × diffuse` — is a reading of the fixed-function modulate stage
//! (material.md §3.4 DERIVED; the exact FF plumbing is not pixel-specced);
//! the **sun/ambient values** are the region's (`render/lighting.md` §3.6.7,
//! `SkyParams::from_world_lights`) wherever a light tick has run, and a
//! harness's pinned `SkyParams::default()` in a tool that runs no clock.
//!
//! **The burn-in trigger is no longer an assumption, and it moved (A·R81).**
//! lighting.md §3.4 reads the burn-in's one call site: `DrawEnvCell`, on an
//! indoor cell's own built mesh. Object parts are NOT burned here any more —
//! they carry `lighting::UNBURNED_DIFFUSE`, which §3.6.8 (A·R91) pins as
//! opaque WHITE, and take light through §3.6's hardware slots plus the
//! ambient and sun terms. **Still open (§5): HOW a static GfxObj takes its
//! static light** — the SetSurface path, a separate RE item. Until it lands a
//! point light does not tint the object beside it OUTDOORS, which is a visible
//! loss and is filed in `client/BACKLOG.md`.

use crate::appearance::PartAppearance;
use crate::convert;
use crate::lighting;
use crate::lod::LodFrame;
use crate::material::{self, DrawRoute, Material, MaterialKind, TexBits, TexRecord};
use crate::renderer::DEPTH_FORMAT;
use crate::sampling::{upload_dxt_chain, upload_world_texture, TexturePrefs};
use crate::space;
use crate::texture::RgbaImage;
use ac_types::frame::F_EPSILON;
use ac_types::position::Position;
use ac_types::DataId;
use ac_world::block::{BlockLight, StaticInstance};
use glam::Mat4;
use glam::Vec3;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use wgpu::util::DeviceExt;

/// One GPU static vertex: position + normal + UV straight from the built
/// mesh (objects.md §3.3) plus the burned diffuse channel (lighting.md
/// §3.4; bytes r, g, b, a — repacked from the D3DCOLOR word at build).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct StaticVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub diffuse: [u8; 4],
}

/// One unique (GfxObj, burn) mesh's upload data. Instances with identical
/// burned lighting share; a lit instance gets its own copy (the burn is
/// per-mesh vertex data, lighting.md §3.4).
#[derive(Debug, Clone, PartialEq)]
pub struct MeshData {
    pub gfx: DataId,
    pub vertices: Vec<StaticVertex>,
    pub indices: Vec<u16>,
    /// **Item PD1** — the hash of the mesh's bytes, taken ONCE when the mesh is made
    /// ([`MeshData::new`]) and again only where its vertices are rewritten (a burn,
    /// [`MeshData::rekey`]) — the device's dedup key (`world/objects.md`: one built mesh per
    /// GfxObj record), never recomputed per `add_scene`.
    pub key: u64,
    /// **Item MM6** — the mesh RECORD these bytes were built from (the GFXOBJ / room
    /// `TriMesh` its record cache holds): `world/memory.md` S11.1 D1's device pair is kept
    /// for that record's life ([`record_mesh`]).
    pub record: MeshRecord,
}

/// **Item MM6** — a weak handle on a mesh RECORD (the `TriMesh` its record cache holds),
/// compared by identity. Empty for a mesh built from no record.
#[derive(Debug, Clone, Default)]
pub struct MeshRecord(Option<std::sync::Weak<ac_world::mesh::TriMesh>>);

impl MeshRecord {
    /// The record `mesh` is.
    pub fn of(mesh: &Arc<ac_world::mesh::TriMesh>) -> MeshRecord {
        MeshRecord(Some(Arc::downgrade(mesh)))
    }

    /// The record's identity (0 for none).
    fn id(&self) -> usize {
        self.0.as_ref().map_or(0, |w| w.as_ptr() as usize)
    }

    /// Whether the record is still alive (always, for none).
    fn alive(&self) -> bool {
        self.0.as_ref().map_or(true, |w| w.strong_count() > 0)
    }
}

impl PartialEq for MeshRecord {
    fn eq(&self, other: &MeshRecord) -> bool {
        self.id() == other.id()
    }
}

impl MeshData {
    /// A mesh and its key.
    pub fn new(gfx: DataId, vertices: Vec<StaticVertex>, indices: Vec<u16>) -> MeshData {
        let mut m = MeshData {
            gfx,
            vertices,
            indices,
            key: 0,
            record: MeshRecord::default(),
        };
        m.rekey();
        m
    }

    /// Re-take the key after the vertices were rewritten (a burn).
    pub fn rekey(&mut self) {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for b in bytemuck::cast_slice::<_, u8>(&self.vertices) {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01B3);
        }
        for b in bytemuck::cast_slice::<_, u8>(&self.indices) {
            h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01B3);
        }
        self.key = h;
    }
}

/// A part's LOD table and the scale its viewer distance is divided by —
/// `world/envcell.md` §3.13.2.
///
/// The distance itself is §3.13.2.1's cascade, taken per frame by
/// [`StaticsRenderer::update_degrades`] off the part's LIVE model: from
/// `Render::viewer_pos`'s origin to the part's `gfxobj_scale`-scaled level-0
/// `sort_center` through the part's own frame (a), the object's origin
/// distance when the object is FAR (e), or the land cell's 2-D distance when
/// its cell is past 50 m (f) — the number the per-cell sort keys on (j).
/// **The part's scale is divided out BEFORE `Render.DegradeDistance` is
/// subtracted** (§3.13.2.1(c)): `get_degrade(CYpt / gfxobj_scale.z)`, the
/// **z** component alone.
#[derive(Debug, Clone, PartialEq)]
pub struct PartDegrade {
    pub table: std::sync::Arc<ac_dat::DegradeInfo>,
    /// §3.13.2.1(c): `gfxobj_scale.z`, the divisor applied to the distance
    /// before `get_degrade` sees it.
    pub scale_z: f32,
}

/// `render/material.md` §3.7(j): which side of a building's DETAIL WINDOW a draw
/// belongs to. `DrawBuilding` arms `curr_detail_surface` around the shell, and
/// while it is armed `DrawMesh` defers nothing; `DrawPartCell` and every
/// `DrawEnvCell` of the building's portal pass close it. So a shell subset §3.6
/// would defer is built twice and exactly one of the two draws each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Window {
    /// Every draw but those two.
    Always,
    /// The shell subset drawn INLINE — only when [`StaticsRenderer::record_shells`]
    /// is told the window is still open.
    Open,
    /// The same subset on §3.6's deferred list, as it has always been — drawn
    /// everywhere except inside an open window.
    Closed,
}

/// **Item TP2d's sabotage arm.** Restores the route this client HAD before
/// TP2d: every clip-list entry drawn through §3.4 with `forceAlpha = true`
/// (`force_alpha: route == DrawRoute::ClipList`, item TP2 `6d9e9d0`), which
/// skips the clipmap arm — so the banner blends with no alpha test and, by the
/// write law, **no depth write**. That is the picture captured at
/// Uziz on `5c6387d`: the portal's swirl drawn over the sign's text, because
/// nothing put the board in the depth buffer for the motes to fail against.
///
/// A sabotage arm is only ever a path the client really had
/// (`render/particles.md` §3.8.2's *"a client that drains a clipmap entry
/// blended with depth write off … has no banner depth for the motes to fail
/// against"* is the description of this one).
pub static PRE_TP2D_CLIP_FORCE_ALPHA: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// One draw: a subset of one placed part — mesh + index range + transforms
/// + its material and routing facts.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawItem {
    /// Index into [`StaticsScene::meshes`].
    pub mesh: usize,
    /// The indoor CELL this subset belongs to, or 0 for anything that is not a
    /// cell's content (`world/portals.md` 5.6, roadmap B.7).
    ///
    /// It is the join [`CellClip`] needs: the portal walk answers *which cells
    /// this frame draws and through what screen rect*, and a draw has to be
    /// attributable to a cell for that answer to reach the GPU. Zero is not a
    /// legal EnvCell id (`world/envcell.md` 3.1 starts the selector at
    /// `0x0100`), so it doubles as "no cell" without a second field.
    pub cell: u32,
    /// The `objcell_id` whose LANDBLOCK [`Self::model`]'s translation is
    /// measured from (`camera.md` §3.13.1 item 14). The renderer adds
    /// `get_block_offset(viewer_cell, block)` to it per frame — delta, then
    /// add — and never holds an absolute.
    pub block: u32,
    /// Which PART of the instance this subset belongs to.
    ///
    /// One part is several subsets (one per surface), so this is many-to-one,
    /// and it is the join a caller needs to re-pose a scene: `physics/
    /// animation.md` §3.10 writes ONE world frame per part, and every subset of
    /// that part takes the same model matrix. See
    /// [`StaticsRenderer::set_part_transforms`].
    pub part: usize,
    /// Which INSTANCE of the scene this subset belongs to — the index of the
    /// placed object in the list the scene was built from, shifted by
    /// [`merge_scene`] so it stays unique across a merge.
    ///
    /// `part` is an index within its own instance, so it cannot address one
    /// object in a merged scene; this can. It is the join
    /// [`StaticsRenderer::set_object_delta`] needs to move ONE object's every
    /// subset at the physics clock without rebuilding the list —
    /// `physics/animation.md` §3.11's per-sweep `draw_pos` copy for the
    /// player's own body.
    pub object: usize,
    /// Range in the mesh's index buffer (`face_start·3 .. ·3`, §3.5).
    pub indices: Range<u32>,
    /// The part's model matrix with a BLOCK-LOCAL translation
    /// (`convert::model_to_world_ac` over the part's block-local frame).
    pub model: Mat4,
    /// Rotation-only normal transform (`convert::model_rotation`).
    pub rot: Mat4,
    /// Index into [`StaticsScene::materials`].
    pub material: usize,
    /// **An OBJECT mesh's drawing sphere, in MESH space** — `Some` for every
    /// part the object pass draws (a landblock static, a cell's prop, a
    /// dynamic), `None` for a cell's own room mesh and a building shell. It is
    /// what `Render::viewconeCheck(gfxobj->drawing_sphere)` tests per portal
    /// view (`world/envcell.md` §3.11.3, `world/portals.md` §5.6.2 (c)/(f)):
    /// the region ACCEPTS or REJECTS the whole part on this sphere and never
    /// clips it. Carried in mesh space so a re-posed part (the player's body,
    /// a swung door) is tested where it now stands.
    pub cone: Option<([f32; 3], f32)>,
    /// **Item PF5** — a building SHELL's drawing sphere, in mesh space (`None` for
    /// everything else): `DrawBuilding` draws the shell part through `CPhysicsPart::Draw`
    /// → `RenderDeviceD3D::DrawMesh`, whose `viewconeCheck(gfxobj->drawing_sphere)`
    /// (`render/pipeline.md` §3.9.9, §3.10.6.1(c)) rejects a shell outside every view.
    /// Kept apart from [`Self::cone`], which is the object pass's region test and never
    /// a shell's.
    pub shell_sphere: Option<([f32; 3], f32)>,
    /// The part's level-0 `CGfxObj::sort_center` in MESH space — the point
    /// `world/envcell.md` §3.13.2.1(a) measures the viewer distance to, once
    /// `model` (the part's frame and scale) has placed it. It keys
    /// `portals.md` §4.3.2(j)'s per-cell part sort (farthest first).
    pub sort_center: [f32; 3],
    /// The OBJECT's own `m_position` origin (block-local to `block`) —
    /// `CPhysicsObj::UpdateViewerDistance` measures it (`world/envcell.md`
    /// §3.13.2.1(e)) to choose between the exact per-part anchor and the
    /// inherited object distance.
    pub object_origin: [f32; 3],
    /// `IsPartOfPlayerObj` (`portals.md` §5.6.2 (e)): the player's parts skip
    /// the frame stamp and are drawn by EVERY cell that holds them.
    pub player: bool,
    /// The OTHER cells this object is registered in beyond [`Self::cell`]
    /// (`collision.md` §3.8.1(h)'s `add_shadows_to_cells` list) — each of them
    /// offers the part to its own regions.
    pub cells: Vec<u32>,
    /// The LAND cells this subset's object is registered in
    /// (`physics/collision.md` §3.8.1): a landblock static's rectangle, a
    /// building's one sort cell. Empty for a room, a cell prop and a dynamic,
    /// whose land registration — outdoors, AND an interior-celled one's that
    /// reached the land rectangle (§3.8.1 "(d′) consequence", item DOOR6) — is
    /// the land cells of [`Self::cells`]; either way they file into the land
    /// cells' object lists whatever [`Self::cell`] is (`land_filing`).
    pub land_cells: Vec<u32>,
    /// A building SHELL — drawn by `DrawBuilding` after the building's rooms,
    /// never by `DrawObjCell` (`world/portals.md` §4.3 (i)).
    pub shell: bool,
    /// `material.md` §3.7(j): [`Window::Always`] but for a building shell's
    /// deferring subset under an armed building window.
    pub window: Window,
    /// material.md §3.5 mask bit 0 → §3.4 WRAP addressing.
    pub stippled: bool,
    /// §3.6: clip-list entries redraw with `forceAlpha` at flush.
    pub force_alpha: bool,
    /// `render/lighting.md` §3.6.3: the hardware lights armed for the PART this
    /// subset belongs to — at most [`lighting::MAX_HARDWARE_LIGHTS`], in slot
    /// order, dynamic before static.
    ///
    /// Empty for every outdoor draw, and that is §3.6.1's law rather than a
    /// simplification: `minimize_object_lighting` is called only when
    /// `useSunlight == 0`, so outdoors nothing re-selects and a point light does
    /// not touch an object at all. Empty for a cell's own room mesh too — §3.4
    /// burns that into the vertex channel, and §3.6.5's
    /// `minimize_envcell_lighting` arms only DYNAMIC lights, of which this
    /// client has none.
    ///
    /// The selection is per MESH, not per subset (§3.6.3 runs inside
    /// `DrawMeshInternal`); every subset of one part therefore carries the same
    /// list.
    pub lights: Vec<BlockLight>,
    /// The LOD table this subset's PART declares — `world/envcell.md` §3.13.
    ///
    /// `None` for a part whose GfxObj declares no table, which draws at every
    /// distance. When it is `Some`, [`StaticsRenderer::update_degrades`] runs
    /// §3.13.2 against it once per frame and the draw is **skipped** when the
    /// selected level names GfxObj DID 0 — `CPhysicsPart::Draw`'s
    /// `gfxobj[deg_level] == NULL` return, which is why a quarter of every
    /// dungeon's statics have never been seen by anybody.
    ///
    /// It rides on the ITEM rather than being looked up by [`Self::part`]
    /// because `part` is an index within its own instance: two merged
    /// instances' part 0 are different parts, and only the doll's
    /// single-instance scenes can key on it (see
    /// [`StaticsRenderer::set_part_transforms`]).
    pub degrade: Option<PartDegrade>,
    /// Which entry of the part's LOD table this subset's MESH is. The part is
    /// built once per level (`CPhysicsPart::gfxobj[]`, §3.13.3 — each level's
    /// GfxObj its own record with its own built mesh, `world/objects.md`
    /// §3.8), and a frame draws the slot whose level `get_degrade` selects.
    /// 0 for a part with no table.
    pub level: u8,
    /// That entry's `degrade_mode` — the part's billboard mode at this level
    /// (§3.13.1a: 1 rigid, 2 `set_vector_heading`, 3/4/5 about x/y/z); 1 for a
    /// part with no table.
    pub mode: u32,
    /// The part's PHYSICS frame, block-local — `CPhysicsPart::pos`, which
    /// `calc_draw_frame` copies into `draw_pos` and re-aims (§3.13.1a).
    pub frame: ac_dat::setup::Frame,
    /// The part's `gfxobj_scale`, applied at the device matrix.
    pub scale: [f32; 3],
    /// Which of `render/lighting.md`'s regimes produced this mesh's vertex
    /// diffuse channel — and therefore how the shader must read it.
    ///
    /// The two are not interchangeable and the shader cannot tell them apart
    /// from the bytes: §3.6.8's unburned object vertex is opaque WHITE, which
    /// is `C_A = C_D = (1,1,1)` and multiplies (§3.6.7, the OBJECT path);
    /// §3.4's burned cell vertex is the room's static lighting already
    /// accumulated, which §3.4.4 (A·R195) binds into **EMISSIVE** over a flat
    /// white material — so it is ADDED, never multiplied. No longer a
    /// divergence: a burned vertex read as `C_D` multiplies the room by the
    /// ambient level and blacks out every wall no torch reaches, which is what
    /// item HL1 shipped and a live comparison caught (item HL1d).
    pub light_mode: LightMode,
    /// **Item PICK1** — the part's `CPhysicsObj` id and its GfxObj's DRAWING geometry, when
    /// the part belongs to a world object with an id (`render/pipeline.md` §3.9.4:
    /// `check_curr_object`); `None` for everything else, which the pick never tests. The
    /// builder sets `None`; the caller that knows the ids stamps it (`acre::play::pick`).
    pub pick: Option<PartPick>,
}

/// **Item PICK1** — what `RenderDeviceD3D::DrawMesh`'s pick test reads off the part it is
/// drawing (`render/pipeline.md` §3.9.4–§3.9.5): the owner's object id (the answer's
/// identity) and the GfxObj's drawing sphere + drawing polygons.
#[derive(Debug, Clone, PartialEq)]
pub struct PartPick {
    pub gid: u32,
    pub geom: Arc<ac_world::pick::PickGeom>,
}

/// **Item PICK1** — the selection ray as `Render::update_viewpoint` leaves it for one world
/// draw (`render/pipeline.md` §3.9.2): the viewer's cell, its block-local origin
/// (`frameContext.viewer.viewpoint`) and the world-space unit direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionRay {
    pub viewer_cell: u32,
    pub origin: Vec3,
    pub dir: Vec3,
}

/// **Item PICK1 — `Render`'s selection state across one world draw** (`render/pipeline.md`
/// §3.9.1–§3.9.6) and `CPhysicsPart`'s in-view words (`ui/panels.md` §6.21.5.1 item 7): what
/// [`StaticsRenderer::arm_selection`] raises before the draw, what the walk's part draws
/// write, and what [`StaticsRenderer::take_selection`] reads back after it.
#[derive(Debug, Default)]
struct Selection {
    /// `check_selection` and the ray built from the stored cursor; `None` = no pick armed.
    ray: Option<SelectionRay>,
    /// `CPhysicsPart::viewcone_check_object_id` (0 = none).
    in_view_id: u32,
    /// `m_MouseSelectData` — the SPHERE and POLYGON records.
    select: ac_world::pick::MouseSelect,
    /// `CPhysicsPart::selected_object_in_view`'s store of 1, made by this draw.
    in_view: bool,
}

/// A block's statics expanded for upload: unique meshes, loaded materials,
/// and the three draw lists — opaque (inline, traversal order), then the
/// deferred clip and alpha lists (insertion order, flushed clip-first with
/// no sort, §3.6).
#[derive(Debug, Default, Clone)]
pub struct StaticsScene {
    pub meshes: Vec<MeshData>,
    /// Shared surface RECORDS (`world/objects.md` §3.8: applied at draw, never
    /// baked). `Arc` so a per-landblock fragment (HH3c) holds the same decoded
    /// record every other block using that surface holds, not a copy.
    pub materials: Vec<Arc<Material>>,
    pub opaque: Vec<DrawItem>,
    pub clip: Vec<DrawItem>,
    pub alpha: Vec<DrawItem>,
    /// How many placed instances the items' [`DrawItem::object`] indices span
    /// — the offset [`merge_scene`] applies to the next scene's.
    pub objects: usize,
}

/// Scene build knobs — the §3.6/§3.4 config values at their defaults, and
/// the block's light list (pre-selected by `lighting::select_static_lights`).
pub struct SceneParams<'a> {
    /// The STATIC light list, already in `lighting::select_static_lights`'
    /// nearest-first order and capped at `max_static_lights` (§3.2).
    pub lights: &'a [BlockLight],
    /// The DYNAMIC light list, same order (§3.2). This client authors none —
    /// spell and effect lights are unbuilt — but §3.6.3 offers dynamics a slot
    /// *before* statics, so the parameter exists rather than the order being
    /// silently unrepresentable.
    pub dynamic_lights: &'a [BlockLight],
    pub static_light_factor: f32,
    pub alpha_delay_mask: u8,
    pub multipass_alpha: bool,
    /// `render/material.md` §3.7(c)/(j): `DrawEnvCell`'s window — the region's
    /// ENVIRONMENT detail surface is armed (`Render.BuildingDetailTextures` and
    /// terrain-tex position 2's SurfaceTexture), so every subset of a room mesh
    /// draws inline.
    pub environment_window: bool,
    /// `DrawBuilding`'s window — the BUILDING detail surface (position 1) — so a
    /// shell's deferring subsets get their [`Window::Open`] twins.
    pub building_window: bool,
    /// `render/sky.md` §3.2: `GameSky::Draw` sets the device byte `+0x7E0` for
    /// the length of the pass, and `material.md` §3.7(j) row 1 is `DrawMesh`
    /// testing that same byte ("the material override") to draw INLINE — so
    /// every sky subset, blend-class and clipmap included, draws immediately in
    /// mesh order with its own §3.4 state, and nothing reaches the lists.
    pub sky_pass: bool,
    /// **Item HH13c — `world/crossing.md` §2 row 3 / `lighting.md` §3.4:**
    /// retail burns a promoted interior cell on its FIRST DRAW
    /// (`DrawEnvCell` → `SetStaticLightingVertexColors`), drawn cells only,
    /// never on the crossing frame. With this set the room mesh is built with
    /// a placeholder diffuse (no burn call) and the device burns it the first
    /// time the cell is drawn (`WorldGpu::burn_drawn_rooms`, keyed on a
    /// never-burned generation). The object parts are unchanged (never burned).
    pub defer_room_burn: bool,
}

impl Default for SceneParams<'_> {
    fn default() -> Self {
        Self {
            lights: &[],
            dynamic_lights: &[],
            static_light_factor: lighting::STATIC_LIGHT_FACTOR_DEFAULT,
            alpha_delay_mask: material::ALPHA_DELAY_MASK_DEFAULT,
            multipass_alpha: material::multipass_alpha(),
            environment_window: false,
            building_window: false,
            sky_pass: false,
            defer_room_burn: false,
        }
    }
}

/// How one instance takes its light — `render/lighting.md`'s three regimes, and
/// they are properties of the PASS and the surface, not knobs.
///
/// §3.7's third regime, the landscape, is not here: terrain is drawn with
/// `SetFFLighting(FALSE)` through an entirely different renderer.
///
/// **Item DOOR2:** for an OBJECT part the two object arms are only the slot's own regime
/// ([`PassLight::Slot`]: a tool's batched draw, a `CreatureMode` scene, the build's first
/// light words; item DOOR5: the world's deferred flush is [`PassLight::Land`]). A part drawn
/// by a cell walk takes the regime of the pass that drew it ([`PassLight::Land`] /
/// [`PassLight::Cell`]) — §3.6.1: "a property of the pass, not of the object".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightMode {
    /// **Outdoor object** (§3.6.1, `useSunlight == 1`): not burned, and NO
    /// per-mesh selection runs — the sun in slot 0 and `D3DRS_AMBIENT`, nothing
    /// else. A torch beside the crate contributes nothing.
    OutdoorObject,
    /// **An indoor cell's own room mesh** (§3.4): burned once into the vertex
    /// diffuse from the static-light list, at `static_light_factor`. The
    /// hardware slots carry only dynamic lights here (§3.6.5), so no per-mesh
    /// selection either.
    ///
    /// The burn-in has exactly one call site in the image and this is it, which
    /// is why nothing else in this crate burns.
    CellGeometry,
    /// **An object standing in a cell** (§3.6.1, `useSunlight == 0`): not
    /// burned, no sun, and up to eight hardware lights chosen per mesh per
    /// frame by §3.6.3's dynamic-first walk over §3.6.4's sphere test.
    IndoorObject,
}

/// FNV-1a over the burned diffuse words — the mesh-share key.
fn burn_key(words: &[u32]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for w in words {
        for b in w.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    h
}

/// Expand instantiated statics into a [`StaticsScene`]. `load` resolves one
/// surface DID to a completed [`Material`] (`material::load_material` over
/// the portal in the real path; synthetic in tests) — loaded once per DID.
/// Draw items keep instance → part → subset order, the traversal order the
/// §3.6 lists preserve; the deferred lists cap at 3,000 entries each
/// (overflow subsets are silently not drawn, §3.6).
pub fn build_statics_scene<E>(
    statics: &[StaticInstance],
    params: &SceneParams<'_>,
    mut load: impl FnMut(DataId) -> Result<Material, E>,
) -> Result<StaticsScene, E> {
    build_statics_scene_shared(statics, params, |did| load(did).map(Arc::new))
}

/// [`build_statics_scene`] whose loader hands back an already-SHARED record —
/// the per-landblock path (HH3c): a caller's record cache (`acre::scene::Dats`)
/// answers one `Arc<Material>` per surface DID, so every block's fragment
/// names the same decoded record and the renderer keys its one device texture
/// on [`Material::record`].
pub fn build_statics_scene_shared<E>(
    statics: &[StaticInstance],
    params: &SceneParams<'_>,
    mut load: impl FnMut(DataId) -> Result<Arc<Material>, E>,
) -> Result<StaticsScene, E> {
    let refs: Vec<&StaticInstance> = statics.iter().collect();
    build_scene(
        &refs,
        params,
        LightMode::OutdoorObject,
        |did, _inst, _part| load(did),
        |_inst, _part| 0,
    )
}

/// Expand ONE indoor cell: the room's own geometry, then the statics standing in
/// it, into a single scene in that order.
///
/// The two halves take light differently and the split is `render/lighting.md`'s,
/// not a convenience: the ROOM is [`LightMode::CellGeometry`] — burned once into
/// its vertex diffuse by §3.4's `SetStaticLightingVertexColors`, whose one call
/// site in the whole image is `DrawEnvCell` — while the STATICS are
/// [`LightMode::IndoorObject`], never burned, taking up to eight hardware lights
/// chosen per mesh by §3.6.3. Retail lights the crate and the room it stands in
/// by two different mechanisms and a client that unifies them is wrong twice.
///
/// `room` is `None` for a cell whose cellstruct has no drawing BSP:
/// `PView::DrawCells` skips such a cell in all three passes (`world/envcell.md`
/// §3.11/§4), so the statics are still expanded and the room is simply absent.
pub fn build_indoor_scene<E>(
    room: Option<&StaticInstance>,
    statics: &[StaticInstance],
    params: &SceneParams<'_>,
    mut load: impl FnMut(DataId) -> Result<Material, E>,
) -> Result<StaticsScene, E> {
    build_indoor_scene_shared(room, statics, params, |did| load(did).map(Arc::new))
}

/// [`build_indoor_scene`] over SHARED surface records — **item HH13c,
/// `world/objects.md` §3.8.0's SURFACE / RENDERSURFACE caches on the indoor
/// path**: the loader answers the one decoded `Material` per surface DID
/// (`Dats::material`), a hash hit for a record any resident cell already
/// uses, so an expansion decodes a texture once per process and not once
/// per cell per subset (the outdoor statics path, `build_statics_scene_shared`,
/// has taken this shape since HH3c).
pub fn build_indoor_scene_shared<E>(
    room: Option<&StaticInstance>,
    statics: &[StaticInstance],
    params: &SceneParams<'_>,
    mut load: impl FnMut(DataId) -> Result<Arc<Material>, E>,
) -> Result<StaticsScene, E> {
    let mut out = match room {
        Some(r) => build_scene(
            &[r],
            params,
            LightMode::CellGeometry,
            |did, _inst, _part| load(did),
            |_inst, _part| 0,
        )?,
        None => StaticsScene::default(),
    };
    let refs: Vec<&StaticInstance> = statics.iter().collect();
    let objects = build_scene(
        &refs,
        params,
        LightMode::IndoorObject,
        |did, _inst, _part| load(did),
        |_inst, _part| 0,
    )?;
    merge_scene(&mut out, objects);
    Ok(out)
}

/// `render/lighting.md` §3.6.2–§3.6.4: the hardware lights ONE indoor object
/// part takes from the static list — its world bounding sphere (§3.6.2:
/// `object_scale · sphere.center` through the part's placement, `object_scale ·
/// sphere.radius`) against each candidate, dynamic first. A part with no
/// drawing sphere on disk tests its origin with radius 0. The one body both
/// the expansion ([`build_scene`]) and a crossing's re-selection
/// ([`relight_indoor_objects`]) call.
pub fn object_part_lights(
    params: &SceneParams<'_>,
    cell: u32,
    frame: &ac_dat::setup::Frame,
    scale: [f32; 3],
    sphere: Option<([f32; 3], f32)>,
) -> Vec<BlockLight> {
    object_part_lights_at(
        params,
        cell,
        convert::model_to_world_ac(frame, scale),
        scale,
        sphere,
    )
}

/// [`object_part_lights`] on the part's model matrix itself (`frame` through
/// [`convert::model_to_world_ac`]) — the one body. **Item SG1:** the renderer's
/// per-frame re-selection ([`StaticsRenderer::reselect_object_lights`]) holds
/// each slot's CURRENT model (a mover's pose included) and calls this.
pub fn object_part_lights_at(
    params: &SceneParams<'_>,
    cell: u32,
    m: Mat4,
    scale: [f32; 3],
    sphere: Option<([f32; 3], f32)>,
) -> Vec<BlockLight> {
    match sphere {
        Some((c, r)) => {
            let centre = m.transform_point3(glam::Vec3::from(c)).to_array();
            // A non-uniform scale has no single radius; retail's
            // `object_scale` is one scalar. Take the largest axis,
            // which can only widen the accept and never drop a light
            // retail would have taken.
            let sc = scale[0].max(scale[1]).max(scale[2]);
            lighting::select_object_lights(
                params.dynamic_lights,
                params.lights,
                cell,
                centre,
                sc * r,
            )
        }
        None => lighting::select_object_lights(
            params.dynamic_lights,
            params.lights,
            cell,
            m.w_axis.truncate().to_array(),
            0.0,
        ),
    }
}

/// **HH7 — a kept cell's props take the crossing's light list** (`world/objects.md`
/// §3.8.1: `flush_cells` refills `Render::world_lights` from every visible cell;
/// `render/lighting.md` §3.6.3: each object mesh selects from it). Every
/// [`LightMode::IndoorObject`] draw re-selects through [`object_part_lights`] on
/// the same inputs its expansion used — `block` is the part's cell, `cone` its
/// level mesh's drawing sphere — so the result is the expansion's under the new
/// list. Meshes, materials, places and the room's burn are untouched. Answers
/// how many draws' lists changed.
/// **Item HH12c — a PARKED building fragment takes the crossing frame's
/// lights.** The compose worker built the fragment at ITS eye; the static
/// list it was burned under equals the frame's (the caller compared, so the
/// vertex burn is the frame's bytes), but the DYNAMIC entries armed on every
/// item — the viewer light is one, at the eye — are the worker's. This
/// re-arms them from the frame's `params` exactly as the fresh build assigns
/// them: `object_part_lights` on the same inputs for an indoor object part
/// (HH7's [`relight_indoor_objects`], verbatim), and `select_envcell_lights`
/// for the cell's own room mesh (§3.6.5's arm in the build). Meshes,
/// materials, places and the burn are untouched, so the fragment is byte for
/// byte the fresh compose's. Answers how many items' lists changed.
/// **Item HH13 — re-BURN a kept building fragment under a new static-light
/// list, geometry untouched.** `render/lighting.md` §3.4 keys the burn on the
/// static-light COUNT (`0x80 | count`): a count change re-burns the vertex
/// colours of an indoor cell's own mesh; the mesh is the record's
/// (`world/objects.md` §3.8/§3.8.1) and is never rebuilt. So a fragment whose
/// blocks are still resident keeps its meshes, items and materials, and each
/// room mesh takes the new burn: `burn_static_lights` over the cell's own
/// vertices, written into the mesh data's diffuse — the same bytes
/// `build_scene` would produce, because a room mesh is keyed on its cell's
/// own DID and shared with no other cell. `mesh_of(cell)` answers the cell's
/// built mesh and frame; a cell it cannot answer leaves that mesh as it was
/// and is counted in the second number. Answers `(meshes re-burned, unknown)`.
pub fn reburn_fragment(
    scene: &mut StaticsScene,
    params: &SceneParams<'_>,
    mesh_of: impl Fn(u32) -> Option<(Arc<ac_world::mesh::TriMesh>, ac_dat::setup::Frame)>,
) -> (usize, usize) {
    let mut done: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut unknown = 0usize;
    let targets: Vec<(usize, u32)> = scene
        .opaque
        .iter()
        .chain(&scene.clip)
        .chain(&scene.alpha)
        .filter(|it| it.light_mode == LightMode::CellGeometry)
        .map(|it| (it.mesh, it.cell))
        .collect();
    for (mesh_index, cell) in targets {
        if !done.insert(mesh_index) {
            continue;
        }
        let Some((tri, frame)) = mesh_of(cell) else {
            unknown += 1;
            continue;
        };
        let vs: Vec<([f32; 3], [f32; 3])> =
            tri.vertices.iter().map(|v| (v.pos, v.normal)).collect();
        let burned = lighting::burn_static_lights(
            &vs,
            cell,
            &frame,
            params.lights,
            params.static_light_factor,
        );
        BURN_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(md) = scene.meshes.get_mut(mesh_index) else {
            unknown += 1;
            continue;
        };
        if md.vertices.len() != burned.len() {
            unknown += 1;
            continue;
        }
        for (v, &d) in md.vertices.iter_mut().zip(&burned) {
            v.diffuse = [(d >> 16) as u8, (d >> 8) as u8, d as u8, (d >> 24) as u8];
        }
        md.rekey();
    }
    (done.len() - unknown.min(done.len()), unknown)
}

pub fn relight_fragment(scene: &mut StaticsScene, params: &SceneParams<'_>) -> usize {
    let mut changed = relight_indoor_objects(scene, params);
    for item in scene
        .opaque
        .iter_mut()
        .chain(&mut scene.clip)
        .chain(&mut scene.alpha)
        .filter(|it| it.light_mode == LightMode::CellGeometry)
    {
        let lights = lighting::select_envcell_lights(params.dynamic_lights);
        if lights != item.lights {
            item.lights = lights;
            changed += 1;
        }
    }
    changed
}

pub fn relight_indoor_objects(scene: &mut StaticsScene, params: &SceneParams<'_>) -> usize {
    let mut changed = 0;
    for item in scene
        .opaque
        .iter_mut()
        .chain(&mut scene.clip)
        .chain(&mut scene.alpha)
        .filter(|it| it.light_mode == LightMode::IndoorObject && !it.shell)
    {
        let lights = object_part_lights(params, item.block, &item.frame, item.scale, item.cone);
        if lights != item.lights {
            item.lights = lights;
            changed += 1;
        }
    }
    changed
}

/// Append `add`'s meshes, materials and three draw lists onto `into`, keeping
/// each list's insertion order (§3.6 flushes in insertion order and never
/// sorts, so concatenation is the whole operation).
/// Stamp every draw of a scene with the indoor CELL it belongs to
/// (`world/portals.md` 5.6, roadmap B.7).
///
/// The scene builders take a flat instance list and do not know whose cell it
/// is; the caller that split the work per cell does. Applied BEFORE
/// [`merge_scene`], so one merged scene still carries the per-cell join
/// [`CellClip`] selects on.
pub fn tag_scene_cell(scene: &mut StaticsScene, cell: u32) {
    for it in scene
        .opaque
        .iter_mut()
        .chain(&mut scene.clip)
        .chain(&mut scene.alpha)
    {
        it.cell = cell;
    }
}

/// Mark one placed object's every draw as the PLAYER's (`portals.md` §5.6.2
/// (e): exempt from the frame stamp, drawn by every cell that holds it).
pub fn tag_scene_player(scene: &mut StaticsScene, object: usize) {
    for it in scene
        .opaque
        .iter_mut()
        .chain(&mut scene.clip)
        .chain(&mut scene.alpha)
        .filter(|it| it.object == object)
    {
        it.player = true;
    }
}

/// Register one placed object's every draw in `cells` as well as its own
/// (`collision.md` §3.8.1(h)). Applied BEFORE [`merge_scene`], like
/// [`tag_scene_cell`].
pub fn tag_object_cells(scene: &mut StaticsScene, object: usize, cells: &[u32]) {
    for it in scene
        .opaque
        .iter_mut()
        .chain(&mut scene.clip)
        .chain(&mut scene.alpha)
        .filter(|it| it.object == object)
    {
        it.cells = cells.to_vec();
    }
}

pub fn merge_scene(into: &mut StaticsScene, add: StaticsScene) {
    let (mo, ma, oo) = (into.meshes.len(), into.materials.len(), into.objects);
    into.meshes.extend(add.meshes);
    into.materials.extend(add.materials);
    into.objects += add.objects;
    let shift = |mut items: Vec<DrawItem>, dst: &mut Vec<DrawItem>| {
        for it in &mut items {
            it.mesh += mo;
            it.material += ma;
            it.object += oo;
        }
        // §3.6: the deferred lists cap at 3,000 entries each; overflow subsets
        // are silently not drawn, exactly as in a single build.
        for it in items {
            dst.push(it);
        }
    };
    shift(add.opaque, &mut into.opaque);
    let (clip_room, alpha_room) = (
        material::ALPHA_LIST_CAP.saturating_sub(into.clip.len()),
        material::ALPHA_LIST_CAP.saturating_sub(into.alpha.len()),
    );
    let mut clip = add.clip;
    clip.truncate(clip_room);
    let mut alpha = add.alpha;
    alpha.truncate(alpha_room);
    shift(clip, &mut into.clip);
    shift(alpha, &mut into.alpha);
}

/// Expand ONE instance whose parts carry appearance overrides — the doll and
/// the tunnel. A single-object [`build_dressed_objects_scene`] in the outdoor
/// regime; see it for how the override reaches `load`.
pub fn build_dressed_scene<E>(
    inst: &StaticInstance,
    parts: &[PartAppearance],
    params: &SceneParams<'_>,
    load: impl FnMut(DataId, &PartAppearance) -> Result<Material, E>,
) -> Result<StaticsScene, E> {
    build_dressed_objects_scene(&[(inst, parts)], params, LightMode::OutdoorObject, load)
}

/// Expand N instances whose parts carry appearance overrides (the clothing
/// path, `appearance::apply_obj_desc` → one [`PartAppearance`] per part —
/// clothing.md §3.7/§3.8): `load` completes each subset's surface FOR its
/// part's override (texture retargets + the shift palette), so a surface
/// shared by a plain part and a dressed part loads once per distinct
/// override — retail's copy-on-write surface clones, as a material-cache key.
/// Parts beyond an entry's `parts.len()` load plain.
///
/// **The cache group is keyed by the override's CONTENT, not by the part's
/// index**, and that is the difference between drawing one dressed NPC and
/// drawing a room full of them. §3.8 hands ONE modified palette to every part
/// of a part-array, so a per-part key would decode the same creature's body
/// texture once per part — sixteen loads where retail's `CopySurfaces` clone
/// gives one. Two parts whose override is the same object therefore share, and
/// two different creatures' palettes (different `Arc`s) do not, which is
/// exactly the copy-on-write boundary.
///
/// `mode` is the frame's regime, never the object's (`render/lighting.md`
/// §3.6.1): [`LightMode::IndoorObject`] inside a cell, [`LightMode::OutdoorObject`]
/// on the landscape.
pub fn build_dressed_objects_scene<E>(
    objects: &[(&StaticInstance, &[PartAppearance])],
    params: &SceneParams<'_>,
    mode: LightMode,
    mut load: impl FnMut(DataId, &PartAppearance) -> Result<Material, E>,
) -> Result<StaticsScene, E> {
    build_dressed_objects_scene_held(objects, params, mode, |did, _, _, app| {
        load(did, app).map(Arc::new)
    })
}

/// **Item PD1** — [`build_dressed_objects_scene`] with the surface handed back as the
/// part-array's own record: `load(did, object, part, override)` → the `Arc` the caller
/// keeps for that part (`dat/clothing.md` §3.8: the clone and its pixels belong to the
/// part-array and change only when `InitEnd` re-runs `SetTextureAndPalette`).
pub fn build_dressed_objects_scene_held<E>(
    objects: &[(&StaticInstance, &[PartAppearance])],
    params: &SceneParams<'_>,
    mode: LightMode,
    mut load: impl FnMut(DataId, usize, usize, &PartAppearance) -> Result<Arc<Material>, E>,
) -> Result<StaticsScene, E> {
    let plain = PartAppearance::default();
    let app = |i: usize, p: usize| {
        objects
            .get(i)
            .and_then(|(_, parts)| parts.get(p))
            .unwrap_or(&plain)
    };
    // Intern each distinct override to a group id. Group 0 is reserved for the
    // plain shared surface, so an undressed part of a dressed object still
    // shares with every other plain part in the scene.
    let mut ids: HashMap<(usize, Vec<(u32, u32)>), usize> = HashMap::new();
    let groups: Vec<Vec<usize>> = objects
        .iter()
        .enumerate()
        .map(|(i, (inst, _))| {
            (0..inst.parts.len())
                .map(|p| {
                    let a = app(i, p);
                    if a.texture_swaps.is_empty() && a.shift_palette.is_none() {
                        return 0;
                    }
                    let pal = a
                        .shift_palette
                        .as_ref()
                        .map_or(0usize, |sp| std::sync::Arc::as_ptr(sp) as usize);
                    let mut swaps: Vec<(u32, u32)> = a
                        .texture_swaps
                        .iter()
                        .map(|(&old, &new)| (old, new.raw()))
                        .collect();
                    swaps.sort_unstable();
                    let next = ids.len() + 1;
                    *ids.entry((pal, swaps)).or_insert(next)
                })
                .collect()
        })
        .collect();
    let insts: Vec<&StaticInstance> = objects.iter().map(|(inst, _)| *inst).collect();
    build_scene(
        &insts,
        params,
        mode,
        |did, i, p| load(did, i, p, app(i, p)),
        |i, p| groups[i][p],
    )
}

/// **Item HH13** — the burn's own census: how many room meshes were burned
/// and the ms in [`lighting::burn_static_lights`] (the vertex colours alone —
/// what a re-burn without a re-compose would cost). Counting only.
static BURN_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BURN_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `(burns, ms)` since the last call, and reset.
pub fn take_burn_census() -> (u64, f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let n = BURN_CALLS.swap(0, Relaxed);
    let t = BURN_NANOS.swap(0, Relaxed);
    (n, t as f64 / 1.0e6)
}

/// The shared expansion: `load(surface, part_index)` completes a material,
/// cached by `(surface, group(part_index))` — group 0 is the plain shared
/// surface, any other value a per-part override.
fn build_scene<E>(
    statics: &[&StaticInstance],
    params: &SceneParams<'_>,
    mode: LightMode,
    mut load: impl FnMut(DataId, usize, usize) -> Result<Arc<Material>, E>,
    group: impl Fn(usize, usize) -> usize,
) -> Result<StaticsScene, E> {
    let mut out = StaticsScene {
        objects: statics.len(),
        ..Default::default()
    };
    let mut mesh_ids: HashMap<(u32, u64), usize> = HashMap::new();
    let mut material_ids: HashMap<(u32, usize), usize> = HashMap::new();
    let mut listed: HashMap<(u8, u8), usize> = HashMap::new();
    for (inst_index, inst) in statics.iter().enumerate() {
        for (part_index, part) in inst.parts.iter().enumerate() {
            // **This path does NOT burn (lighting.md §3.4, A·R81).** The burn-in has
            // exactly one call site in the image — `RenderDeviceD3D::DrawEnvCell`, on
            // an indoor cell's own `constructed_mesh` — and a GfxObj's mesh reaches
            // `DrawMeshInternal`, which never burns it. The landscape never burns
            // either. So retail burns indoor cell geometry ONLY, and these are object
            // parts: every vertex takes §3.6.8's `copyVert` seed — opaque WHITE — and
            // the light reaches the surface through §3.6's hardware slots and the
            // shader's ambient + sun terms instead.
            //
            // This client burned every static mesh a block light reached until A·R81 —
            // a stated ASSUMPTION under what was then §5's open question. That question
            // is now half answered: the trigger is `DrawEnvCell`. **How a static GfxObj
            // takes its static light is still UNKNOWN** (§5: "the SetSurface path — a
            // different item"), so the wrong path is dropped rather than kept, and the
            // parts sit on the one the spec does allow until that item lands. The
            // visible cost is real and named in `client/BACKLOG.md`: a point light no
            // longer tints the crate beside it.
            //
            // `lighting::burn_static_lights` stays — the arithmetic is CONFIRMED and it
            // is what the `DrawEnvCell` path will call when EnvCell drawing lands.
            // **The mesh swap** (`world/envcell.md` §3.13.3, `world/objects.md`
            // §3.8): one set of subsets per LEVEL of the part's table — the
            // `gfxobj[]` slots `LoadGfxObjArray` filled, a DID-0 level skipped
            // (it draws nothing) — each keyed on its own record. A part with no
            // table is its one mesh at level 0.
            let levels: Vec<(u8, u32, DataId, &Arc<ac_world::mesh::TriMesh>)> = match &part.degrade
            {
                Some(t) if !part.lods.is_empty() => t
                    .levels
                    .iter()
                    .zip(&part.lods)
                    .enumerate()
                    .filter_map(|(i, (l, m))| m.as_ref().map(|m| (i as u8, l.mode, l.gfx, m)))
                    .collect(),
                Some(t) => vec![(0, t.levels[0].mode, part.gfx, &part.mesh)],
                None => vec![(0, 1, part.gfx, &part.mesh)],
            };
            for (level, deg_mode, gfx, mesh) in levels {
                let burned = match mode {
                    // §3.4: the burn-in's ONE call site is `DrawEnvCell`, on an
                    // indoor cell's own built mesh. `mesh_world` is the cell's
                    // Position — the same argument `SetStaticLightingVertexColors`
                    // is handed — and the factor is `static_light_factor` (1.3),
                    // NOT `ConstructMesh`'s 3.0, which is the DETAIL factor and
                    // selects a vertex format this client does not model.
                    // HH13c: the burn deferred to the cell's first draw —
                    // the placeholder is black (no burn), never drawn as such
                    // because the draw burns before it records.
                    LightMode::CellGeometry if params.defer_room_burn => {
                        vec![0u32; mesh.vertices.len()]
                    }
                    LightMode::CellGeometry => {
                        let t_burn = std::time::Instant::now();
                        let vs: Vec<([f32; 3], [f32; 3])> = part
                            .mesh
                            .vertices
                            .iter()
                            .map(|v| (v.pos, v.normal))
                            .collect();
                        let burned = lighting::burn_static_lights(
                            &vs,
                            part.cell,
                            &part.frame,
                            params.lights,
                            params.static_light_factor,
                        );
                        BURN_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        BURN_NANOS.fetch_add(
                            t_burn.elapsed().as_nanos() as u64,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        burned
                    }
                    // Every object part, indoors and out: not burned. §3.6.8's
                    // `copyVert` seed — opaque WHITE, so `C_A = C_D = (1,1,1)` and
                    // §3.6.7's multiply is literal.
                    LightMode::OutdoorObject | LightMode::IndoorObject => {
                        vec![lighting::UNBURNED_DIFFUSE; mesh.vertices.len()]
                    }
                };
                // §3.6.3, per MESH and only indoors: the object's bounding sphere in
                // world space is what §3.6.4 tests against. §3.6.2 builds it as
                // `object_scale · sphere.center` through the part's placement and
                // `object_scale · sphere.radius`; a part with no drawing sphere on
                // disk tests its part ORIGIN at radius 0, which is what
                // `object_part_lights`' `None` arm does. (This comment used to say
                // such a part "arms no lights"; the body never did that, and §3.6.2
                // requires the two values for every drawn object either way —
                // "a client that skips the view-cone check must still produce
                // these two values". Corrected by HL1b, which measured 698 of 698
                // parts carrying a sphere anyway.)
                let lights = match mode {
                    LightMode::IndoorObject => object_part_lights(
                        params,
                        part.cell,
                        &part.frame,
                        part.scale,
                        mesh.drawing_sphere,
                    ),
                    // §3.6.5: the cell pass's own fill is
                    // `minimize_envcell_lighting`, and it arms every DYNAMIC
                    // light with no test — the statics are already in the
                    // vertices above. §3.11 step 3 is its call site.
                    LightMode::CellGeometry => {
                        lighting::select_envcell_lights(params.dynamic_lights)
                    }
                    LightMode::OutdoorObject => Vec::new(),
                };
                let key = (gfx.raw(), burn_key(&burned));
                let mesh_id = *mesh_ids.entry(key).or_insert_with(|| {
                    out.meshes.push(MeshData::new(
                        gfx,
                        // The LEVEL's own vertices: each `gfxobj[]` slot is its
                        // own GfxObj (`world/objects.md` §3.8, `world/envcell.md`
                        // §3.13.3 — the level switch is a pointer change), so its
                        // indices address its vertices and no other level's. (WL7:
                        // level 1's indices over level 0's vertices drew the
                        // Holtburg Expansion as a twisted heap past its switch.)
                        mesh.vertices
                            .iter()
                            .zip(&burned)
                            .map(|(v, &d)| StaticVertex {
                                pos: v.pos,
                                normal: v.normal,
                                uv: v.uv,
                                diffuse: [
                                    (d >> 16) as u8,
                                    (d >> 8) as u8,
                                    d as u8,
                                    (d >> 24) as u8,
                                ],
                            })
                            .collect(),
                        mesh.indices.clone(),
                    ));
                    // Item MM6: the record the device pair is kept for (S11.1 D1).
                    if let Some(m) = out.meshes.last_mut() {
                        m.record = MeshRecord::of(mesh);
                    }
                    out.meshes.len() - 1
                });
                let model = convert::model_to_world_ac(&part.frame, part.scale);
                let rot = convert::model_rotation(&part.frame);
                // §3.13: the part's own LOD table, carried to the draw with the
                // point the viewer distance is measured to. Shared by every subset
                // of the part, exactly as `deg_level` is a property of the PART in
                // `CPhysicsPart` and not of a surface.
                let degrade = part.degrade.as_ref().map(|t| PartDegrade {
                    table: t.clone(),
                    scale_z: part.scale[2],
                });
                for s in &mesh.subsets {
                    // §3.5: the subset's surface index selects from the part's
                    // surface array; a dressed part's override rides in through
                    // `load` (the clothing path, `appearance`), keyed per group.
                    let surface = mesh.surfaces[s.surface as usize];
                    let mat_id =
                        match material_ids.entry((surface.raw(), group(inst_index, part_index))) {
                            std::collections::hash_map::Entry::Occupied(e) => *e.get(),
                            std::collections::hash_map::Entry::Vacant(e) => {
                                out.materials.push(load(surface, inst_index, part_index)?);
                                *e.insert(out.materials.len() - 1)
                            }
                        };
                    // **`world/envcell.md` §3.11.1 (A·R116): a cell never draws a
                    // SOLID-COLOUR surface, and neither does a building shell.**
                    // `D3DPolyRender::DrawMesh` walks one subset per surface and
                    // skips a subset whose surface carries no image
                    // (`BASE1_IMAGE 0x2 | BASE1_CLIPMAP 0x4` both clear) when its
                    // fourth argument is true — which `DrawEnvCell` passes for
                    // every cell — or `ObjBuildingOrBuildingPart` is set, which
                    // `DrawBuilding` raises for the SHELL pass only (the portal
                    // pass runs with it down, `portals.md` §4.3 (i)). It is a
                    // SURFACE test on the type word's image bits — never the
                    // colour, never the alpha — and it is what keeps a cell's
                    // portal polygons (their own solid surface, §3.7 field 7) out
                    // of its doorways: nothing upstream removes them from the mesh.
                    // An ordinary object's solid parts draw normally (the other
                    // call site passes false).
                    let has_image =
                        out.materials[mat_id].type_bits & material::TYPE_IMAGE_BITS != 0;
                    let filtered = mode == LightMode::CellGeometry
                        || inst.placement.kind == ac_world::block::StaticKind::Building;
                    if filtered && !has_image {
                        continue;
                    }
                    let mask = out.materials[mat_id].subset_mask(s.stippled);
                    // `material.md` §3.7(j): `DrawMesh`'s deferral gate has a third
                    // term, `curr_detail_surface != NULL` — inside a detail window a
                    // subset draws INLINE, alpha-tested, in mesh order. `DrawEnvCell`
                    // holds the environment window open around the whole room mesh,
                    // so a room subset is decided here. A shell's window is decided
                    // per FRAME (its portal pass may close it), so a shell subset
                    // §3.6 would defer keeps its deferred draw ([`Window::Closed`])
                    // and gains an inline twin ([`Window::Open`]).
                    let room_window = mode == LightMode::CellGeometry && params.environment_window;
                    let route = material::draw_route(
                        mask,
                        params.alpha_delay_mask,
                        params.multipass_alpha,
                        room_window || params.sky_pass,
                    );
                    // §3.6 item 1's inline draw always happens, so an
                    // `InlineAndClip` shell needs no `Window::Open` twin — only
                    // its clip-list second pass is the window's.
                    let shell_split = inst.placement.kind == ac_world::block::StaticKind::Building
                        && params.building_window
                        && route != DrawRoute::Inline
                        && route != DrawRoute::InlineAndClip;
                    // The object pass's sphere: an object mesh (never a room, never
                    // the building shell — `DrawBuilding` is not `DrawObjCell`).
                    let cone = if mode == LightMode::CellGeometry
                        || inst.placement.kind == ac_world::block::StaticKind::Building
                    {
                        None
                    } else {
                        mesh.drawing_sphere
                    };
                    let item = DrawItem {
                        mesh: mesh_id,
                        // Untagged: the builder does not know which cell it is
                        // expanding. `tag_scene_cell` stamps it, per cell, at the
                        // one place that does (`acre::scene`).
                        cell: 0,
                        block: part.cell,
                        part: part_index,
                        object: inst_index,
                        indices: s.face_start * 3..(s.face_start + s.face_count) * 3,
                        model,
                        rot,
                        material: mat_id,
                        cone,
                        shell_sphere: if inst.placement.kind
                            == ac_world::block::StaticKind::Building
                        {
                            mesh.drawing_sphere
                        } else {
                            None
                        },
                        sort_center: part.sort_center,
                        object_origin: inst.placement.frame.origin,
                        player: false,
                        cells: Vec::new(),
                        // The draw files a static under its LIVE shadows only: a
                        // registration entry the lookup refused (a block not resident
                        // or not at full detail) is NULL and holds nothing (`cells.md`
                        // §3.10(i)).
                        land_cells: inst.shadows.iter().flatten().copied().collect(),
                        shell: inst.placement.kind == ac_world::block::StaticKind::Building,
                        window: if shell_split {
                            Window::Closed
                        } else {
                            Window::Always
                        },
                        stippled: s.stippled,
                        // **Item TP2d** — `render/material.md` §3.6 item 2 as
                        // corrected (A·R216): on the ordinary deferral route
                        // EVERY entry, clipmap included, is appended with
                        // `overrideClipmapSetting = FALSE` (`DrawMesh` pushes a
                        // literal 0), and `FlushAlphaList` draws each through
                        // §3.4 with `forceAlpha = overrideClipmapSetting`. So a
                        // clip-list clipmap runs §3.4's CLIPMAP arm — alpha
                        // test ON at ref 100, and by the write law
                        // `zwrite = alphaTest || !blend`, **depth write ON**.
                        // A deferred clipmap is opaque-with-holes drawn late,
                        // not a blended card.
                        //
                        // Until TP2d this read `route == DrawRoute::ClipList`,
                        // which took §3.4's `forceAlpha` row instead: blended,
                        // no alpha test, no depth write. `particles.md` §3.8.2
                        // is the worked case — the banner then wrote no depth
                        // and the portal's motes drew over the board.
                        //
                        // `true` belongs to the `Render.MultiPassAlpha` SECOND
                        // pass alone, which draws after the same subset's
                        // inline depth-written first pass (§3.6 item 1).
                        force_alpha: PRE_TP2D_CLIP_FORCE_ALPHA
                            .load(std::sync::atomic::Ordering::Relaxed)
                            && route == DrawRoute::ClipList,
                        lights: lights.clone(),
                        light_mode: mode,
                        degrade: degrade.clone(),
                        level,
                        mode: deg_mode,
                        frame: part.frame,
                        scale: part.scale,
                        pick: None,
                    };
                    let open = shell_split.then(|| DrawItem {
                        force_alpha: false,
                        window: Window::Open,
                        ..item.clone()
                    });
                    // **Item LG4 (U62)** — §3.6 item 1: with `Render.MultiPassAlpha`
                    // on, a clipmap subset is appended to the clip list with
                    // `overrideClipmapSetting = true` and FALLS THROUGH into the
                    // inline draw. The inline half is `item` as built (§3.4's
                    // clipmap arm: alpha test, depth write); the clip-list half
                    // is the same subset with `forceAlpha` (SRCALPHA/INVSRCALPHA,
                    // no alpha test, no depth write, `Less`), which fails at its
                    // own first pass's depth and paints only the cut fringe. A
                    // shell under the building window keeps the second pass for
                    // the frames that window is closed.
                    if route == DrawRoute::InlineAndClip {
                        let second = DrawItem {
                            force_alpha: true,
                            window: if inst.placement.kind == ac_world::block::StaticKind::Building
                                && params.building_window
                            {
                                Window::Closed
                            } else {
                                Window::Always
                            },
                            ..item.clone()
                        };
                        out.opaque.push(item);
                        let n = listed.entry((1, level)).or_insert(0);
                        if *n < material::ALPHA_LIST_CAP {
                            out.clip.push(second);
                            *n += 1;
                        }
                        continue;
                    }
                    let list = match route {
                        DrawRoute::Inline => &mut out.opaque,
                        DrawRoute::ClipList => &mut out.clip,
                        DrawRoute::AlphaList => &mut out.alpha,
                        DrawRoute::InlineAndClip => unreachable!("taken above"),
                    };
                    // §3.6's cap, counted per level: a part's other levels never
                    // crowd out the level-0 subsets this build has always kept.
                    let lid = match route {
                        DrawRoute::Inline => 0u8,
                        DrawRoute::ClipList | DrawRoute::InlineAndClip => 1,
                        DrawRoute::AlphaList => 2,
                    };
                    let n = listed.entry((lid, level)).or_insert(0);
                    if route == DrawRoute::Inline || *n < material::ALPHA_LIST_CAP {
                        list.push(item);
                        *n += 1;
                    }
                    if let Some(o) = open {
                        out.opaque.push(o);
                    }
                }
            }
        }
    }
    Ok(out)
}

// ---- GPU upload and draw --------------------------------------------------

/// One slot's words as the CPU keeps them (item MM6: the PART's state — `CPhysicsPart`'s
/// material, lights and draw terms; nothing of it is on the device). A draw copies it into
/// its [`FrameItem`].
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ItemUniform {
    model: [f32; 16],
    rot: [f32; 16],
    /// Solid colour (`color_value`'s bytes / 255, as stored — item SRGB1) for solid
    /// materials, white for textured — the shader multiplies it into the sampled base.
    color: [f32; 4],
    /// [alpha_test_ref (0..1, −1 = off), draw_alpha (0..1), luminosity,
    /// diffuse scalar].
    params: [f32; 4],
    /// §3.6.3's eight hardware slots: `xyz` = the light's WORLD origin, `w` =
    /// `LIGHTINFO.falloff · rangeAdjust` — the D3D `Range`, which §3.6.7 pins at
    /// **1.5×** the authored falloff while the *selection* test uses 1.0×. The
    /// two are deliberately different numbers.
    ///
    /// An unused slot is all-zero: `w == 0` is the shader's "no light here",
    /// and it is not a special case — a zero Range rejects every distance
    /// exactly as the hardware cut-off does.
    light_pos: [[f32; 4]; 8],
    /// `L.Diffuse = LIGHTINFO.color · LIGHTINFO.intensity` (§3.6.7); the light's
    /// own Ambient and Specular are zero and `SetFFSpecularEnable(false)` is in
    /// the baseline, so there is no specular term anywhere in the world draw.
    light_color: [[f32; 4]; 8],
    /// `.z`/`.w` — `render/lighting.md` §3.6.10: 1.0 while the PART holds a private
    /// `CMaterial` from `CPhysicsPart::SetLighting`, and that material's `Diffuse.rgb`
    /// ([`StaticsRenderer::set_part_material`]); `0, 0` otherwise.
    ///
    /// `.x`/`.y`: `[burned, additive]` — `.x` is 1.0 when this subset's mesh is an indoor cell's
    /// own room mesh, whose vertex diffuse is §3.4's BURNED static lighting;
    /// 0.0 when it is an object mesh, whose vertex diffuse is §3.6.8's
    /// `copyVert` seed and is therefore `C_A = C_D`.
    ///
    /// The flag exists because one shader serves both regimes and the bytes
    /// look identical. See `shader_statics.wgsl` for what each arm computes:
    /// §3.6.7's `C_A = C_D = FromVertex` on the object arm, §3.4.4's flat white
    /// material with the burn in EMISSIVE on the burned one.
    mode: [f32; 4],
    /// `.x` = the index of this item's landblock in the renderer's block
    /// table — the block whose delta to the viewer's the shader adds to
    /// `model`'s block-local translation (`camera.md` §3.13.2's `off`,
    /// formed delta-then-add, per vertex, per frame). Padded to 16 bytes.
    block: [u32; 4],
    /// The same, per light slot: `light_pos` is block-local to the light's
    /// own landblock (`Render::insert_light` is the render path's other
    /// `get_block_offset` caller, §3.13.6).
    light_block: [[u32; 4]; 2],
    /// `render/sky.md` §3.6.1/§3.6.2: `x` = 1.0 while the part holds a private
    /// `CMaterial` (both colour sources `FromMaterial`), `y` = its `Diffuse.rgb` (its
    /// `Ambient.rgb` stays `(1, 1, 1)`, A·R166) — rewritten every frame on a sky-pass
    /// renderer only ([`StaticsRenderer::set_sky_object`]); `[0, 1, …]` everywhere else
    /// (`FromVertex`). `zw` = stage 0's texture translation `m_vUVDelta` (`D3DTS_TEXTURE0`,
    /// `COUNT3`): 0 in the slot's words; the DRAW writes a registered GfxObj's into its
    /// per-draw terms, on every renderer (item TEXV1).
    sky: [f32; 4],
}

const ITEM_SIZE: u64 = std::mem::size_of::<ItemUniform>() as u64;

/// One slot's span in the CPU mirror (`item_bytes`).
const ITEM_STRIDE: u64 = ITEM_SIZE;

/// **Item RR3 — the slots' CPU words and, per slot, its draw's resolved word**
/// (`render/pipeline.md` §3.10.9.1 CLIENT (1)–(3)): the bytes are [`ItemUniform`]s at
/// [`ITEM_STRIDE`]; beside each slot one word says what a draw of it reads — its block-table
/// row, whether its terms differ from its material's (an overridden part, CLIENT (3)), whether
/// it holds a light (CLIENT (4)). The word is resolved from the bytes at the slot's first draw
/// after they change and is cleared by every write: the bytes have no other writer (no
/// `DerefMut`), so a stale word cannot be read. A default unlit draw then reads its matrix
/// and this word only — retail's pointer compare on a part's `CMaterial` (§3.10.9.1 (b)
/// item 1), never the slot's whole words. [DERIVED — platform] a CPU-side record of the
/// part's state, kept beside the state it is derived from; nothing on the device.
struct SlotBytes {
    bytes: Vec<u8>,
    /// Per slot: 0 = not resolved since its bytes last changed, else [`SLOT_RESOLVED`] |
    /// [`SLOT_OVER`] | [`SLOT_LIT`] | the block row.
    word: Vec<std::sync::atomic::AtomicU32>,
}

const SLOT_RESOLVED: u32 = 1 << 31;
const SLOT_OVER: u32 = 1 << 30;
const SLOT_LIT: u32 = 1 << 29;
const SLOT_BLOCK: u32 = SLOT_LIT - 1;

/// A slot's `light_pos`, `light_color` and `light_block` ([`ItemUniform`]).
type SlotLights = ([[f32; 4]; 8], [[f32; 4]; 8], [[u32; 4]; 2]);

impl std::ops::Deref for SlotBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl SlotBytes {
    fn new(bytes: Vec<u8>) -> SlotBytes {
        let mut s = SlotBytes {
            bytes,
            word: Vec::new(),
        };
        s.fit();
        s
    }

    /// One word per slot the bytes hold, every one unresolved.
    fn fit(&mut self) {
        let n = self.bytes.len().div_ceil(ITEM_STRIDE as usize);
        self.word.clear();
        self.word
            .resize_with(n, || std::sync::atomic::AtomicU32::new(0));
    }

    /// The slots `at..at + len` touches lose their resolved word.
    fn touch(&mut self, at: usize, len: usize) {
        let s = ITEM_STRIDE as usize;
        let end = (at + len.max(1)).div_ceil(s).min(self.word.len());
        for w in &mut self.word[at / s..end] {
            *w.get_mut() = 0;
        }
    }

    /// Write `src` at byte `at`.
    fn write(&mut self, at: usize, src: &[u8]) {
        self.bytes[at..at + src.len()].copy_from_slice(src);
        self.touch(at, src.len());
    }

    fn resize(&mut self, len: usize) {
        self.bytes.resize(len, 0);
        let n = len.div_ceil(ITEM_STRIDE as usize);
        self.word
            .resize_with(n, || std::sync::atomic::AtomicU32::new(0));
    }

    fn truncate(&mut self, len: usize) {
        self.bytes.truncate(len);
        self.word.truncate(len.div_ceil(ITEM_STRIDE as usize));
    }

    fn copy_within(&mut self, src: Range<usize>, dst: usize) {
        let len = src.len();
        self.bytes.copy_within(src, dst);
        self.touch(dst, len);
    }

    /// `slot`'s resolved word (0 = not resolved).
    fn word(&self, slot: usize) -> u32 {
        self.word
            .get(slot)
            .map_or(0, |w| w.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn set_word(&self, slot: usize, w: u32) {
        if let Some(c) = self.word.get(slot) {
            c.store(w, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The `T` at byte `at` of `slot`'s words.
    fn read<T: bytemuck::Pod>(&self, slot: usize, at: usize) -> T {
        let p = slot * ITEM_STRIDE as usize + at;
        bytemuck::pod_read_unaligned(&self.bytes[p..p + std::mem::size_of::<T>()])
    }

    /// Item RR3: `slot`'s surface terms ([`DrawTerms`]), read field by field — an overridden
    /// draw's or a resolve's read, never every draw's.
    fn terms(&self, slot: usize) -> DrawTerms {
        DrawTerms {
            color: self.read(slot, std::mem::offset_of!(ItemUniform, color)),
            params: self.read(slot, std::mem::offset_of!(ItemUniform, params)),
            mode: self.read(slot, std::mem::offset_of!(ItemUniform, mode)),
            sky: self.read(slot, std::mem::offset_of!(ItemUniform, sky)),
        }
    }

    /// Item RR3: `slot`'s eight light words (`light_pos`, `light_color`, `light_block`) — a lit
    /// draw's read.
    fn lights(&self, slot: usize) -> SlotLights {
        (
            self.read(slot, std::mem::offset_of!(ItemUniform, light_pos)),
            self.read(slot, std::mem::offset_of!(ItemUniform, light_color)),
            self.read(slot, std::mem::offset_of!(ItemUniform, light_block)),
        )
    }
}

impl ItemUniform {
    /// Item DW1: the slot's surface terms ([`DrawTerms`]).
    fn terms(&self) -> DrawTerms {
        DrawTerms {
            color: self.color,
            params: self.params,
            mode: self.mode,
            sky: self.sky,
        }
    }
}

/// **Item DW1 — one DRAW's device word** (`render/pipeline.md` §3.10.9.1 CLIENT (1), A·R452),
/// layout mirrored by `shader_statics.wgsl`'s `Item`: the part's 64-byte world matrix
/// (column-major), composed at the draw with the item's block delta folded into its translation
/// (`camera.md` §3.13.2's `off` — the sum the shader formed, formed here) — retail's
/// `SetTransform(D3DTS_WORLD)`; the normals' rotation is derived from it in the shader.
/// [DERIVED — platform] The matrix is affine, so its fourth row is the constant `(0, 0, 0, 1)`
/// and the shader never reads it: those four words carry the two indices (CLIENT (3)'s "index
/// into a per-override table", (4)'s "slot indices"), each ≤ its chunk's entry count — `w` of
/// column 0 the draw's terms in this frame's override table (0 = NULL, the material's own), `w`
/// of column 1 its light set (0 = none); `w` of columns 2 and 3 zero. 64 bytes. Written into
/// THIS frame's [`FrameItems`]; nothing outlives the frame.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameItem {
    cols: [[u32; 4]; 4],
}

/// **Item DOOR2 — the light regime of the PASS a draw is recorded in** (`render/lighting.md`
/// §3.6.1: *"which one an object is in is a property of the **pass**, not of the object"*).
/// `DrawMeshInternal` runs `minimize_object_lighting` iff `useSunlight == 0`, and
/// `PView::DrawCells` sets that flag per pass: `useSunlightSet(1)` around `LScape::draw` (the
/// land cells' `DrawObjCell`, `DrawBuilding`'s shell), `useSunlightSet(0)` for the cell pass
/// (`DrawObjCellForDummies`, in a building's `DrawCells(1)` and in `DrawInside` alike —
/// §3.4.5(c)). So one door is sun-lit when a land cell draws it and point-lit, no sun, when
/// its doorway cell does, whichever cell its objcell names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassLight {
    /// Not one of §3.6.1's two passes — a cell's own room mesh (§3.4, its own regime), the
    /// sky, a `CreatureMode` scene's draws and flush, a tool's batched draw: the slot's own
    /// light, as built.
    Slot,
    /// `LScape::draw` (`useSunlight == 1`): the sun in slot 0 plus `D3DRS_AMBIENT`, NO
    /// per-mesh selection — a point light beside the part contributes nothing. **Item
    /// DOOR5:** also every world `FlushAlphaList` entry (`material.md` §3.6, A·R494).
    Land,
    /// The cell pass (`useSunlight == 0`): `minimize_object_lighting` per mesh — up to
    /// eight point / dynamic lights (§3.6.3) — plus `D3DRS_AMBIENT`, no sun.
    Cell,
}

impl PassLight {
    /// The draw word's pass index, read by `shader_statics.wgsl` (`refs.z`).
    fn word(self) -> u32 {
        match self {
            PassLight::Slot => 0,
            PassLight::Land => 1,
            PassLight::Cell => 2,
        }
    }
}

impl FrameItem {
    /// The word of `m` (affine; its fourth row dropped) naming `terms`, `set` and (item
    /// DOOR2) the draw's [`PassLight`].
    fn new(m: [f32; 16], terms: u32, set: u32, light: PassLight) -> FrameItem {
        let col = |c: usize, w: u32| {
            [
                m[4 * c].to_bits(),
                m[4 * c + 1].to_bits(),
                m[4 * c + 2].to_bits(),
                w,
            ]
        };
        FrameItem {
            cols: [col(0, terms), col(1, set), col(2, light.word()), col(3, 0)],
        }
    }
}

// Item DW1: retail's 64 bytes per draw (`render/pipeline.md` §3.10.9.1 CLIENT (1)).
const _: () = assert!(std::mem::size_of::<FrameItem>() == 64);

/// Item DW1: the byte offset of the word's light-set index (`w` of column 1).
const FRAME_ITEM_SET_AT: u64 = 16 + 12;

const FRAME_ITEM_SIZE: u64 = std::mem::size_of::<FrameItem>() as u64;

/// **Item DW1 — a surface's terms** (`render/pipeline.md` §3.10.9.1 CLIENT (2) / (3)), layout
/// mirrored by `shader_statics.wgsl`'s `Terms`: [`ItemUniform`]'s `color`, `params`, `mode`, `sky`.
/// A material's own live in its bind group ([`MatBind`]), written when the group is made; a
/// part whose terms differ from its material's — a private `CMaterial`, a translucency, a
/// particle's draw terms, a sky object's per-frame words — carries them in this frame's
/// override table, its draw word naming the entry.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct DrawTerms {
    color: [f32; 4],
    params: [f32; 4],
    mode: [f32; 4],
    sky: [f32; 4],
}

const DRAW_TERMS_SIZE: u64 = std::mem::size_of::<DrawTerms>() as u64;

/// **Item DW1 — one draw's ≤ 8 indoor lights as a SET** (`render/pipeline.md` §3.10.9.1 CLIENT
/// (4); `render/lighting.md` §3.6.3), layout mirrored by `shader_statics.wgsl`'s `LightSet`:
/// [`ItemUniform`]'s `light_pos` (each origin with its block's delta added, delta first) and
/// `light_color`. One entry per distinct selection in a frame chunk, shared by every draw that
/// names it; an outdoor draw (every slot empty) names none.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct LightSet {
    pos: [[f32; 4]; 8],
    color: [[f32; 4]; 8],
}

const LIGHT_SET_SIZE: u64 = std::mem::size_of::<LightSet>() as u64;

/// **Item MM6** — the first per-frame chunk's entries; each further chunk holds as many as
/// the frame's chunks before it ([`FrameItems`]).
const FRAME_CHUNK_MIN: u32 = 64;

/// **Item DW2** — a chunk's head: one 16-byte row naming where its two tables start (the
/// override table, then the light sets), in 16-byte rows (`shader_statics.wgsl`'s `frame`).
const FRAME_HEAD_SIZE: u64 = 16;

/// Item DW2: a chunk's device bytes per entry — its word, its override-table row and its
/// light-set row.
const FRAME_ENTRY_SIZE: u64 = FRAME_ITEM_SIZE + DRAW_TERMS_SIZE + LIGHT_SET_SIZE;

/// One chunk of a frame's per-draw words: the words, and item DW1's two side tables — the
/// override terms and the light sets its entries name — `cap` entries each. **Item DW2:** the
/// three are regions of ONE storage buffer behind ONE binding — the head
/// ([`FRAME_HEAD_SIZE`]), the words, the override table at `terms_at`, the light sets at
/// `sets_at` — sized to `cap` and dropped with the chunk. Each table holds at most one entry per
/// word (an entry interns at most one of each), so `cap` bounds both.
struct FrameChunk {
    buf: wgpu::Buffer,
    bind: wgpu::BindGroup,
    cap: u32,
    /// Item DW2: the byte offsets of the override table and the light-set table in `buf`.
    terms_at: u64,
    sets_at: u64,
    /// This frame's override terms in the chunk, by first use; `terms_ids` interns by content.
    terms: Vec<DrawTerms>,
    terms_ids: HashMap<[u32; 16], u32>,
    terms_landed: usize,
    /// This frame's light sets in the chunk; `set_ids` interns by content, `set_users` counts
    /// the entries naming each, `sets_dirty` the reused ones to rewrite.
    sets: Vec<LightSet>,
    set_ids: HashMap<[u32; 64], u32>,
    set_users: Vec<u32>,
    sets_landed: usize,
    sets_dirty: Vec<u32>,
    /// A lit entry's set (its word's set index), for the post-record patch.
    entry_set: HashMap<u32, u32>,
}

impl FrameChunk {
    /// Item DW1: the override-table entry of `t` (interned).
    fn intern_terms(&mut self, t: DrawTerms) -> u32 {
        let key: [u32; 16] = bytemuck::cast(t);
        if let Some(&i) = self.terms_ids.get(&key) {
            return i;
        }
        let i = self.terms.len() as u32;
        self.terms.push(t);
        self.terms_ids.insert(key, i);
        i
    }

    /// Item DW1: a light-set entry for one more word naming `l` — the one already holding it,
    /// else a new one, else (the table full) one no word names any more. One of the last two
    /// always exists: the words naming sets are fewer than `cap` while one is being placed.
    fn place_set(&mut self, l: LightSet) -> u32 {
        let key: [u32; 64] = bytemuck::cast(l);
        if let Some(&i) = self.set_ids.get(&key) {
            self.set_users[i as usize] += 1;
            return i;
        }
        let i = if (self.sets.len() as u32) < self.cap {
            self.sets.push(l);
            self.set_users.push(0);
            (self.sets.len() - 1) as u32
        } else {
            let i = self
                .set_users
                .iter()
                .position(|&u| u == 0)
                .expect("a set no word names (the count argument)") as u32;
            let old: [u32; 64] = bytemuck::cast(self.sets[i as usize]);
            self.set_ids.remove(&old);
            self.sets[i as usize] = l;
            if (i as usize) < self.sets_landed {
                self.sets_dirty.push(i);
            }
            i
        };
        self.set_users[i as usize] = 1;
        self.set_ids.insert(key, i);
        i
    }
}

/// **Item MM6 — the per-draw transform upload** (`world/memory.md` S11.1 CLIENT: *"a per-frame
/// upload for them is bounded by that frame's draw count, not by any past frame"*; §3.6 X7 /
/// X8). [DERIVED — platform: wgpu has no `SetTransform`; each draw's words are one entry of a
/// storage array its instance index reads.] The entries live in chunks made during THIS
/// frame's recording: the first holds [`FRAME_CHUNK_MIN`], each next one as many as all before
/// it, so the frame's device bytes are at most twice its draws (plus the first chunk); the
/// chunks are dropped when the frame ends ([`StaticsRenderer::end_frame`]) and the next frame
/// starts with none.
#[derive(Default)]
struct FrameItems {
    chunks: Vec<FrameChunk>,
    /// Entries used in the last chunk.
    used: u32,
    /// Bumped at each frame end: names this frame's chunks to the pass-resume ledger.
    gen: u32,
    /// The lit indoor-object slots' entries this frame (`(chunk, entry)`), for the
    /// selection that runs after recording ([`StaticsRenderer::reselect_object_lights`]).
    lit: HashMap<usize, Vec<(usize, u32)>>,
    /// **Item RR1** — the entries a record call stages before they land, one list reused
    /// by every call (emptied at each landing).
    staged: Vec<FrameItem>,
    /// **Item UIFRAME1** — the last frame's chunks, emptied and kept by
    /// [`StaticsRenderer::end_frame_reusing`] (the doll, `ui/widgets.md` §4.7.3): the next frame
    /// takes them back in order, buffer and bind group as they stand, before it makes one.
    spare: Vec<FrameChunk>,
}

/// **Item RR3 — one recording call's state** ([`StaticsRenderer::record_draw`]): the binds it
/// has set and the entries it has staged. Item PF3: group 0 once per call — every pipeline
/// here is built on the family's one layout (`Family::pipeline`), and bind groups persist
/// across `set_pipeline` for compatible layouts. [DERIVED — platform] Item DE2: the items are
/// one storage array bound with group 1 (each draw's item is its instance index, not a bound
/// span). **Item RR2** (`render/pipeline.md` §3.10.9.1 (e)): every set goes through the pass's
/// ONE shadow (`crate::passbinds`), shared by every renderer recording into a `record_world`
/// pass, so a set is skipped when the pass already holds it; these locals only spare the
/// lookups, and are forgotten ([`Self::forget_binds`]) when another renderer has recorded in
/// between. **Item MM6:** the array is THIS frame's per-draw words ([`FrameItems`]): each draw
/// appends its own entry — its transform made at draw time (`render/pipeline.md` §3.10.9 (f)
/// 6) — and names it by its instance index.
struct Recording {
    pipeline: usize,
    bound: usize,
    mat: usize,
    globals: bool,
    items: u64,
    staged: Vec<FrameItem>,
    staged_at: (usize, u32),
}

impl Recording {
    /// A call's state, staging into the frame's one list (item RR1: reused, never made).
    fn open(frame: &mut FrameItems) -> Recording {
        Recording {
            pipeline: usize::MAX,
            bound: usize::MAX,
            mat: usize::MAX,
            globals: false,
            items: u64::MAX,
            staged: std::mem::take(&mut frame.staged),
            staged_at: (0, 0),
        }
    }

    /// Another renderer set binds since this one's last draw: the next draw asks the pass's
    /// shadow for each again (the shadow still skips what it holds).
    fn forget_binds(&mut self) {
        self.pipeline = usize::MAX;
        self.bound = usize::MAX;
        self.mat = usize::MAX;
        self.globals = false;
        self.items = u64::MAX;
    }
}

/// Pack up to eight selected lights into a fixed slot array, zero-filling the
/// rest. `add_active_light` silently drops anything past the eighth
/// (`render/lighting.md` §3.6.5) and the selector never offers more, so the
/// truncation here is the same one and not a second cap.
fn slots(lights: &[BlockLight], f: impl Fn(&BlockLight) -> [f32; 4]) -> [[f32; 4]; 8] {
    let mut out = [[0.0f32; 4]; 8];
    for (dst, l) in out.iter_mut().zip(lights) {
        *dst = f(l);
    }
    out
}

/// One cell room slot's cell and its eight `light_pos` / `light_color` words
/// ([`StaticsRenderer::room_light_words`], item TP1e's gate read-back).
pub type RoomLightWords = (u32, [[f32; 4]; 8], [[f32; 4]; 8]);

/// §3.6.7's words for up to eight selected lights: the WORLD origin with
/// `LIGHTINFO.falloff · rangeAdjust` as the D3D `Range`, and `color ·
/// intensity` — the one body an item upload and a relight (HH7) both write.
///
/// **§3.4.1 (A·R193): this path carries NO cap.** `config_hardware_light` writes
/// `Diffuse = c · intensity` raw, and the only limit is the device's own
/// `saturate()` at the end of the fixed-function equation — "the burn's cap and
/// the device path's absence of one are a deliberate asymmetry, and it is why
/// §3.4 and §3.6 must not share an implementation". `pub` so the gate can assert
/// that asymmetry against the one body production writes, not a copy of it.
pub fn light_slots(lights: &[BlockLight]) -> ([[f32; 4]; 8], [[f32; 4]; 8]) {
    (
        slots(lights, |l| {
            let o = l.frame.origin;
            [o[0], o[1], o[2], l.falloff * lighting::RANGE_ADJUST_DEFAULT]
        }),
        slots(lights, |l| {
            [
                l.color[0] * l.intensity,
                l.color[1] * l.intensity,
                l.color[2] * l.intensity,
                0.0,
            ]
        }),
    )
}

/// The pass's sun and ambient (`render/lighting.md` §3.6.1/§3.6.7). The world
/// draw builds them from `Render::world_lights` ([`SkyParams::from_world_lights`]);
/// `Default` is a HARNESS value for a tool that runs no `LScape` clock — ambient
/// 0.55, sun 0.45, white, from a fixed direction — and is no retail claim.
#[derive(Debug, Clone, Copy)]
pub struct SkyParams {
    /// Direction TO the sun, AC world axes (Z-up).
    pub dir_to_sun: [f32; 3],
    /// The sun a [`PassLight::Slot`] draw takes — the frame's: the region's outdoors, none
    /// indoors.
    pub sun_color: [f32; 3],
    pub ambient: [f32; 3],
    /// **Item DOOR2** — the sun `useSunlightSet(1)` arms in slot 0 for a [`PassLight::Land`]
    /// draw (`render/lighting.md` §3.6.1): `world_lights`' sun, which `ChangePosition` writes
    /// for an outdoor viewer and for a `seen_outside` interior alike (`world/portals.md`
    /// §4.2(b)) — so the land pass an indoor frame looks out on is sun-lit too. **Item
    /// DOOR5:** also the sun every world deferred-flush entry takes (`material.md` §3.6) —
    /// in a sealed cell too, where `RenderNormalMode`'s drain runs after `DrawCells`' closing
    /// `useSunlightSet(1)` and the sun is what `world_lights` last held.
    pub land_sun: [f32; 3],
}

impl Default for SkyParams {
    fn default() -> Self {
        Self {
            dir_to_sun: [0.371_390_7, -0.557_086_05, 0.742_781_34],
            sun_color: [0.45; 3],
            ambient: [0.55; 3],
            land_sun: [0.45; 3],
        }
    }
}

impl SkyParams {
    /// The INDOOR pass: **no sun at all**.
    ///
    /// `render/lighting.md` §3.6.1 — `PView::DrawCells` calls `useSunlightSet(0)`
    /// for the cell pass, and a zero argument resets the slot table and arms
    /// nothing, where a non-zero one arms the sun in slot 0. So indoors an
    /// object's only light is the point/dynamic set plus `D3DRS_AMBIENT`.
    ///
    /// The ambient is kept: it is a device render state written once per frame
    /// from `world_lights.ambient_color` (§3.6.7) and the cell pass does not
    /// touch it. Its VALUE is the region day-cycle's and remains this crate's
    /// pinned placeholder — the same one the outdoor sky uses, and the same
    /// stated gap.
    pub fn indoor() -> Self {
        Self {
            sun_color: [0.0; 3],
            ..Self::default()
        }
    }

    /// The SEALED interior pass: no sun, and a flat
    /// [`DUNGEON_LIGHT_MINIMUM`] world ambient at colour `0xFFFFFFFF`.
    ///
    /// `world/portals.md` §4.2(b): `CellManager::ChangePosition` chooses between
    /// the region's `calc_object_light()` / `ambient_color` and this, on the
    /// cell's own `seen_outside` bit. [`Self::indoor`] is the other arm — a
    /// building you can look out of keeps the region's ambient — and the
    /// difference between them is the difference between a house and a dungeon.
    pub fn dungeon() -> Self {
        Self {
            sun_color: [0.0; 3],
            ambient: [DUNGEON_LIGHT_MINIMUM; 3],
            // A tool that runs no clock: no `world_lights` sun to arm. The window's sealed
            // frame is [`Self::dungeon_from_world_lights`] (item DOOR5).
            land_sun: [0.0; 3],
            ..Self::default()
        }
    }
}

impl SkyParams {
    /// The OUTDOOR pass's light from `Render::world_lights`
    /// (`render/lighting.md` §3.6.7, `render/sky.md` §3.7): the sun in slot 0
    /// — its `D3DLIGHT9.Diffuse` and the direction to it (the device's
    /// `(−x, −z, −y)` undone; D3D normalises it) — and `D3DRS_AMBIENT`, the
    /// quantised ambient byte colour over 255.
    pub fn from_world_lights(w: &crate::lighting::WorldLights) -> Self {
        Self {
            dir_to_sun: w.sun.to_sun_ac(),
            sun_color: w.sun.diffuse,
            ambient: w.d3d_ambient().map(|b| f32::from(b) / 255.0),
            land_sun: w.sun.diffuse,
        }
    }

    /// **Item DOOR5** — the sealed arm under a `world_lights` that a light tick has written:
    /// [`Self::dungeon`]'s sun-less pass and flat ambient, and `world_lights`' sun for the
    /// deferred flush. `portals.md` §4.2(b)'s sealed arm writes no sun and its
    /// `release_all` stops the light tick (`render/sky.md` §3.12 (b)), so the sun is the
    /// one held at entry — and `material.md` §3.6's drain (`RenderNormalMode` +0xEB, after
    /// `DrawCells`' closing `useSunlightSet(1)`) arms it in slot 0 for every entry.
    pub fn dungeon_from_world_lights(w: &crate::lighting::WorldLights) -> Self {
        Self {
            land_sun: w.sun.diffuse,
            ..Self::dungeon()
        }
    }

    /// `portals.md` §4.2(b)'s seen-outside interior under the region's light:
    /// no sun (§3.6.1), the world ambient kept — and the region's sun for the land pass
    /// the frame looks out on ([`Self::land_sun`], item DOOR2).
    pub fn indoor_from_world_lights(w: &crate::lighting::WorldLights) -> Self {
        Self {
            sun_color: [0.0; 3],
            ..Self::from_world_lights(w)
        }
    }
}

/// A sky-pass renderer's per-slot state (`render/sky.md` §3.2, §3.6.1): the
/// slot's own surface luminosity and `curr_alpha / 255`, and its part's NoDraw bit.
/// (Its GfxObj — the UV registry's key, §3.6.2 — is the mesh's own, read at the draw
/// like every renderer's, item TEXV1.)
struct SkyPass {
    surface: Vec<[f32; 2]>,
    nodraw: Vec<bool>,
    /// **Item RW5** — pass 1's cell part list (`after_sky_cell`'s `CPartCell`, `render/sky.md`
    /// §3.2): the renderer's parts, persistent, re-ordered IN PLACE by each draw's
    /// `insertion_sort` ([`StaticsRenderer::record_sky_cell`]). Empty until the first draw.
    cell_order: std::sync::Mutex<Vec<usize>>,
}

/// One slot's per-frame LOD and draw-frame state ([`StaticsRenderer::debug_slots`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SlotDebug {
    pub slot: usize,
    pub object: usize,
    pub part: usize,
    pub gfx: DataId,
    pub level: u8,
    pub mode: u32,
    pub has_table: bool,
    pub shell: bool,
    pub dead: bool,
    pub hidden: bool,
    /// `CPhysicsPart::draw_state & 1` as the DEVICE holds it for this slot
    /// (`item_nodraw`) — the one bit `CPhysicsPart::Draw` tests
    /// (`physics/animation.md` §3.4.3's table, A·R182). Exposed so a check can read
    /// the bubble's NoDraw off the renderer rather than off the App's own
    /// bookkeeping (item PS5c).
    pub nodraw: bool,
    /// The pipeline this slot is bound with at the draw — the override while one
    /// stands, else its own list's: the blend pair (`None` = blend off) and
    /// depth write (`render/material.md` §3.4). Culling is `Back` for every
    /// statics pipeline.
    pub blend: Option<(wgpu::BlendFactor, wgpu::BlendFactor)>,
    pub depth_write: bool,
    /// `item_pipeline[slot]` is `Some` — the bound-material force is in effect.
    pub forced: bool,
    /// The device's alpha-test reference (`ItemUniform.params[0]`, −1 = off) and
    /// draw alpha (`params[1]`) as the slot holds them now…
    pub alpha_test: f32,
    pub draw_alpha: f32,
    /// …and as the surface's own §3.4 bind state uploaded them.
    pub own_alpha_test: f32,
    pub own_draw_alpha: f32,
    /// On the deferred lists (§3.6), and on the clip list among them.
    pub deferred: bool,
    pub clip: bool,
    pub cypt: f32,
    pub want: Option<Mat4>,
    pub drawn: Option<Mat4>,
    pub model: Mat4,
    pub block: u32,
}

/// A slot's surface bind state as uploaded (`render/material.md` §3.4): whether
/// the surface blends and alpha-tests, and the two device words it was uploaded
/// with — `ItemUniform.params[0]` (the alpha-test reference, −1 = off) and
/// `params[1]` (the draw alpha).
#[derive(Debug, Clone, Copy, PartialEq)]
struct SlotBind {
    blends: bool,
    tests: bool,
    alpha_test: f32,
    draw_alpha: f32,
}

impl SlotBind {
    fn of(bs: &material::BindState) -> SlotBind {
        SlotBind {
            blends: bs.blend.is_some(),
            tests: bs.alpha_test_ref.is_some(),
            alpha_test: bs.alpha_test_ref.map_or(-1.0, |r| f32::from(r) / 255.0),
            draw_alpha: f32::from(bs.draw_alpha) / 255.0,
        }
    }
}

/// One slot's whole LOD DECISION, inputs included (`world/envcell.md` §3.13.2,
/// §3.13.2.3) — item DG1's measurement surface. The part's level word answers only
/// "hidden or not"; this says WHICH of its four inputs produced that answer, so
/// a check can name the wrong one instead of re-deriving it.
#[derive(Debug, Clone, PartialEq)]
pub struct DegradeDebug {
    pub slot: usize,
    pub object: usize,
    pub part: usize,
    /// This slot's own level. It draws iff [`Self::selected`] equals it.
    pub level: u8,
    /// `CPhysicsPart::CYpt` as this frame's `update_degrades` left it.
    pub cypt: f32,
    /// The divisor actually used: the model's z-axis length when positive, else
    /// the record's own `gfxobj_scale.z` (§3.13.2.1(c) — it divides FIRST).
    pub scale_z: f32,
    /// `x = max(0, CYpt / scale_z − Render.DegradeDistance)` (§3.13.2.3).
    pub x: f32,
    /// The record's ladder: `(min, ideal, max, is_nodraw)` per level. Empty
    /// when the slot carries no table at all.
    pub bands: Vec<(f32, f32, f32, bool)>,
    /// What `get_degrade(x)` selects for this slot, and the level's mode.
    pub selected: Option<(usize, u32)>,
    /// Whether the part's level word (item CF2) leaves this slot undrawn this
    /// frame, and whether the PLAYER pin decided it (§3.13.2's exemption)
    /// rather than the table.
    pub hidden: bool,
    pub pinned: bool,
}

/// `DUNGEON_LIGHT_MINIMUM` (`world/portals.md` §4.2(b), read as float32 at
/// 0x39B7FC): the world ambient intensity a sealed interior takes, with colour
/// `0xFFFFFFFF`.
pub const DUNGEON_LIGHT_MINIMUM: f32 = 0.2;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    view_proj: [f32; 16],
    sun_dir: [f32; 4],
    sun_color: [f32; 4],
    ambient: [f32; 4],
    /// `pipeline.md` §3.7.1: `BeginScene`'s per-frame mip LOD bias (x).
    lod_bias: [f32; 4],
    /// Item DOOR2: [`SkyParams::land_sun`] (rgb).
    land_sun: [f32; 4],
    /// `lighting.md` §3.8's three fog vec4s — written by
    /// [`StaticsRenderer::set_fog`] only; `set_view_proj` stops short of them.
    fog: [[f32; 4]; 3],
}

/// **Item MM6 — `world/memory.md` S11.1 D1: one device vertex + index pair per mesh RECORD**
/// (`D3DPolyRender::ConstructMesh`'s `ID3DXMesh`, §3.6 row M6). Made when the record first
/// reaches a renderer ([`record_mesh`]), shared by every renderer, object and part that draws
/// it (each renderer's `meshes` table holds an `Arc`, an index, never a copy), kept for the
/// record's life — the `TriMesh` its record cache holds, linked or in the FIFO's dwell — and
/// freed with it (item MR1: in the record's destroy itself, [`release_mesh_record`]). A room
/// mesh's §3.4 burn is its record's vertex colours: its pair is keyed by the record and the
/// burned bytes.
struct GpuMesh {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// The GfxObj this mesh was built from — [`StaticsRenderer::debug_slots`].
    gfx: DataId,
}

/// Item MM6: one device pair of a mesh record — the device, its bytes' key
/// ([`MeshData::key`]), the record and the pair.
struct RecordPair {
    device: wgpu::Device,
    key: u64,
    record: MeshRecord,
    mesh: Arc<GpuMesh>,
}

/// Item MM6: every mesh record's device pairs, held while the record lives — item MR1: by
/// the record's identity, so its destroy frees them by one lookup.
static MESH_RECORDS: std::sync::OnceLock<std::sync::Mutex<HashMap<usize, Vec<RecordPair>>>> =
    std::sync::OnceLock::new();

fn mesh_records() -> std::sync::MutexGuard<'static, HashMap<usize, Vec<RecordPair>>> {
    MESH_RECORDS
        .get_or_init(|| {
            // Item MR1: the record's destroy frees its pairs from here on.
            ac_world::mesh::set_record_destroyed_hook(release_mesh_record);
            Default::default()
        })
        .lock()
        .expect("mesh records")
}

/// **Item MM6 — S11.1 D1's create:** `data`'s record's device pair, the one already made or
/// made now (vertices × 36 B in our vertex format, 16-bit indices, written once). A mesh
/// built from no record is its renderer's own and is not registered.
fn record_mesh(device: &wgpu::Device, data: &MeshData) -> Arc<GpuMesh> {
    let mut map = mesh_records();
    let id = data.record.id();
    if let Some(p) = map.get_mut(&id).and_then(|v| {
        v.iter_mut()
            .find(|p| p.device == *device && p.key == data.key)
    }) {
        p.record = data.record.clone();
        return p.mesh.clone();
    }
    let m = Arc::new(GpuMesh {
        vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("static-vertices"),
            contents: bytemuck::cast_slice(&data.vertices),
            // COPY_DST: a room mesh's §3.4 re-burn is written in place (HH7, `rewrite_mesh`).
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        }),
        indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("static-indices"),
            contents: bytemuck::cast_slice(&data.indices),
            usage: wgpu::BufferUsages::INDEX,
        }),
        gfx: data.gfx,
    });
    if id != 0 {
        map.entry(id).or_default().push(RecordPair {
            device: device.clone(),
            key: data.key,
            record: data.record.clone(),
            mesh: m.clone(),
        });
    }
    m
}

/// **Item MR1 — S11.1 D1's free, in the record's destroy** (`world/memory.md` S7 (d): the
/// record's destructor only): the `TriMesh` at `record` is being dropped — its record
/// destroyed by the GFXOBJ store's `UseTime` or maximum arm, or with its cell — and its
/// device pairs go now, by one lookup (a renderer still drawing one keeps its own `Arc` until
/// it lets go). Installed as `ac_world::mesh`'s destroy hook; a `TriMesh` that was never
/// registered finds nothing. The pairs are dropped after the lock is let go.
fn release_mesh_record(record: usize) {
    let gone = {
        let mut map = mesh_records();
        match map.get_mut(&record) {
            Some(pairs) => {
                // Only the dying record's pairs: the address is held by their `Weak`s, so a
                // live record never shares it.
                let (dead, live): (Vec<_>, Vec<_>) = std::mem::take(pairs)
                    .into_iter()
                    .partition(|p| !p.record.alive());
                if live.is_empty() {
                    map.remove(&record);
                } else {
                    *pairs = live;
                }
                dead
            }
            None => Vec::new(),
        }
    };
    drop(gone);
}

/// One recorded draw: pipeline + mesh + index range + material bind group (item MM6: its
/// device words are made at the draw, [`FrameItems`]).
#[derive(Clone, PartialEq)]
struct Draw {
    pipeline: usize,
    mesh: usize,
    range: Range<u32>,
    mat_bind: usize,
    /// This draw's item slot — the index into `item_degrade` / `item_pe`.
    /// A slot is allotted at upload and reused after its object is removed, so
    /// slot order is NOT list order (HH1b).
    slot: usize,
    /// A deferred draw on the CLIP list (`material.md` §3.6's first deferred
    /// list) vs the alpha list — read off the draw rather than a slot boundary,
    /// so an incrementally appended object still classifies correctly (HH1b).
    /// Always `false` on the opaque list.
    clip: bool,
    /// `material.md` §3.7(j): the item's [`Window`].
    window: Window,
}

/// **Item CF2 — one PART** (`CPhysicsPart`): what a cell's list holds
/// (`world/cells.md` §3.8.3). Its subsets are held under each `gfxobj[]` level
/// (`world/envcell.md` §3.13.3: each level is its own GfxObj with its own
/// subsets, `world/objects.md` §3.8), and the draw takes the level the part's
/// `deg_level` word ([`StaticsRenderer::part_level`]) names.
#[derive(Debug, Clone, Default, PartialEq)]
struct PartEntry {
    /// Per `gfxobj[]` level, that GfxObj's subsets: indices into the opaque and
    /// deferred draw lists, in list order.
    levels: Vec<PartLevel>,
    /// One slot of the part (its first) — the slot every per-PART fact is read
    /// off: object, part index, block, frame and model, sort centre, LOD table,
    /// player / shell / room.
    rep: usize,
}

/// One `gfxobj[]` level of a [`PartEntry`].
#[derive(Debug, Clone, Default, PartialEq)]
struct PartLevel {
    opaque: Vec<usize>,
    deferred: Vec<usize>,
}

/// One frame's answer from `world/portals.md` 5.6's portal walk, in the form
/// the device wants: which cells to draw, in what order, and the views each
/// one's objects are accepted or rejected by.
///
/// **A cell absent from the order is not drawn at all** -- that is the walk's
/// `view_count == 0`. **A cell in it is drawn WHOLE** (item PV1, `portals.md`
/// §5.3.1 (e): *"no clipper, no scissor, no user clip plane"*; §5.6.2 (f): the
/// region is an accept / reject, never a clip) under strict LESS; what stops
/// the room next door painting outside its doorway is the doorway stamp's
/// depth. Draws whose [`DrawItem::cell`] is 0 are not cell content: they are
/// the LANDSCAPE -- terrain statics, trees, building shells -- under
/// `portals.md` §4.3 (c)'s guard ([`CellClip::outside_stamp_rect`]).
///
/// The only rects kept are the STAMP's: `DrawPortalPolyInternal` clips its
/// polygon against the view in force (`portals.md` §8.1 (d)/(g)), and a rect
/// is the bounding box of that region where retail's is the polygon; the
/// substitution is declared at `ac_world::pview`.
#[derive(Debug, Clone, Default)]
pub struct CellClip {
    order: Vec<u32>,
    /// Per cell, its view REGIONS (viewport pixels, y down) — what the cell's
    /// doorway stamp is clipped to (`portals.md` §8.1 (d); item BC1,
    /// [`crate::portalstamp::PortalStamp::set_view_clip`]).
    stamp_regions: std::collections::HashMap<u32, Vec<ac_world::pview::Poly2>>,
    /// The viewport `(w, h)` the walk's regions are measured in.
    stamp_viewport: (f32, f32),
    /// **Item BC2** — the walk's OUTSIDE regions (viewport pixels): what a building stamp
    /// drawn inside the indoor landscape pass is clipped to (`portals.md` §8.1 (d)).
    outside_regions: Vec<ac_world::pview::Poly2>,
    /// Per cell, the framebuffer bounding rect of its regions — read only by the
    /// measurement reports (`xtask`); no draw uses it.
    stamp_rects: std::collections::HashMap<u32, (u32, u32, u32, u32)>,
    /// §4.3 (c)'s guard: `None` closed, `Some` open — the rect being the
    /// outside region's bounding box, read ONLY by a building stamp drawn
    /// inside the indoor landscape pass.
    landscape: Option<(u32, u32, u32, u32)>,
    /// Per cell, every portal view the walk left it with, as
    /// `convert::region_planes` plane sets — what the OBJECT pass tests a
    /// part's drawing sphere against, one view at a time (`envcell.md`
    /// §3.11.3). Empty when the clip was built without a viewpoint
    /// ([`CellClip::from_draw_list`]), in which case every object is accepted.
    views: std::collections::HashMap<u32, Vec<Vec<glam::Vec4>>>,
    /// The walk's outside region(s) as plane sets — the view installed while
    /// the landscape pass (and its objects) draws from inside.
    outside_views: Vec<Vec<glam::Vec4>>,
    /// `Render::viewer_pos.objcell_id` — the block space `views` were built in.
    viewer_cell: u32,
}

impl CellClip {
    /// The cells this walk DREW, in draw order (`order`). A cell absent from it
    /// was not drawn — `render/pipeline.md` §3.9.3: the mouse pick's candidates
    /// are the frame's drawn meshes, so an object in a cell not here is not a
    /// candidate (HH1e).
    pub fn drawn_cells(&self) -> &[u32] {
        &self.order
    }

    /// Build from a walk's `ac_world::pview::DrawList` and the framebuffer rect
    /// the 3-D viewport occupies.
    ///
    /// `base` is `(x, y, w, h)` in framebuffer pixels. The walk's rects are
    /// viewport-relative -- it was handed `(w, h)` as its viewport -- so each
    /// stamp rect is clamped inside that box and then offset onto the
    /// framebuffer. Every cell the walk reached is in the order (its
    /// `view_count != 0`); a cell whose rect clamps to nothing simply stamps
    /// nothing.
    pub fn from_draw_list(
        list: &ac_world::pview::DrawList,
        base: (u32, u32, u32, u32),
    ) -> CellClip {
        let (bx, by, bw, bh) = base;
        let mut order = Vec::with_capacity(list.cells.len());
        let mut stamp_regions = std::collections::HashMap::new();
        let mut stamp_rects = std::collections::HashMap::new();
        for c in &list.cells {
            order.push(c.cell);
            stamp_regions.insert(c.cell, c.regions.clone());
            if let Some((x, y, w, h)) = c.rect.scissor(bw, bh) {
                stamp_rects.insert(c.cell, (bx + x, by + y, w, h));
            }
        }
        // `portals.md` §4.3 (c): `PView::DrawCells` opens with `if
        // (outside_view.view_count != 0)`, and inside that ONE guard sits the
        // whole landscape pass -- an empty `outside` means the terrain does not
        // draw AT ALL this frame. (d) narrows the pass per landblock and land
        // cell (the land view's accept / reject), never by a scissor (item PV1).
        let landscape = list
            .outside_rect()
            .and_then(|r| r.scissor(bw, bh))
            .map(|(x, y, w, h)| (bx + x, by + y, w, h));
        CellClip {
            order,
            stamp_regions,
            stamp_viewport: (bw as f32, bh as f32),
            outside_regions: list.outside.clone(),
            stamp_rects,
            landscape,
            views: Default::default(),
            outside_views: Vec::new(),
            viewer_cell: 0,
        }
    }

    /// [`CellClip::from_draw_list`] plus the per-cell VIEW plane sets the
    /// object pass needs (`world/envcell.md` §3.11.3, `pipeline.md` §3.9.10):
    /// every region polygon the walk left each cell with, unprojected through
    /// `world_to_clip` from `viewpoint` (both in the viewer's block space).
    pub fn from_draw_list_with_views(
        list: &ac_world::pview::DrawList,
        base: (u32, u32, u32, u32),
        world_to_clip: Mat4,
        viewpoint: ac_world::pview::Viewpoint,
    ) -> CellClip {
        let mut clip = CellClip::from_draw_list(list, base);
        let (w, h) = (base.2 as f32, base.3 as f32);
        for c in &list.cells {
            let planes: Vec<Vec<glam::Vec4>> = c
                .regions
                .iter()
                .map(|poly| {
                    convert::region_planes(
                        poly,
                        w,
                        h,
                        world_to_clip,
                        glam::Vec3::from(viewpoint.origin),
                    )
                })
                .filter(|p| !p.is_empty())
                .collect();
            clip.views.insert(c.cell, planes);
        }
        clip.outside_views = list
            .outside
            .iter()
            .map(|poly| {
                convert::region_planes(
                    poly,
                    w,
                    h,
                    world_to_clip,
                    glam::Vec3::from(viewpoint.origin),
                )
            })
            .filter(|p| !p.is_empty())
            .collect();
        clip.viewer_cell = viewpoint.cell;
        clip
    }

    /// Open the landscape guard on `rect` regardless of what the walk found.
    ///
    /// **The OUTDOOR entry, and the only caller is a building walk.** §4.3 (f):
    /// the walk that starts at a building doorway is the `PView(0)` one, whose
    /// `draw_landscape` is clear, so it never delivers an `outside` region and
    /// [`CellClip::from_draw_list`] would close a guard that is not the one
    /// being guarded. Outdoors the landscape draws unconditionally — it is the
    /// pass the buildings are being drawn *from* — and the rooms behind the
    /// holes are what the clip narrows.
    pub fn with_landscape(mut self, rect: Option<(u32, u32, u32, u32)>) -> CellClip {
        self.landscape = rect;
        self
    }

    /// The cells this clip draws, farthest first.
    /// The per-cell view plane sets, the outside views and the viewer's cell —
    /// read-only windows for the measurement reports (`gg3-probe`).
    pub fn views(&self) -> &HashMap<u32, Vec<Vec<glam::Vec4>>> {
        &self.views
    }
    pub fn outside_views(&self) -> &[Vec<glam::Vec4>] {
        &self.outside_views
    }
    pub fn viewer_cell(&self) -> u32 {
        self.viewer_cell
    }

    pub fn order(&self) -> &[u32] {
        &self.order
    }

    /// One cell's doorway-STAMP regions (`portals.md` §8.1 (d)), in viewport
    /// pixels, and the viewport they are measured in. Never a draw's clip: the
    /// cell itself draws whole (PV1).
    pub fn stamp_regions_of(&self, cell: u32) -> Option<&[ac_world::pview::Poly2]> {
        self.stamp_regions.get(&cell).map(Vec::as_slice)
    }

    /// One cell's regions' bounding rect at framebuffer coordinates — for the
    /// measurement reports; the stamp draws the clipped polygons (item BC1).
    pub fn stamp_rect_of(&self, cell: u32) -> Option<(u32, u32, u32, u32)> {
        self.stamp_rects.get(&cell).copied()
    }

    /// The walk's outside regions — the indoor landscape pass's view (item BC2).
    pub fn outside_regions(&self) -> &[ac_world::pview::Poly2] {
        &self.outside_regions
    }

    /// The viewport `(w, h)` [`Self::stamp_regions_of`] is measured in.
    pub fn stamp_viewport(&self) -> (f32, f32) {
        self.stamp_viewport
    }

    /// §4.3 (c): `None` when the guard is closed and the landscape pass does
    /// not draw at all; `Some` when it runs — over the whole viewport, the
    /// rect being the outside region's bounding box, which only a building
    /// doorway STAMP drawn inside that pass reads (§8.1 (d)).
    pub fn outside_stamp_rect(&self) -> Option<(u32, u32, u32, u32)> {
        self.landscape
    }
}

/// The dedup key of a mesh record: its GfxObj id and a hash of its exact
/// bytes (`world/objects.md` — one built mesh per GfxObj record, burn included,
/// shared across objects). Two meshes with this key are byte-identical (the
/// scene builder produces a mesh deterministically), so an add reuses the GPU
/// record instead of re-uploading it (HH1b).
fn mesh_key(m: &MeshData) -> (u32, u64) {
    (m.gfx.raw(), m.key)
}

/// Upload one world surface — `texture.md` §3.6.1's chain (a FourCC record's ≤ 4 levels are
/// its CPU copy's, item MM5; anything else one level), sampled as stored (`pipeline.md` §3.7.1
/// SRGBTEXTURE 0) — and return its view. **Item MM7:** a DXT chain goes up in its own block
/// format, its bytes as the CPU copy holds them ([`upload_dxt_chain`]); only the 32-bit
/// records (and that function's `None` arms) are decoded to `Rgba8Unorm` levels.
///
/// **Item MM11** (`dat/texture.md` §3.6.1 (j)): `scale` is the `fCurrentTextureScale` the CPU copy
/// was built at ([`material::TexCore::scale`]) — never the renderer's own preference.
fn upload_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bits: &TexBits,
    scale: u32,
) -> wgpu::TextureView {
    if let TexBits::Compressed(c) = bits {
        if let Some(t) = upload_dxt_chain(device, queue, "statics-base", c, scale) {
            return t.create_view(&Default::default());
        }
    }
    let chain = bits.device_levels(scale);
    let levels: Vec<&RgbaImage> = chain.iter().collect();
    upload_world_texture(device, queue, "statics-base", &levels).create_view(&Default::default())
}

/// **Item MM2 — one surface's texture in a renderer** (`world/memory.md` §3.6 M2 / M3, §3.1 steps
/// 3 and 6): the texture RECORD (its ONE CPU copy, M2, shared with the material, in the device
/// format). **Item MM3:** the device copy and S9's stamps live on the record
/// ([`material::DeviceCopy`]), so a texture two renderers draw has ONE device copy, made by
/// whichever draws it first. A solid material's is the renderer's 1×1 white: no record, never
/// thrashable.
struct MatTex {
    src: Option<std::sync::Arc<TexRecord>>,
    white: Option<wgpu::TextureView>,
}

impl MatTex {
    fn texture(bits: &std::sync::Arc<TexRecord>) -> MatTex {
        MatTex {
            src: Some(bits.clone()),
            white: None,
        }
    }

    fn white(view: &wgpu::TextureView) -> MatTex {
        MatTex {
            src: None,
            white: Some(view.clone()),
        }
    }

    /// The identity of the device copy a bind group over this texture must have been built
    /// on: the white's is 0 and never changes; a record's is its live copy's (`None` = purged).
    fn live(&self) -> Option<u64> {
        match &self.src {
            None => Some(0),
            Some(rec) => rec.device.live(),
        }
    }
}

/// A `(material view, wrap)` bind group, made at the first draw that binds it (item MM2), with
/// the identity of the device copy it samples (item MM3): one built over a copy S10 has since
/// purged is stale and rebuilt. Item MM3: the group holds the TEXTURE alone; the wrap picks the
/// family's sampler group at the draw ([`StaticsFamily::sampler_bind`]).
///
/// **Item DW1** (`render/pipeline.md` §3.10.9.1 CLIENT (2)): the group also holds the material's
/// terms ([`DrawTerms`], those of the slot that made the bind) — one uniform per material, made
/// with the group's first build and never rewritten; a draw whose slot's terms differ names
/// its own in the frame's override table.
struct MatBind {
    mat: usize,
    wrap: bool,
    terms: DrawTerms,
    terms_buf: std::sync::OnceLock<wgpu::Buffer>,
    #[allow(clippy::type_complexity)]
    bind: std::sync::Mutex<Option<(wgpu::BindGroup, u64)>>,
}

impl MatBind {
    fn new(mat: usize, wrap: bool, terms: DrawTerms) -> MatBind {
        MatBind {
            mat,
            wrap,
            terms,
            terms_buf: std::sync::OnceLock::new(),
            bind: std::sync::Mutex::new(None),
        }
    }
}

/// Item SRGB1 — one `color_value` channel as the device takes it: `byte / 255`, no decode.
/// `material.md` §3.4 hands a solid surface to the device as `SetSolidColorTextureColor(alpha
/// << 24 | color_value & 0xFFFFFF)`, sampled as stored (`pipeline.md` §3.7.1 SRGBTEXTURE 0), and
/// the world pass writes the raw (non-sRGB) view (WL2) — the space every other colour of the
/// pass is in. No gamma or sRGB decode reaches it (`lighting.md` §3.4.1).
fn unorm8(b: u8) -> f32 {
    f32::from(b) / 255.0
}

/// Everything needed to draw one block's statics: the opaque items inside
/// the opaque pass, then the deferred clip + alpha lists (in that order,
/// insertion order, §3.6) with their §3.4 blend/depth states.
pub struct StaticsRenderer {
    /// `Some` on the sky pass's renderer only ([`StaticsRenderer::new_sky_pass`]).
    sky: Option<SkyPass>,
    pipelines: Vec<wgpu::RenderPipeline>,
    /// The texture preferences the samplers, the mip chains and the per-frame
    /// LOD bias follow (`crate::sampling`, WL2).
    prefs: TexturePrefs,
    globals: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    /// **Item RR4** — the viewer's cell the frame's last [`Self::set_view_proj`] named
    /// (`Render::viewer_pos.objcell_id`; `None` before the first). A draw takes its block's
    /// delta `get_block_offset(viewer_cell, blocks[row])` from it at the draw ([`BlockFrame`],
    /// `render/pipeline.md` §3.10.9 W10: the block frame is pushed per DRAWN block, and
    /// `world/memory.md` S11.1 X8: nothing sized by the resident square or a past frame) —
    /// no per-frame table over every resident block (MM6's, the record-walk audit's R1).
    frame_viewer: std::sync::Mutex<Option<u32>>,
    /// Which landblock each delta slot stands for — one representative
    /// `objcell_id` per distinct high word the scene's items and lights name.
    blocks: Vec<u32>,
    /// Item DC1 — per row of [`Self::blocks`]: freed, because no live slot names
    /// it any more (its block left with its objects). A freed row writes a zero
    /// delta and is the first reused by [`Self::block_index`].
    block_free: Vec<bool>,
    /// **Item MM6** — THIS frame's per-draw words on the device ([`FrameItems`]).
    frame: std::sync::Mutex<FrameItems>,
    /// [DERIVED — platform] **Item PF8 — the renderer's tables are SLOTS, freed and reused.** A
    /// mesh's entry (item MM6: an `Arc` on its RECORD's one device pair, [`GpuMesh`]), a
    /// surface's texture view and its bind groups live in this renderer while a live draw
    /// references them and leave at the removal that killed their last draw
    /// ([`Self::free_unreferenced_device_objects`]); `add_scene` fills a freed slot before
    /// growing. Retail's device copies are members of the records (`render/pipeline.md`
    /// §3.10.5.1(c), `world/memory.md` S11.1 D1); the mesh pair is (item MM6), the dressed
    /// surface's bind group is per placement (`04-DERIVED.md`, PF8). Before PF8 these three
    /// vectors only grew.
    material_binds: Vec<Option<MatBind>>,
    meshes: Vec<Option<Arc<GpuMesh>>>,
    mesh_free: Vec<usize>,
    /// **Item TEXV1** — this renderer's half of `DBCache::GetDBOCache(6)->GetIfUsing(id)`
    /// (`render/sky.md` §3.6.2, `physics/animation.md` §3.4.5: a registry entry whose GfxObj
    /// is no longer in use drops out): how many live device meshes are built from each
    /// GfxObj. Kept at the mesh's alloc, rewrite and free (item PF8's write events), never by
    /// a walk; read per registry entry by [`Self::holds_gfx`].
    gfx_held: HashMap<DataId, u32>,
    /// **Item TEXV1** — this frame's `m_vUVDelta` per registered GfxObj (`render/sky.md`
    /// §3.6.2: `CPhysics::texture_velocity_gids`, the ONE process registry, as
    /// `UpdateTexVelocity` left its totals) — what `RenderMeshSubset`'s per-subset
    /// `m_bUseUVAnimation` read answers on this renderer. Written once a frame by
    /// [`Self::set_uv_deltas`]; empty = no mesh here scrolls.
    uv: std::sync::Mutex<HashMap<DataId, [f32; 2]>>,
    view_free: Vec<usize>,
    bind_free: Vec<usize>,
    /// Counting only: device objects freed since construction
    /// `(meshes, views, binds)`.
    device_freed: (u64, u64, u64),
    opaque: Vec<Draw>,
    deferred: Vec<Draw>,
    /// The dynamic-offset stride the item slots are laid out at.
    item_stride: u64,
    /// The PART each item slot belongs to, in slot order (opaque, then clip,
    /// then alpha — §3.6's list order, which is also the upload order).
    /// [`StaticsRenderer::set_part_transforms`] is the only reader.
    item_parts: Vec<usize>,
    /// The INSTANCE each item slot belongs to ([`DrawItem::object`]), and the
    /// `model` / `rot` pair it was uploaded with — what
    /// [`StaticsRenderer::set_object_delta`] moves from.
    item_object: Vec<usize>,
    /// **Item FPS1** — `object` → the slots it owns, ascending. A pure index
    /// over [`Self::item_object`], rebuilt by [`Self::rebuild_slot_index`] at
    /// the three places that change it (construction, `add_dynamics`' append,
    /// the compaction after a removal) and read by every per-object /
    /// per-part writer.
    ///
    /// It exists because those writers ran a LINEAR SCAN of the whole dynamics
    /// list per call, and `App::tick_particles` calls them once per emitter and
    /// once per live mote per frame. With item HL2's 79 emitters standing in
    /// the Holtburg meeting hall that is 1,501 calls × 1,025 slots ≈ 1.5 M
    /// comparisons a frame — measured at **82.98 ms** against 0.05 ms for the
    /// particle simulation itself. Dead slots are NOT filtered out here: each
    /// caller keeps its own `item_dead` test, exactly as it had.
    item_slots_of: HashMap<usize, Vec<usize>>,
    item_base: Vec<(Mat4, Mat4)>,
    /// Each item slot's LOD table and viewer-distance anchor, same order
    /// (`world/envcell.md` §3.13). `None` where the part declares no table.
    item_degrade: Vec<Option<PartDegrade>>,
    /// Each item slot's [`DrawItem::block`] — the cell the anchor and the
    /// model translation are block-local to.
    item_block: Vec<u32>,
    /// Each slot's degrade LEVEL — the `gfxobj[]` entry its mesh is, 0 without a
    /// table — and that entry's `degrade_mode`, the billboard mode
    /// (`world/envcell.md` §3.13.1a). Fixed at upload. Item CF2: the draw reads
    /// the PART's level word ([`Self::part_level`]), never a per-slot skip word.
    /// A renderer whose caller never runs [`Self::update_degrades`] draws every
    /// part at level 0 — what every path that is not the world draw wants (the
    /// examine viewport, the doll), and what retail does for the player's own
    /// object (`UpdateViewerDistance` writes `deg_level = 0` on an iid match
    /// with `player_iid` without calling `get_degrade` at all).
    item_level: Vec<u8>,
    /// **Item CF2** — the PARTS ([`PartEntry`]), in (object, part) order: one per
    /// `CPhysicsPart`, its subsets under each `gfxobj[]` level.
    parts: Vec<PartEntry>,
    /// Item CF2: each slot's part — the index into [`Self::parts`].
    item_pe: Vec<usize>,
    /// **Item CF2 — the part's `deg_level` word** (`CPhysicsPart+0x14`,
    /// `world/envcell.md` §3.13.2): written once per part per walk by
    /// [`Self::update_degrades_where`] — `UpdateViewerDistance`'s write — and read
    /// by the draw. 0 until a walk writes it (the player's stays 0, §3.13.2.1(d)).
    part_level: Vec<u8>,
    /// Item CF2: `gfxobj[deg_level] == NULL` for the level the word holds —
    /// `CPhysicsPart::Draw`'s `return` (§3.13.3). Never set for the player's parts.
    part_null: Vec<bool>,
    item_mode: Vec<u32>,
    /// Each slot's part PHYSICS frame (`CPhysicsPart::pos`, block-local), its
    /// physics rotation as last written, and its `gfxobj_scale` —
    /// `calc_draw_frame`'s input. The pose writers keep the first two current.
    item_frame: std::sync::Mutex<Vec<ac_dat::setup::Frame>>,
    item_rot: std::sync::Mutex<Vec<Mat4>>,
    item_scale: Vec<[f32; 3]>,
    /// Each slot's [`DrawItem::shell`] — a building part takes the exact
    /// anchor whatever its cell says (§3.13.2.1(h)).
    item_shell: Vec<bool>,
    /// **Item SC1 / SC2** — the slot is a cell's own geometry (`DrawEnvCell`'s
    /// pass, never the object pass), BY ORIGIN: a cell's own room mesh (`LightMode::CellGeometry` — it
    /// came from a `CEnvCell`'s cellstruct, `envcell.md` §3.11 step 5) or a
    /// building shell (`DrawBuilding`'s part). Everything else came from a
    /// `CShadowPart` in a cell's shadow list and is an OBJECT part through the
    /// object pass (§3.11.3) whether or not its GfxObj carries a drawing sphere
    /// — `item_cone` is what `viewconeCheck` tests, never the test of what a
    /// slot IS (A·R202). Every record arm reads [`Self::is_room_slot`].
    item_room: Vec<bool>,
    /// **Item SG1** — the slot is an OBJECT part lit by §3.6.3's per-mesh
    /// selection ([`LightMode::IndoorObject`], never a shell): what
    /// [`Self::reselect_object_lights`] re-selects every frame.
    item_lit_object: Vec<bool>,
    /// `material.md` §3.7(j): set by [`Self::record_shells`] while it records a
    /// building whose detail window is still open — the one time a
    /// [`Window::Open`] draw is drawn and its [`Window::Closed`] twin is not.
    window_open: std::sync::atomic::AtomicBool,
    /// **Item RW3** — `CPhysicsPart::CYpt` per PART (`envcell.md` §3.13.2.1(a)/(e)/(f)): the
    /// LOD's distance and the per-cell sort's key, one computation. `f32::MAX` (the
    /// constructor's `FLT_MAX`) until a pass measured the part.
    part_cypt: Vec<f32>,
    /// **Item RW3** — `CPhysicsPart::draw_pos` per PART: `calc_draw_frame`'s billboard
    /// frame at the part's selected level, written by the pass only at a non-NULL level
    /// (§3.13.2.1, *"if (gfxobj[deg_level] != NULL) calc_draw_frame()"*); `None` = the
    /// physics pose. [`Self::flush_draw_frames`] puts it on the slots the frame drew.
    part_want: Vec<Option<(Mat4, Mat4)>>,
    /// **Item EM2 / RW3** — `CPhysicsObj::CYpt` per OBJECT (index = object), as
    /// `UpdateObjCell` writes it in the block draw's first pass (`envcell.md`
    /// §3.13.2.1(e)/(f)): the 3-D length from `Render::viewer_pos` to the object's
    /// origin, or — a land cell more than 50 m away in 2-D — that cell centre's 2-D
    /// distance; with the (e) FAR arm's shared `(d, dir)`. Measured ONCE per object per
    /// pass (`.0` is the pass that wrote it). `f32::MAX` until a pass measured it; an
    /// object in a cell not in view keeps its stale value. What `ShouldDrawParticles`
    /// reads (`particles.md` §3.4.2 arm 3, [`Self::object_cypt`]).
    obj_measure: Vec<ObjMeasure>,
    /// **Item RW3** — the degrade pass's number (`obj_measure`'s `.0`).
    degrade_gen: u32,
    /// Item EM2: per PART (item CF2), the LAND cell whose `UpdateObjCell` write the part's
    /// draw sees this pass (0 = none, or an interior visit — the per-object arm) — the cell
    /// whose `GetViewerDistance` the (f) arm compares. **Item DOOR7:** chosen by
    /// `envcell.md` §3.13.2.1(l)'s visit order ([`Self::update_degrades_where`]).
    degrade_cell: Vec<u32>,
    /// **Item DOOR7** — per PART, the frame position of the first interior visit that
    /// reaches it this pass (`u32::MAX` none); reset over the admitted list.
    degrade_env_at: Vec<u32>,
    /// **Item DOOR7** — the parts an interior visit with a frame position reached this pass.
    degrade_env_parts: Vec<usize>,
    /// This frame's LOD inputs (`world/envcell.md` §3.13.2.2).
    lod: LodFrame,
    /// **Item PF4** — the lit indoor-object slots ([`LightMode::IndoorObject`]) this frame's
    /// recording actually drew, each once (the flags bound the list). `render/lighting.md`
    /// §3.2.2: `minimize_object_lighting` runs once per mesh DRAWN in the cell pass, never for
    /// a mesh that is not drawn; [`Self::reselect_object_lights`] selects exactly these, after
    /// recording and before the submit (its writes land ahead of the frame's draws).
    lit_drawn: std::sync::Mutex<(Vec<usize>, Vec<bool>)>,
    /// **Item PF5** — the viewer's cell and the views the landscape's object parts are
    /// offered under this frame ([`Self::set_land_views`]): `RenderDeviceD3D::DrawMesh`'s
    /// `viewconeCheck(gfxobj->drawing_sphere)` (`render/pipeline.md` §3.9.9) runs on every
    /// part the land pass draws, outdoors under the one default view.
    land_views: std::sync::Mutex<(u32, Vec<Vec<glam::Vec4>>)>,
    /// **Item PICK1** — the selection state one world draw reads and writes ([`Selection`]).
    selection: std::sync::Mutex<Selection>,
    /// **Item PICK1** — each slot's [`DrawItem::pick`].
    item_pick: Vec<Option<PartPick>>,
    /// Item PF4: [`Self::update_degrades_where`]'s per-PART gate bits (item CF2),
    /// reused across frames. **Item LW1:** only the ADMITTED bit is written, and
    /// only on the parts the in-view cells' lists name; the previous frame's marks
    /// are cleared by [`Self::degrade_admitted`], never by a walk of every part.
    degrade_gate: Vec<u8>,
    /// **Item LW1** — the parts the last pass admitted (their gate marks to clear).
    degrade_admitted: Vec<usize>,
    /// **Item LW1** — whether the last pass was gated by cell lists at all
    /// (`update_degrades` passes none: every part is measured, nothing is held).
    degrade_gated: bool,
    /// **Item LW1** — per PART (item CF2), whether a cell list files it (a land
    /// cell's list or an interior cell's). **Item RW1:** patched for exactly the parts
    /// a filing change moves — never re-derived from the whole table (`render/pipeline.md`
    /// §3.10.9 (f) 1). A part no cell files is measured every pass, as before.
    part_filed: Vec<bool>,
    /// **Item LW1** — the shadowed parts no cell files (the complement of `part_filed`).
    part_unfiled: Vec<usize>,
    /// **Item RW1 — whether the part is in its object's shadow cells at all**
    /// (`render/particles.md` §3.6, `pipeline.md` §3.10.9 (f) 4: *"An emitter's dead slots
    /// are in no cell list"*). True for every ordinary part; an emitter object's slot is
    /// shadowed on its EMIT (`AddPartToShadowCells`) and unshadowed on its KILL
    /// (`RemovePartFromShadowCells`) — a free slot is filed nowhere and walked by nothing.
    part_shadowed: Vec<bool>,
    /// **Item FX14 — the emitter OBJECT's shadow-object entry** (`render/particles.md` §3.3
    /// step 3, §3.4.2 item 1, §3.4.3 item 2 / `[A6.reg]`): `add_particle_shadow_to_cell` files
    /// the emitter's child object in its cell's `shadow_object_list`, separate from its live
    /// particles' shadow-part entries, from its creation until it leaves the world. Per LAND
    /// cell, the `PARTICLE_EMITTER_PS` objects filed there — what [`Self::update_degrades_where`]
    /// measures in an in-view cell (`UpdateObjCell`, W7) whether or not a particle is live.
    objects_by_land: HashMap<u32, Vec<usize>>,
    /// **Item FX14** — the same, per INTERIOR cell (`cell & 0xFFFF >= 0x100`).
    objects_by_cell: HashMap<u32, Vec<usize>>,
    /// **Item FX14** — the emitter objects whose registration names no land or interior cell
    /// (the complement, as [`Self::part_unfiled`] is the parts'): measured every pass, as an
    /// unfiled part is.
    objects_unfiled: Vec<usize>,
    /// **Item RW2 — the part's frame stamp word** (`CPhysicsPart+0xDC`,
    /// `render/pipeline.md` §3.10.9 W14 (2) / W16): the [`Stamp`] frame that drew it, in the
    /// high half, and the cell whose pass drew it, in the low half — a second subset loop
    /// over the same cell re-admits the part it stamped (retail draws a part's subsets in
    /// one call). Written when the part is drawn; read by the next cell's walk.
    part_stamp: Vec<std::sync::atomic::AtomicU64>,
    /// **Item PF1** — the bytes last written to `globals[..fog]`, `globals[fog..]` and
    /// `deltas` by the per-frame writers. A write equal to what the buffer already holds is
    /// skipped; every other writer of those ranges ([`Self::set_lod_bias`], a re-created
    /// buffer) clears the shadow so the next per-frame write lands.
    last_globals: std::sync::Mutex<Vec<u8>>,
    /// Item UB1: the renderer family's one upload arena ([`crate::upload`]) — every buffer
    /// write of a renderer that has one lands in the family's one per-frame upload; `None`
    /// (a viewport, the tunnel, a probe) writes each through `queue.write_buffer` at once.
    uploads: Option<crate::upload::SharedUploads>,
    last_fog: std::sync::Mutex<Vec<u8>>,
    /// **Item CF2 — a cell's list holds each PART once** (`world/cells.md`
    /// §3.8.3: the per-cell part lists, written only when an object moves,
    /// enters or leaves): cell id → the parts ([`Self::parts`] indices)
    /// registered in it, in filing order. The draw reads each part's level
    /// word and draws that `gfxobj[]`'s subsets; a level change touches the
    /// word only. An object registered in several cells is filed under each.
    parts_by_cell: HashMap<u32, Vec<usize>>,
    /// **Item RORD2** — the content word of [`Self::parts_by_cell`]: bumped by every filing
    /// change (a part filed, unfiled, moved, regrouped, dropped dead or renumbered), never by
    /// the in-place sort, so a holder of a room's ONE list across renderers
    /// (`renderer::EnvHold`) patches it only after a filing change.
    cell_filing_gen: u32,
    /// **Item CMPFIX1** — the renumber epoch: bumped by every [`Self::compact`], which renumbers
    /// every slot and part. A list kept across frames by part number (`renderer::MergedCell`,
    /// `renderer::EnvHold`) rebuilds from its cell's current filing when this moved, before it
    /// is read; a content word ([`Self::land_list_gen`], [`Self::cell_filing_gen`]) cannot say
    /// it, since a list whose parts all survived keeps its length.
    renumber_epoch: u32,
    /// LAND cell → the landscape OBJECT parts registered in it, and the
    /// building SHELL parts registered in it (`world/portals.md` §4.3.2(g)'s
    /// `DrawObjCell` / `DrawBuilding`) — [`Self::parts`] indices. **Item RR1:** the object
    /// lists are slots ([`CellLists`]), so the draw walk reaches a cell's list by index.
    parts_by_land: CellLists,
    shell_parts_by_land: CellLists,
    /// Landscape parts that carry no land registration at all — counted
    /// ([`StaticsRenderer::unregistered`]) and DRAWN BY NOTHING: **item RR1**
    /// (`render/pipeline.md` §3.10.9 (g), A·R457) — a part reaches the device only through
    /// a cell's lists, so a part here is a FILING defect, fixed where it is filed.
    unregistered_parts: Vec<usize>,
    /// Each item slot's [`DrawItem::cone`] and [`DrawItem::player`].
    item_cone: Vec<Option<([f32; 3], f32)>>,
    /// Each item slot's [`DrawItem::shell_sphere`] (item PF5).
    item_shell_sphere: Vec<Option<([f32; 3], f32)>>,
    item_player: Vec<bool>,
    /// Each item slot's [`DrawItem::sort_center`] (mesh space).
    item_sort: Vec<[f32; 3]>,
    /// Each item slot's [`DrawItem::object_origin`] as uploaded, and where the
    /// pose writers have since moved it (`set_object_delta`).
    item_origin_base: Vec<Vec3>,
    item_origin: std::sync::Mutex<Vec<Vec3>>,
    /// `Render::viewer_pos` for this frame ([`Self::set_viewer`]) — what the
    /// per-cell part sort measures from (`world/envcell.md` §3.13.2.1).
    viewer: std::sync::Mutex<Option<Position>>,
    /// Each item slot's CURRENT model matrix — the uploaded one, then whatever
    /// the three pose writers last wrote — so the cone is tested where the
    /// part now stands.
    item_model: std::sync::Mutex<Vec<Mat4>>,
    /// The PLAYER's registration this frame (`collision.md` §3.8.1(h) point
    /// 6): its object slot and the cells that draw it, replacing the uploaded
    /// item cells. `None` until the caller has one.
    player_cells: std::sync::Mutex<Option<(usize, Vec<u32>)>>,
    /// The player's CHILDREN (its wielded items' instance indices): their
    /// registration is the parent's live one — `collision.md` §3.8.1(h) point 6
    /// replaces the registration wholesale on every accepted move, and
    /// `animation.md` §3.14 has `add_shadows_to_cells` / `remove_shadows_from_cells`
    /// "recurse with the parent's CELLARRAY", so a wielded item's parts sit in
    /// exactly the cells its wielder's do. They keep the frame stamp (drawn
    /// once, §5.6.2(d)); only the player's own parts are exempt.
    player_children: std::sync::Mutex<Vec<usize>>,
    /// A measurement knob (`acre::worldframe::WorldGpu::dynamics_unclipped`):
    /// object parts are drawn without the per-view region test and without
    /// the frame stamp, once per held cell.
    objects_unregioned: bool,
    /// Item DO1's submission trace, armed by [`Self::set_trace`]. `trace_on`
    /// is read once per draw and is false in production, so the mutex is never
    /// taken on a live frame; `trace_cell` / `trace_deferred` are what the
    /// recorders mark their current pass with, so a [`Submit`] can name the
    /// cell that drew it without the draw list carrying one.
    trace_on: std::sync::atomic::AtomicBool,
    trace: std::sync::Mutex<Vec<Submit>>,
    trace_cell: std::sync::atomic::AtomicU32,
    trace_deferred: std::sync::atomic::AtomicBool,
    trace_group: std::sync::atomic::AtomicU8,
    /// **Item HH10** — `add_scene`'s time since the last take, ms:
    /// `(mesh keys + uploads, materials, items)`.
    add_scene_timing: std::cell::Cell<(f64, f64, f64)>,
    /// **Item SC1** — the scissor the renderer last set on the pass, for
    /// [`Submit::scissor`]. Every record arm sets its own before it submits.
    trace_scissor: std::sync::Mutex<(u32, u32, u32, u32)>,
    /// **Item SC1** — the record arm about to submit, for [`Submit::site`].
    trace_site: std::sync::atomic::AtomicU8,
    /// **Item SC2's sabotage knob** — the pre-SC2 discriminator: a slot is
    /// cell geometry because it carries no drawing sphere (`item_cone`), not
    /// because of what it is (`item_room`). `envcell.md` §3.11.3 (A·R202):
    /// *"'this slot has no sphere' is not a legal test for cell geometry"*.
    /// Production never sets it; `parity part-origin` does.
    objects_by_cone_pre_sc2: bool,
    /// **Item SC2** — `material.md` §3.6's `FlushAlphaList` calls the outdoor
    /// interleave made on this renderer's behalf, one [`FlushEvent`] each,
    /// recorded only while [`Self::set_trace`] is on.
    flush_trace: std::sync::Mutex<Vec<FlushEvent>>,
    /// This frame's portal clip (`world/portals.md` 5.6). `None` draws
    /// everything in list order, which is every outdoor frame and every frame
    /// before B.7.
    clip: Option<CellClip>,
    /// The framebuffer rect the 3-D viewport occupies -- the one rect every
    /// clipped group draws under (item PV1) -- set with the clip.
    clip_base: (u32, u32, u32, u32),

    // ---- HH1b: the construction state, kept so an object can be ADDED to or
    // REMOVED from this renderer without rebuilding it. `new` fills these; the
    // incremental methods extend them. None of it changes what `new` produces.
    //
    // [DERIVED — platform] the incremental add/remove of items into this ONE
    // merged renderer — the slots' CPU words, which grow (item MM6: no slot has
    // device words; a draw carries its own, `FrameItems`), a dead-slot MASK
    // compacted IN PLACE when half the slots are dead (`compact`: a removed
    // object's slots draw nothing until then), the per-Draw clip flag, each
    // mesh RECORD's one device pair shared by every object and renderer (MM6,
    // `world/memory.md` S11.1 D1) and one device texture per surface record
    // (`Material::record`) — is this
    // client's mapping of retail's per-object create/delete
    // (`world/objects.md`) and of a landblock's statics entering/leaving with
    // its block (`world/cells.md` §3.8 step 4, HH3c); retail keeps no merged
    // list. Wrong → `cargo xtask hh1b-probe` reddens, because batch !=
    // incremental is a pixel difference and a removed slot that still draws is
    // an added object; `cargo xtask hh3c-invariant` reddens when a shifted,
    // compacted landscape differs from a fresh compose.
    /// The shared pipeline family (HH2) and target format — an added object's
    /// pipelines and bind groups are built from these.
    fam: std::sync::Arc<StaticsFamily>,
    format: wgpu::TextureFormat,
    /// The 1×1 white view a Solid material samples (`new`'s `white`), kept so
    /// an added solid material need not re-upload it.
    white_view: wgpu::TextureView,
    /// The textures, one per distinct surface record (HH3c) — an added material whose
    /// [`Material::record`] is already here reuses its slot. Item MM2: each holds the CPU
    /// copy and makes its device copy at first draw ([`MatTex`]).
    material_views: Vec<Option<MatTex>>,
    /// **Item MM2** — the device and queue a first draw makes a device copy on
    /// (`ImgTex::GetD3DTexture`, `memory.md` §3.1 step 6).
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// **Item MM2** — S9's clock: (`Timer` local time, the device frame stamp), set once a
    /// frame before the draw ([`Self::set_use_clock`]); every use stamps a texture with it.
    use_clock: (f64, u64),
    /// Surface record DID → index into [`Self::material_views`].
    mat_view_ids: HashMap<u32, usize>,
    /// `(gfx, burn key)` → index into [`Self::meshes`]: an added mesh dedups to
    /// the same GPU record `world/objects.md` shares across objects.
    mesh_ids: HashMap<(u32, u64), usize>,
    /// The interning tables `new` built locally, kept so an add extends them.
    pipeline_ids: HashMap<(Option<(u32, u32)>, bool), usize>,
    mat_bind_ids: HashMap<(usize, bool), usize>,
    block_ids: HashMap<u32, u32>,
    /// Each slot's CPU words ([`ItemUniform`]), at [`Self::item_stride`] — the part's
    /// material, lights and draw terms (item MM6: the device holds none of it; a draw copies
    /// them into its [`FrameItem`]). Its `model` / `rot` are the upload's; the live pose is
    /// [`Self::item_model`] / [`Self::item_rot`], and a billboard part's draw frame is
    /// [`Self::part_want`] ([`Self::drawn_pose`]).
    item_bytes: SlotBytes,
    /// **Item FPS1** — how many `Queue::write_buffer` calls this renderer has
    /// made into its per-draw words ([`FrameItems`], item MM6) since the counter was last taken.
    ///
    /// It exists because the call COUNT is the cost. On this machine one
    /// 128-byte `write_buffer` measures ~19 us however small the payload, so a
    /// path that writes one call per item SLOT costs a millisecond per fifty
    /// slots. With item HL2's 79 emitters and 475 live motes standing in the
    /// Holtburg meeting hall the pose write alone made 1,025 of them a frame.
    /// The invariant `parity emitter-writes` asserts is that the count is
    /// proportional to the number of OBJECTS written, never to the number of
    /// motes they hold.
    item_writes: std::sync::atomic::AtomicUsize,
    /// A removed slot: skipped by every record path, never drawn.
    item_dead: Vec<bool>,
    /// `CPhysicsPart::draw_state & 1` (NoDraw) per slot — a particle at
    /// translucency 1.0, a free pool slot, a culled emitter (`render/particles.md`
    /// §3.4/§3.6). Skipped exactly as a dead slot is, never recorded.
    item_nodraw: Vec<bool>,
    /// `render/material.md` §3.4's bound-material arm (A·R178): a part drawing
    /// through its private material (`CPhysicsPart::SetTranslucency`,
    /// `particles.md` §3.6) is forced to SRCALPHA/INVSRCALPHA with depth write
    /// off ONLY when its surface was not already blending or was
    /// alpha-testing; otherwise the surface's own pair stands. `Some(pipeline)`
    /// while the force stands.
    item_pipeline: Vec<Option<usize>>,
    /// Per slot, the surface's own §3.4 bind state as uploaded — what decides
    /// the arm above, and what the part returns to when it drops its private
    /// material.
    item_bind: Vec<SlotBind>,
    /// Per slot: its object carries `PARTICLE_EMITTER_PS` — an emitter's
    /// hidden object (`render/particles.md` §3.3) — so §3.13.2.1(e)'s knee is
    /// `Render::particle_distance_2dsq`, not the object one.
    item_particle: Vec<bool>,
    /// Per slot holding a part material ([`Self::set_part_material`]), the surface's own
    /// `[draw_alpha, luminosity]` it was uploaded with — what dropping the material puts
    /// back. Removed on the restore.
    part_material_orig: HashMap<usize, [f32; 2]>,
    /// Per slot whose part carries a translucency ([`Self::set_part_translucency`] with
    /// `t != 0`), the material alpha `1 − t` it holds — item CLONE1: `render/lighting.md`
    /// §3.6.10's private material takes its `Diffuse.a` only from `SetTranslucencySimple`,
    /// so [`Self::set_part_material`] writes this alpha, never over it. Removed at `t == 0`.
    part_translucency: HashMap<usize, f32>,
    /// Per OBJECT, the registration its draws are filed under: the cell tag
    /// (`DrawItem::cell`), the cells (`DrawItem::cells`) and the land cells
    /// (`DrawItem::land_cells`) — what [`Self::set_object_cells`] re-files
    /// (item HH5: a mover's registration follows it, `collision.md`
    /// §3.8.1(e)/(h)).
    filed: HashMap<usize, (u32, Vec<u32>, Vec<u32>)>,
    /// The next `DrawItem::object` index an add hands out — one past the max
    /// object already uploaded, so a fragment's objects get fresh indices.
    next_object: usize,
}

/// HH2's shared pipeline family for [`StaticsRenderer`]: the shader, the three
/// bind-group layouts, the pipeline layout, the two samplers, and one render
/// pipeline per distinct `(blend, depth_write)` state — built once per
/// `(device, target format)` and shared for the life of the device
/// (`crate::pipelines`; `render/pipeline.md` §3.7). None of it depends on the
/// scene, so a `StaticsRenderer` built at a crossing (the cells scene, the
/// dynamics list) clones these handles instead of calling
/// `create_render_pipeline` (~29 ms each).
pub(crate) struct StaticsFamily {
    shader: wgpu::ShaderModule,
    globals_layout: wgpu::BindGroupLayout,
    items_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    /// Item MM3: the two §3.4 / §3.5 samplers as their own bind groups (group 3), so a
    /// texture's bind group carries no sampler — wgpu's D3D12 backend gives every bind group
    /// that holds a sampler its own sampler-index buffer (`renderer::texture_only_layout`).
    wrap_bind: wgpu::BindGroup,
    clamp_bind: wgpu::BindGroup,
    format: wgpu::TextureFormat,
    /// Item DE1 — a `CreatureMode` viewport's family ([`StaticsRenderer::new_viewport`]): the
    /// alpha channel records COVERAGE (see [`viewport_alpha`]) instead of D3D's
    /// same-factors alpha.
    viewport: bool,
    #[allow(clippy::type_complexity)]
    pipelines: std::sync::Mutex<HashMap<(Option<(u32, u32)>, bool, bool), wgpu::RenderPipeline>>,
}

/// Item DE1 — the alpha-channel blend of a `CreatureMode` viewport's offscreen target.
///
/// Retail draws the scene straight onto the host panel's pixels (`ui/widgets.md` §4.7), so a
/// mote at alpha `a` lands as `c·a + panel·(1 − a)` and the target's alpha is never read. Ours
/// draws offscreen over a transparent clear and composites the result OVER the panel, so the
/// alpha channel has to carry what the scene COVERED: `One, OneMinusSrcAlpha` for an OVER
/// blend (coverage `a` over empty, 1 over the body); `Zero, One` for any other blend, which
/// adds colour and covers nothing. The readback un-premultiplies
/// ([`crate::headless::unpremultiply`]) so the straight-alpha composite downstream equals
/// the in-place draw.
pub fn viewport_alpha(color: (wgpu::BlendFactor, wgpu::BlendFactor)) -> wgpu::BlendComponent {
    let (src_factor, dst_factor) = if color.1 == wgpu::BlendFactor::OneMinusSrcAlpha {
        (wgpu::BlendFactor::One, wgpu::BlendFactor::OneMinusSrcAlpha)
    } else {
        (wgpu::BlendFactor::Zero, wgpu::BlendFactor::One)
    };
    wgpu::BlendComponent {
        src_factor,
        dst_factor,
        operation: wgpu::BlendOperation::Add,
    }
}

impl StaticsFamily {
    fn build(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        prefs: TexturePrefs,
        viewport: bool,
    ) -> StaticsFamily {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("statics"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader_statics.wgsl").into()),
        });

        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("statics-globals"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // Item MM6: no block-delta table — each draw's words carry its delta.
            ],
        });
        // Item DW1: the frame's words (0), the override terms (1) and the light sets (2).
        let storage = |binding: u32, size: u64| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(size),
            },
            count: None,
        };
        let items_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("statics-item"),
            // Item DW2: the frame chunk is ONE binding (its head, words and two tables).
            entries: &[storage(0, FRAME_HEAD_SIZE + FRAME_ENTRY_SIZE)],
        });
        // Item MM3: the texture in group 2, the sampler in group 3. Item DW1: the material's
        // terms beside its texture (binding 1).
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("statics-texture"),
            entries: &[
                crate::renderer::TEXTURE_SAMPLER_ENTRIES[0],
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(DRAW_TERMS_SIZE),
                    },
                    count: None,
                },
            ],
        });
        let sampler_layout = crate::renderer::sampler_only_layout(device, "statics-sampler");
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("statics"),
            bind_group_layouts: &[
                &globals_layout,
                &items_layout,
                &texture_layout,
                &sampler_layout,
            ],
            push_constant_ranges: &[],
        });
        // §3.4/§3.5: stage 0 WRAP iff the subset is stippled, else CLAMP; the
        // filtering is §3.7.1's trilinear request under the preference's
        // rewrites (`crate::sampling`, WL2).
        let sampler = |address: wgpu::AddressMode| {
            device.create_sampler(&prefs.sampler_descriptor(address, "statics"))
        };
        let sampler_bind = |s: wgpu::Sampler| {
            crate::renderer::sampler_bind_group(device, &sampler_layout, &s, "statics-sampler")
        };
        let wrap_bind = sampler_bind(sampler(wgpu::AddressMode::Repeat));
        let clamp_bind = sampler_bind(sampler(wgpu::AddressMode::ClampToEdge));
        StaticsFamily {
            shader,
            globals_layout,
            items_layout,
            texture_layout,
            layout,
            wrap_bind,
            clamp_bind,
            format: target_format,
            viewport,
            pipelines: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Item MM3: the sampler group a draw binds at group 3 — WRAP for a stippled subset, else
    /// CLAMP (§3.4 / §3.5).
    fn sampler_bind(&self, wrap: bool) -> &wgpu::BindGroup {
        if wrap {
            &self.wrap_bind
        } else {
            &self.clamp_bind
        }
    }

    /// The pipeline for one `(blend, depth_write, depth_always)` state — built
    /// once, then an `Arc`-backed clone. `render/pipeline.md` §3.4's blend
    /// dispatch; `None` blend is opaque replace. `depth_always` is the sky
    /// pass's `SetDepthBufferMode(DEPTHTEST_ALWAYS, write = false)`
    /// (`render/sky.md` §3.2); every other draw tests LESSEQUAL.
    fn pipeline(
        &self,
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        blend: Option<(wgpu::BlendFactor, wgpu::BlendFactor)>,
        depth_write: bool,
        depth_always: bool,
    ) -> wgpu::RenderPipeline {
        debug_assert_eq!(target_format, self.format, "one family per target format");
        let key = (
            blend.map(|(s, d)| (s as u32, d as u32)),
            depth_write,
            depth_always,
        );
        let viewport = self.viewport;
        let mut map = self.pipelines.lock().expect("statics pipelines poisoned");
        map.entry(key)
            .or_insert_with(|| {
                let layout = &self.layout;
                let shader = &self.shader;
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("statics"),
                    layout: Some(layout),
                    vertex: wgpu::VertexState {
                        module: shader,
                        entry_point: Some("vs_main"),
                        compilation_options: Default::default(),
                        buffers: &[wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<StaticVertex>() as u64,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &wgpu::vertex_attr_array![
                                0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Unorm8x4
                            ],
                        }],
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: shader,
                        entry_point: Some("fs_main"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: target_format,
                            // §3.4 blend dispatch; None = opaque replace.
                            blend: blend.map(|(src, dst)| wgpu::BlendState {
                                color: wgpu::BlendComponent {
                                    src_factor: src,
                                    dst_factor: dst,
                                    operation: wgpu::BlendOperation::Add,
                                },
                                alpha: if viewport {
                                    viewport_alpha((src, dst))
                                } else {
                                    wgpu::BlendComponent {
                                        src_factor: src,
                                        dst_factor: dst,
                                        operation: wgpu::BlendOperation::Add,
                                    }
                                },
                            }),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        // §4: same convention as terrain; double-sided polygons
                        // are already two explicit faces in the built mesh (§3.2).
                        front_face: wgpu::FrontFace::Ccw,
                        cull_mode: Some(wgpu::Face::Back),
                        ..Default::default()
                    },
                    depth_stencil: Some(wgpu::DepthStencilState {
                        format: DEPTH_FORMAT,
                        // §3.4 depth-write law; test stays on (§3.6) —
                        // ALWAYS inside the sky pass (`sky.md` §3.2).
                        depth_write_enabled: depth_write,
                        // **Item TP2d** — `render/material.md` §3.4 as
                        // corrected (A·R216): `zfuncVal` is not config. It is a
                        // `.data` dword seeded `2 = DEPTHTEST_LESS`, with one
                        // code reference image-wide (this bind) and no writer,
                        // and no `RenderD3D.*` key names it. So every subset
                        // `SetSurface` binds tests depth with **`D3DCMP_LESS`,
                        // strict**. The only LESSEQUAL in the world draw is the
                        // sky's restore, which the next bind overwrites — and
                        // that pass is the `Always` arm here.
                        //
                        // The consequence the spec names, and the reason this
                        // is not cosmetic: a second pass over the same geometry
                        // at the same depth must FAIL, which is what makes
                        // `Render.MultiPassAlpha`'s blended second pass paint
                        // only the fringe texels the alpha test cut (§3.6).
                        depth_compare: if depth_always {
                            wgpu::CompareFunction::Always
                        } else {
                            wgpu::CompareFunction::Less
                        },
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: Default::default(),
                    multiview: None,
                    cache: None,
                })
            })
            .clone()
    }
}

/// The one [`StaticsFamily`] for `(device, format)` (HH2) — and, apart from it, the one for a
/// `CreatureMode` viewport's offscreen target (item DE1, [`viewport_alpha`]).
fn statics_family(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    prefs: TexturePrefs,
    viewport: bool,
) -> std::sync::Arc<StaticsFamily> {
    let variant = prefs.key() | (u64::from(viewport) << 32);
    crate::pipelines::family_keyed(device, format, variant, || {
        StaticsFamily::build(device, format, prefs, viewport)
    })
}

impl StaticsRenderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        scene: &StaticsScene,
    ) -> Self {
        Self::new_with(device, queue, target_format, scene, TexturePrefs::default())
    }

    /// [`Self::new`] under the player's texture preferences
    /// (`Render.TextureFiltering`, `Render.EnvironmentTextureDetail`; WL2).
    pub fn new_with(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        scene: &StaticsScene,
        prefs: TexturePrefs,
    ) -> Self {
        Self::new_inner(device, queue, target_format, scene, prefs, false, false)
    }

    /// A `CreatureMode` viewport's renderer (`ui/widgets.md` §4.7 — the paperdoll, the examine
    /// avatar, the creator view): [`Self::new_with`] whose alpha channel records coverage
    /// ([`viewport_alpha`], item DE1), for a capture composited OVER its host panel.
    pub fn new_viewport(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        scene: &StaticsScene,
        prefs: TexturePrefs,
    ) -> Self {
        Self::new_inner(device, queue, target_format, scene, prefs, false, true)
    }

    /// The SKY PASS's renderer (`render/sky.md` §3.2): `scene` built with
    /// [`SceneParams::sky_pass`] (every subset inline), every pipeline
    /// `DEPTHTEST_ALWAYS` with no depth write, and the per-slot state
    /// [`Self::set_sky_object`] writes each frame. Built whole from the objects
    /// `GameSky` holds and never grown: a destroyed or re-made object rebuilds it.
    pub fn new_sky_pass(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        scene: &StaticsScene,
        prefs: TexturePrefs,
    ) -> Self {
        Self::new_inner(device, queue, target_format, scene, prefs, true, false)
    }

    fn new_inner(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        scene: &StaticsScene,
        prefs: TexturePrefs,
        sky_pass: bool,
        viewport: bool,
    ) -> Self {
        // HH2: the shader, layouts, samplers and pipelines are built once per
        // (device, target format, preference) and shared for the device's life
        // (`crate::pipelines`; `render/pipeline.md` §3.7's one device state, as
        // a platform mapping). A renderer built at a crossing clones the
        // handles below; only `pipeline_for` reaches a pipeline, from the cache.
        let fam = statics_family(device, target_format, prefs, viewport);
        let globals_layout = fam.globals_layout.clone();

        // One pipeline per distinct (blend, depth_write) bind state — the
        // opaque baseline plus whatever the deferred lists need (§3.4).
        let mut pipelines = Vec::new();
        let mut pipeline_ids: HashMap<(Option<(u32, u32)>, bool), usize> = HashMap::new();
        let mut pipeline_for = |blend: Option<(wgpu::BlendFactor, wgpu::BlendFactor)>,
                                depth_write: bool| {
            // `sky.md` §3.2: inside the sky pass nothing writes depth.
            let depth_write = depth_write && !sky_pass;
            let key = (blend.map(|(s, d)| (s as u32, d as u32)), depth_write);
            if let Some(&i) = pipeline_ids.get(&key) {
                return i;
            }
            let pipeline = fam.pipeline(device, target_format, blend, depth_write, sky_pass);
            pipelines.push(pipeline);
            let i = pipelines.len() - 1;
            pipeline_ids.insert(key, i);
            i
        };

        // §3.4/§3.7 samplers (WRAP iff stippled, else CLAMP; linear
        // min/mag, point mip) come from the shared family (HH2).

        // Textures: one per textured material; solids share a 1×1 white.
        let white = RgbaImage {
            width: 1,
            height: 1,
            data: vec![0xFF; 4],
        };

        // HH3c: one texture per surface RECORD (`Material::record`,
        // `world/objects.md` §3.8) — a surface two objects (two landblocks)
        // name is uploaded once; `mat_remap[i]` is this scene's material `i`
        // in `views`. `add_scene` interns the same way, so the batch and the
        // incremental paths reference the same views.
        // Item MM2: the 1×1 white first — a solid material's slot shares it.
        let white_view = upload_rgba(device, queue, &TexBits::Expanded(white), 0);
        let mut views: Vec<MatTex> = Vec::new();
        let mut mat_view_ids: HashMap<u32, usize> = HashMap::new();
        let mut mat_remap: Vec<usize> = Vec::with_capacity(scene.materials.len());
        for m in &scene.materials {
            if let Some(&i) = m.record.and_then(|d| mat_view_ids.get(&d.raw())) {
                mat_remap.push(i);
                continue;
            }
            // Item MM2 — `memory.md` §3.1 step 6: no device copy here; the first draw makes it.
            views.push(match &m.kind {
                MaterialKind::Textured { bits, .. } => MatTex::texture(bits),
                MaterialKind::Solid { .. } => MatTex::white(&white_view),
            });
            let i = views.len() - 1;
            if let Some(d) = m.record {
                mat_view_ids.insert(d.raw(), i);
            }
            mat_remap.push(i);
        }
        // HH1b: the white view is kept for an added Solid material.

        // Meshes, deduped by record (`world/objects.md`: one built mesh per
        // GfxObj, shared across objects) — so the batch `new` and an
        // incremental `add_scene` reference the SAME records and the equivalence
        // pin holds. `mesh_remap[i]` is this scene's mesh `i` in `meshes`.
        // Item MM6: each is its record's ONE device pair (S11.1 D1, [`record_mesh`]); item
        // MR1: a dead record's pair went in its destroy ([`release_mesh_record`]).
        let mut meshes: Vec<Arc<GpuMesh>> = Vec::new();
        let mut mesh_ids: HashMap<(u32, u64), usize> = HashMap::new();
        let mesh_remap: Vec<usize> = scene
            .meshes
            .iter()
            .map(|m| {
                let key = mesh_key(m);
                match mesh_ids.get(&key) {
                    Some(&i) => i,
                    None => {
                        meshes.push(record_mesh(device, m));
                        let i = meshes.len() - 1;
                        mesh_ids.insert(key, i);
                        i
                    }
                }
            })
            .collect();

        let mut material_binds = Vec::new();
        let mut mat_bind_ids: HashMap<(usize, bool), usize> = HashMap::new();
        let mut mat_bind_for = |mat: usize, wrap: bool, terms: DrawTerms| {
            if let Some(&i) = mat_bind_ids.get(&(mat, wrap)) {
                return i;
            }
            // Item MM2: made at the first draw that binds it ([`Self::material_bind`]).
            material_binds.push(MatBind::new(mat, wrap, terms));
            let i = material_binds.len() - 1;
            mat_bind_ids.insert((mat, wrap), i);
            i
        };

        // Each slot's CPU words, [`ITEM_STRIDE`] apart (item MM6: none of it on the device; a
        // draw copies them into this frame's per-draw words).
        let stride = ITEM_STRIDE;
        let total_items = scene.opaque.len() + scene.clip.len() + scene.alpha.len();
        let mut item_bytes = vec![0u8; (stride * total_items.max(1) as u64) as usize];
        let mut opaque = Vec::with_capacity(scene.opaque.len());
        let mut deferred = Vec::with_capacity(scene.clip.len() + scene.alpha.len());
        let mut filed: HashMap<usize, (u32, Vec<u32>, Vec<u32>)> = HashMap::new();
        // §3.6 order: opaque inline, then the clip list, then the alpha
        // list — each in insertion order, no sort.
        let clip_end = scene.opaque.len() + scene.clip.len();
        let lists: [(&[DrawItem], bool); 3] = [
            (&scene.opaque, false),
            (&scene.clip, true),
            (&scene.alpha, true),
        ];
        let mut slot = 0u64;
        let mut item_parts = Vec::with_capacity(total_items);
        let mut item_object = Vec::with_capacity(total_items);
        let mut item_base = Vec::with_capacity(total_items);
        let mut item_degrade = Vec::with_capacity(total_items);
        let mut item_bind: Vec<SlotBind> = Vec::with_capacity(total_items);
        let mut item_block = Vec::with_capacity(total_items);
        let mut item_cone = Vec::with_capacity(total_items);
        let mut item_pick = Vec::with_capacity(total_items);
        let mut item_shell_sphere = Vec::with_capacity(total_items);
        let mut item_player = Vec::with_capacity(total_items);
        let mut item_sort = Vec::with_capacity(total_items);
        let mut item_origin = Vec::with_capacity(total_items);
        let mut item_model = Vec::with_capacity(total_items);
        let mut item_level = Vec::with_capacity(total_items);
        let mut item_mode = Vec::with_capacity(total_items);
        let mut item_frame = Vec::with_capacity(total_items);
        let mut item_rot = Vec::with_capacity(total_items);
        let mut item_scale = Vec::with_capacity(total_items);
        let mut item_shell = Vec::with_capacity(total_items);
        let mut item_room = Vec::with_capacity(total_items);
        let mut item_lit_object = Vec::with_capacity(total_items);
        // `sky.md` §3.6.1: each slot's own surface terms and GfxObj, which a
        // sky-pass renderer's per-frame writes start from.
        let mut sky_surface: Vec<[f32; 2]> = Vec::with_capacity(total_items);
        // The block table: every landblock an item or a light is measured
        // from, interned by its high word. The delta buffer is indexed by it.
        let mut blocks: Vec<u32> = Vec::new();
        let mut block_ids: HashMap<u32, u32> = HashMap::new();
        let mut block_index = |cell: u32| -> u32 {
            *block_ids.entry(cell >> 16).or_insert_with(|| {
                blocks.push(cell);
                (blocks.len() - 1) as u32
            })
        };
        for (list, is_deferred) in lists {
            for item in list {
                filed
                    .entry(item.object)
                    .or_insert_with(|| (item.cell, item.cells.clone(), item.land_cells.clone()));
                item_parts.push(item.part);
                item_object.push(item.object);
                item_base.push((item.model, item.rot));
                item_degrade.push(item.degrade.clone());
                item_block.push(item.block);
                item_cone.push(item.cone);
                item_pick.push(item.pick.clone());
                item_shell_sphere.push(item.shell_sphere);
                item_player.push(item.player);
                item_sort.push(item.sort_center);
                item_origin.push(Vec3::from(item.object_origin));
                item_model.push(item.model);
                item_level.push(item.level);
                item_mode.push(item.mode);
                item_frame.push(item.frame);
                item_rot.push(item.rot);
                item_scale.push(item.scale);
                item_shell.push(item.shell);
                item_room.push(item.light_mode == LightMode::CellGeometry || item.shell);
                item_lit_object.push(item.light_mode == LightMode::IndoorObject && !item.shell);
                // The magnitude invariant on the upload path: a block-local
                // translation is bounded by the block, and an absolute is not.
                space::check_render_coord(item.model.w_axis.truncate().to_array());
                let mut light_block = [[0u32; 4]; 2];
                for (i, l) in item.lights.iter().take(8).enumerate() {
                    light_block[i / 4][i % 4] = block_index(l.cell);
                }
                let m = &scene.materials[item.material];
                let bs = m.bind_state(item.force_alpha);
                sky_surface.push([m.luminosity, f32::from(bs.draw_alpha) / 255.0]);
                item_bind.push(SlotBind::of(&bs));
                let color = match m.kind {
                    MaterialKind::Solid { color } => [
                        unorm8((color >> 16) as u8),
                        unorm8((color >> 8) as u8),
                        unorm8(color as u8),
                        1.0,
                    ],
                    MaterialKind::Textured { .. } => [1.0; 4],
                };
                let u = ItemUniform {
                    model: item.model.to_cols_array(),
                    rot: item.rot.to_cols_array(),
                    color,
                    params: [
                        bs.alpha_test_ref.map_or(-1.0, |r| f32::from(r) / 255.0),
                        f32::from(bs.draw_alpha) / 255.0,
                        m.luminosity,
                        m.diffuse,
                    ],
                    light_pos: light_slots(&item.lights).0,
                    light_color: light_slots(&item.lights).1,
                    mode: [
                        f32::from(u8::from(item.light_mode == LightMode::CellGeometry)),
                        // `lighting.md` §3.8.4: `SetSurface` draws an additive
                        // surface with fog off.
                        f32::from(u8::from(m.type_bits & ac_dat::surface::TYPE_ADDITIVE != 0)),
                        0.0,
                        0.0,
                    ],
                    block: [block_index(item.block), 0, 0, 0],
                    light_block,
                    sky: [0.0, 1.0, 0.0, 0.0],
                };
                let off = slot * stride;
                item_bytes[off as usize..off as usize + std::mem::size_of::<ItemUniform>()]
                    .copy_from_slice(bytemuck::bytes_of(&u));
                slot += 1;
                let draw = Draw {
                    pipeline: pipeline_for(bs.blend, bs.depth_write),
                    mesh: mesh_remap[item.mesh],
                    window: item.window,
                    range: item.indices.clone(),
                    mat_bind: mat_bind_for(mat_remap[item.material], item.stippled, u.terms()),
                    slot: item_parts.len() - 1,
                    clip: is_deferred && (item_parts.len() - 1) < clip_end,
                };
                // Item CF2: the cell lists file PARTS ([`Self::file_parts`]).
                if is_deferred {
                    deferred.push(draw);
                } else {
                    opaque.push(draw);
                }
            }
        }

        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("statics-globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("statics-globals"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });

        let item_dead = vec![false; item_parts.len()];
        let item_nodraw = vec![false; item_parts.len()];
        let item_pipeline = vec![None; item_parts.len()];
        let item_particle = vec![false; item_parts.len()];
        let sky = sky_pass.then(|| SkyPass {
            nodraw: vec![false; sky_surface.len()],
            surface: sky_surface,
            cell_order: std::sync::Mutex::new(Vec::new()),
        });
        let block_free = vec![false; blocks.len()];
        // Item TEXV1: the GfxObjs the scene's meshes hold, counted once here.
        let mut gfx_held: HashMap<DataId, u32> = HashMap::new();
        for m in &meshes {
            *gfx_held.entry(m.gfx).or_default() += 1;
        }
        let mut r = Self {
            sky,
            prefs,
            pipelines,
            globals,
            globals_bind,
            frame_viewer: std::sync::Mutex::new(None),
            blocks,
            block_free,
            frame: std::sync::Mutex::new(FrameItems::default()),
            material_binds: material_binds.into_iter().map(Some).collect(),
            meshes: meshes.into_iter().map(Some).collect(),
            gfx_held,
            uv: std::sync::Mutex::new(HashMap::new()),
            mesh_free: Vec::new(),
            view_free: Vec::new(),
            bind_free: Vec::new(),
            device_freed: (0, 0, 0),
            opaque,
            deferred,
            item_stride: stride,
            part_cypt: Vec::new(),
            part_want: Vec::new(),
            obj_measure: Vec::new(),
            degrade_gen: 0,
            degrade_cell: Vec::new(),
            degrade_env_at: Vec::new(),
            degrade_env_parts: Vec::new(),
            item_level,
            parts: Vec::new(),
            item_pe: Vec::new(),
            part_level: Vec::new(),
            part_null: Vec::new(),
            item_mode,
            item_frame: std::sync::Mutex::new(item_frame),
            item_rot: std::sync::Mutex::new(item_rot),
            item_scale,
            item_shell,
            item_room,
            item_lit_object,
            window_open: std::sync::atomic::AtomicBool::new(false),
            lod: LodFrame::default(),
            lit_drawn: std::sync::Mutex::new((Vec::new(), Vec::new())),
            land_views: std::sync::Mutex::new((0, Vec::new())),
            selection: std::sync::Mutex::new(Selection::default()),
            item_pick,
            degrade_gate: Vec::new(),
            degrade_admitted: Vec::new(),
            degrade_gated: false,
            part_filed: Vec::new(),
            part_unfiled: Vec::new(),
            part_shadowed: Vec::new(),
            objects_by_land: HashMap::new(),
            objects_by_cell: HashMap::new(),
            objects_unfiled: Vec::new(),
            part_stamp: Vec::new(),
            last_globals: std::sync::Mutex::new(Vec::new()),
            uploads: None,
            last_fog: std::sync::Mutex::new(Vec::new()),
            item_parts,
            item_object,
            item_slots_of: HashMap::new(),
            item_base,
            item_degrade,
            item_block,
            parts_by_cell: HashMap::new(),
            cell_filing_gen: 0,
            renumber_epoch: 0,
            parts_by_land: CellLists::default(),
            shell_parts_by_land: CellLists::default(),
            unregistered_parts: Vec::new(),
            item_cone,
            item_shell_sphere,
            item_player,
            item_sort,
            item_origin_base: item_origin.clone(),
            item_origin: std::sync::Mutex::new(item_origin),
            viewer: std::sync::Mutex::new(None),
            item_model: std::sync::Mutex::new(item_model),
            player_cells: std::sync::Mutex::new(None),
            player_children: std::sync::Mutex::new(Vec::new()),
            objects_unregioned: false,
            trace_on: std::sync::atomic::AtomicBool::new(false),
            trace: std::sync::Mutex::new(Vec::new()),
            trace_cell: std::sync::atomic::AtomicU32::new(NO_CELL),
            trace_deferred: std::sync::atomic::AtomicBool::new(false),
            trace_group: std::sync::atomic::AtomicU8::new(0),
            add_scene_timing: std::cell::Cell::new((0.0, 0.0, 0.0)),
            trace_scissor: std::sync::Mutex::new((0, 0, 0, 0)),
            trace_site: std::sync::atomic::AtomicU8::new(0),
            objects_by_cone_pre_sc2: false,
            flush_trace: std::sync::Mutex::new(Vec::new()),
            clip: None,
            clip_base: (0, 0, 0, 0),
            // HH1b construction state — see the struct fields.
            item_dead,
            item_nodraw,
            item_pipeline,
            item_bind,
            item_particle,
            part_material_orig: HashMap::new(),
            part_translucency: HashMap::new(),
            filed,
            next_object: scene.objects,
            mesh_ids,
            fam,
            format: target_format,
            white_view,
            material_views: views.into_iter().map(Some).collect(),
            device: device.clone(),
            queue: queue.clone(),
            use_clock: (0.0, 0),
            mat_view_ids,
            pipeline_ids,
            mat_bind_ids,
            block_ids,
            item_bytes: SlotBytes::new(item_bytes),
            item_writes: std::sync::atomic::AtomicUsize::new(0),
        };
        r.rebuild_slot_index();
        r.append_parts(0, 0);
        r.file_parts(0);
        r
    }

    /// **Item CF2 — file each new part ONCE per cell** (`world/cells.md`
    /// §3.8.3; `collision.md` §3.8.1(h)'s registration): parts `from..` in part
    /// order, under their object's registration ([`Self::filed`]) — the cell tag
    /// and every held cell, and the LAND cells whatever the tag (item DOOR6,
    /// `land_filing`: the static's live shadows, else the held cells that are
    /// land cells; a shell's under the shell list), or, for the landscape group
    /// (tag 0) holding none, the unregistered list.
    fn file_parts(&mut self, from: usize) {
        for pe in from..self.parts.len() {
            if self.part_shadowed[pe] {
                self.file_part(pe);
            }
        }
        let new: Vec<usize> = (from..self.parts.len()).collect();
        self.refresh_part_filed(&new);
    }

    /// Item CF2 / RW1 — one part into its object's registration ([`Self::file_parts`]'s
    /// body): the cell tag and every held cell, and the LAND cells whatever the tag (item
    /// DOOR6, `land_filing`; a shell's under the shell list), or, for the landscape group
    /// (tag 0) holding none, the unregistered list. Appended, as
    /// `add_shadows_to_cells` / `AddPartToShadowCells` append.
    fn file_part(&mut self, pe: usize) {
        let rep = self.parts[pe].rep;
        let Some((tag, cells, land)) = self.filed.get(&self.item_object[rep]).cloned() else {
            return;
        };
        // Item DOOR6: the land cells file whatever the tag (`land_filing`).
        let land = land_filing(&cells, &land);
        if land.is_empty() {
            if tag == 0 {
                self.unregistered_parts.push(pe);
            }
        } else if self.item_shell[rep] {
            for c in land {
                self.shell_parts_by_land.or_default(c).push(pe);
            }
        } else {
            for c in land {
                self.parts_by_land.or_default(c).push(pe);
            }
        }
        self.parts_by_cell.entry(tag).or_default().push(pe);
        for c in cells {
            if c != tag {
                self.parts_by_cell.entry(c).or_default().push(pe);
            }
        }
        self.bump_cell_filing();
    }

    /// **Item RW1** — one part out of every list its object's registration put it in
    /// (`RemovePartFromShadowCells`); the inverse of [`Self::file_part`].
    fn unfile_part(&mut self, pe: usize) {
        let rep = self.parts[pe].rep;
        let Some((tag, cells, land)) = self.filed.get(&self.item_object[rep]).cloned() else {
            return;
        };
        let drop_from = |m: &mut HashMap<u32, Vec<usize>>, c: u32| {
            if let Some(v) = m.get_mut(&c) {
                v.retain(|p| *p != pe);
                if v.is_empty() {
                    m.remove(&c);
                }
            }
        };
        let land = land_filing(&cells, &land);
        if land.is_empty() && tag == 0 {
            self.unregistered_parts.retain(|p| *p != pe);
        }
        for c in land {
            self.parts_by_land.retain_in(c, |p| *p != pe);
            self.shell_parts_by_land.retain_in(c, |p| *p != pe);
        }
        drop_from(&mut self.parts_by_cell, tag);
        for c in cells {
            drop_from(&mut self.parts_by_cell, c);
        }
        self.bump_cell_filing();
    }

    /// **Item RW1** — `part_filed` / `part_unfiled` for exactly `pes`, from each part's own
    /// registration (a land cell's list, or an interior cell's — the outdoor cells filed
    /// `by_cell` do not count, as LW1 read the maps): the patch every filing change makes for
    /// the parts it moved. An unshadowed or dead part is in neither.
    fn refresh_part_filed(&mut self, pes: &[usize]) {
        if self.part_filed.len() < self.parts.len() {
            self.part_filed.resize(self.parts.len(), false);
        }
        for &pe in pes {
            let rep = self.parts[pe].rep;
            let dead = self.item_dead[rep];
            let filed = self.part_shadowed[pe]
                && !dead
                && self
                    .filed
                    .get(&self.item_object[rep])
                    .is_some_and(|(tag, cells, land)| {
                        let interior = |c: u32| c & 0xFFFF >= 0x100;
                        // Item DOOR6: a land list holds it whatever the tag (`land_filing`).
                        !land_filing(cells, land).is_empty()
                            || interior(*tag)
                            || cells.iter().any(|&c| interior(c))
                    });
            self.part_filed[pe] = filed;
            let unfiled = !filed && !dead && self.part_shadowed[pe];
            match (unfiled, self.part_unfiled.iter().position(|&p| p == pe)) {
                (true, None) => self.part_unfiled.push(pe),
                (false, Some(i)) => {
                    self.part_unfiled.swap_remove(i);
                }
                _ => {}
            }
        }
    }

    /// The object's part (`part` = its index in the object) as a [`PartEntry`] index.
    fn pe_of(&self, object: usize, part: usize) -> Option<usize> {
        self.slots_of(object)
            .iter()
            .find(|&&s| !self.item_dead[s] && self.item_parts[s] == part)
            .map(|&s| self.item_pe[s])
    }

    /// **Item RW1 — `AddPartToShadowCells` / `RemovePartFromShadowCells`**
    /// (`render/particles.md` §3.4 / §3.6; `pipeline.md` §3.10.9 (f) 1 + 4): one part of
    /// `object` enters (`on`) or leaves its object's shadow cells — an emitter's particle slot
    /// on its emit, on its kill. Nothing else moves. Answers whether the part changed.
    pub fn set_part_shadowed(&mut self, object: usize, part: usize, on: bool) -> bool {
        let Some(pe) = self.pe_of(object, part) else {
            return false;
        };
        if self.part_shadowed[pe] == on {
            return false;
        }
        if on {
            self.part_shadowed[pe] = true;
            self.file_part(pe);
        } else {
            self.unfile_part(pe);
            self.part_shadowed[pe] = false;
        }
        self.refresh_part_filed(&[pe]);
        true
    }

    /// **Item RW1** — every part of `object` out of the shadow cells (an emitter object at
    /// upload: `makeParticleObject`'s slots are all null until an emit fills one).
    pub fn unshadow_object_parts(&mut self, object: usize) {
        for pe in self.parts_of(object) {
            if self.part_shadowed[pe] {
                self.unfile_part(pe);
                self.part_shadowed[pe] = false;
            }
        }
        let pes = self.parts_of(object);
        self.refresh_part_filed(&pes);
    }

    /// **Item FX14** — the first live slot of `object` when it carries `PARTICLE_EMITTER_PS`
    /// (an emitter's child object, `render/particles.md` §3.3 step 2); `None` otherwise.
    fn emitter_rep(&self, object: usize) -> Option<usize> {
        self.item_slots_of
            .get(&object)?
            .iter()
            .copied()
            .find(|&s| !self.item_dead[s])
            .filter(|&s| self.item_particle[s])
    }

    /// **Item FX14 — `add_particle_shadow_to_cell`'s `CObjCell::add_shadow_object`**
    /// (`render/particles.md` §3.3 step 3, §3.4.3 `[A6.reg]`): the emitter OBJECT into the
    /// object list of the cell(s) its registration ([`Self::filed`]) names — the same cells its
    /// particles' shadow parts are filed under ([`Self::file_part`]) — independent of whether
    /// any particle is live. A non-emitter object is not filed here (its parts carry it).
    fn file_emitter_object(&mut self, object: usize) {
        self.unfile_emitter_object(object);
        if self.emitter_rep(object).is_none() {
            return;
        }
        let Some((tag, cells, land)) = self.filed.get(&object).cloned() else {
            return;
        };
        let land: Vec<u32> = if tag != 0 {
            Vec::new()
        } else if land.is_empty() {
            cells.iter().copied().filter(|c| is_land_cell(*c)).collect()
        } else {
            land
        };
        let mut interior: Vec<u32> = std::iter::once(tag)
            .chain(cells.iter().copied())
            .filter(|c| c & 0xFFFF >= 0x100)
            .collect();
        interior.dedup();
        if land.is_empty() && interior.is_empty() {
            self.objects_unfiled.push(object);
            return;
        }
        for c in land {
            self.objects_by_land.entry(c).or_default().push(object);
        }
        for c in interior {
            self.objects_by_cell.entry(c).or_default().push(object);
        }
    }

    /// **Item FX14** — the emitter object out of every object list ([`Self::file_emitter_object`]'s
    /// inverse): before a cell change re-files it, and when it leaves the world. Reads the
    /// registration it was filed under, so it runs before [`Self::filed`] is replaced.
    fn unfile_emitter_object(&mut self, object: usize) {
        self.objects_unfiled.retain(|o| *o != object);
        let Some((tag, cells, land)) = self.filed.get(&object).cloned() else {
            return;
        };
        let drop_from = |m: &mut HashMap<u32, Vec<usize>>, c: u32| {
            if let Some(v) = m.get_mut(&c) {
                v.retain(|o| *o != object);
                if v.is_empty() {
                    m.remove(&c);
                }
            }
        };
        for c in land.iter().chain(cells.iter()) {
            drop_from(&mut self.objects_by_land, *c);
        }
        for c in std::iter::once(&tag).chain(cells.iter()) {
            drop_from(&mut self.objects_by_cell, *c);
        }
    }

    /// Item CF2: part `pe`'s subsets at `level` on one list — `gfxobj[level]`'s
    /// draws (`world/envcell.md` §3.13.3), empty past the part's last level.
    fn level_subsets(&self, pe: usize, level: usize, deferred: bool) -> &[usize] {
        self.parts[pe].levels.get(level).map_or(&[], |pl| {
            if deferred {
                &pl.deferred
            } else {
                &pl.opaque
            }
        })
    }

    /// **Item CF2 — `CPhysicsPart::Draw`'s mesh** (`world/envcell.md` §3.13.3):
    /// part `pe`'s subsets on one list at the level its `deg_level` word names
    /// ([`Self::level_in`]); none when that level names no mesh (the `return`).
    fn drawn_at(&self, pe: usize, deferred: bool) -> &[usize] {
        match self.level_in(pe, None) {
            Some(level) => self.level_subsets(pe, level, deferred),
            None => &[],
        }
    }

    /// Item CF2: how many subsets part `pe` holds, every level and list.
    fn part_draws(&self, pe: usize) -> usize {
        self.parts[pe]
            .levels
            .iter()
            .map(|pl| pl.opaque.len() + pl.deferred.len())
            .sum()
    }

    /// Item CF2: the live parts of `object`, in part order.
    fn parts_of(&self, object: usize) -> Vec<usize> {
        let mut v: Vec<usize> = self
            .slots_of(object)
            .iter()
            .filter(|&&s| !self.item_dead[s])
            .map(|&s| self.item_pe[s])
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// **Item CF2** — the [`PartEntry`]s of the draws appended at or past
    /// `(opaque_from, deferred_from)`: one per (object, part), in (object, part)
    /// order — the order the builder lays every list in (instance → part → level
    /// → subset; [`merge_scene`] shifts a later scene's objects past the
    /// earlier's) — each holding its subsets under their `gfxobj[]` level, in list
    /// order. The appended objects are new, so no earlier part gains a subset.
    fn append_parts(&mut self, opaque_from: usize, deferred_from: usize) {
        let new = self.opaque[opaque_from..]
            .iter()
            .chain(&self.deferred[deferred_from..])
            .map(|d| d.slot);
        let mut keys: Vec<(usize, usize)> = new
            .map(|s| (self.item_object[s], self.item_parts[s]))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let base = self.parts.len();
        let at: HashMap<(usize, usize), usize> = keys
            .iter()
            .enumerate()
            .map(|(k, key)| (*key, base + k))
            .collect();
        self.parts.resize(
            base + keys.len(),
            PartEntry {
                levels: Vec::new(),
                rep: usize::MAX,
            },
        );
        self.part_level.resize(self.parts.len(), 0);
        self.part_null.resize(self.parts.len(), false);
        // Item RW1: a new part is shadowed (an emitter's slots are unshadowed by its
        // caller at upload) and not yet filed.
        self.part_shadowed.resize(self.parts.len(), true);
        self.part_cypt.resize(self.parts.len(), f32::MAX);
        self.part_want.resize(self.parts.len(), None);
        self.part_stamp
            .resize_with(self.parts.len(), Default::default);
        self.part_filed.resize(self.parts.len(), false);
        self.item_pe.resize(self.item_parts.len(), usize::MAX);
        for (from, deferred) in [(opaque_from, false), (deferred_from, true)] {
            let list = if deferred {
                &self.deferred
            } else {
                &self.opaque
            };
            for (i, d) in list.iter().enumerate().skip(from) {
                let s = d.slot;
                let pe = at[&(self.item_object[s], self.item_parts[s])];
                let level = usize::from(self.item_level[s]);
                let entry = &mut self.parts[pe];
                if entry.levels.len() <= level {
                    entry.levels.resize(level + 1, PartLevel::default());
                }
                if deferred {
                    entry.levels[level].deferred.push(i);
                } else {
                    entry.levels[level].opaque.push(i);
                }
                entry.rep = entry.rep.min(s);
                self.item_pe[s] = pe;
            }
        }
    }

    /// Refill [`Self::item_slots_of`] from [`Self::item_object`]. Called at
    /// every place that changes the slot list, and nowhere else — the index is
    /// derived state and never a second source of truth.
    fn rebuild_slot_index(&mut self) {
        self.item_slots_of.clear();
        for (slot, &object) in self.item_object.iter().enumerate() {
            self.item_slots_of.entry(object).or_default().push(slot);
        }
    }

    /// **Item MM6** — the transform `slot`'s draw uses: its part's draw frame
    /// ([`Self::part_want`], `calc_draw_frame`'s billboard frame, `render/pipeline.md` §3.10.9
    /// (f) 6: *"made at draw time"*) for a billboard slot that has one, else its live physics
    /// pose. **Item RR3:** the matrix alone — no draw reads a rotation since DW1 (the shader
    /// takes the normals' from the matrix).
    fn drawn_pose(&self, slot: usize, models: &[Mat4]) -> Mat4 {
        if (2..=5).contains(&self.item_mode[slot]) {
            if let Some(w) = self.part_want.get(self.item_pe[slot]).copied().flatten() {
                return w.0;
            }
        }
        models[slot]
    }

    /// **Item RR3** — `slot`'s resolved word ([`SlotBytes`]) for its draw through bind
    /// `mat_bind`: the block row, [`SLOT_OVER`] when its terms differ from the material's
    /// (`render/pipeline.md` §3.10.9.1 CLIENT (3)), [`SLOT_LIT`] when it holds a light (CLIENT
    /// (4)). Read from the slot's words only at its first draw since they last changed.
    fn slot_word(&self, slot: usize, mat_bind: usize) -> u32 {
        let w = self.item_bytes.word(slot);
        if w != 0 {
            return w;
        }
        let own = &self.material_binds[mat_bind]
            .as_ref()
            .expect("a live draw's bind")
            .terms;
        let terms = self.item_bytes.terms(slot);
        let (pos, _, _) = self.item_bytes.lights(slot);
        let block: [u32; 4] = self
            .item_bytes
            .read(slot, std::mem::offset_of!(ItemUniform, block));
        debug_assert!(block[0] <= SLOT_BLOCK, "a block row fits the word");
        let mut w = SLOT_RESOLVED | (block[0] & SLOT_BLOCK);
        if bytemuck::bytes_of(&terms) != bytemuck::bytes_of(own) {
            w |= SLOT_OVER;
        }
        if pos.iter().any(|l| l[3] > 0.0) {
            w |= SLOT_LIT;
        }
        self.item_bytes.set_word(slot, w);
        w
    }

    /// **Item MM6 / DW1 / RR3** — one draw's 64-byte matrix: its drawn transform `model` (an
    /// alpha entry's carried copy, else [`Self::drawn_pose`]) with this frame's block delta —
    /// the row its resolved `word` names — folded into its translation (`delta + origin`, the
    /// sum the shader formed). Nothing else of the slot is read.
    fn frame_item(word: u32, deltas: &BlockFrame<'_>, model: Mat4) -> [f32; 16] {
        let d = deltas.delta(word & SLOT_BLOCK);
        let mut m = model.to_cols_array();
        // `delta + origin`: one IEEE add, the same bits in either operand order.
        for k in 0..3 {
            m[12 + k] += d[k];
        }
        m
    }

    /// Item DW1: `slot`'s light set this frame — each origin with its block's delta added,
    /// delta first — `None` when no slot holds a light (`w == 0` everywhere — the shader's "no
    /// light here"). Item RR3: reads the slot's light words only.
    fn light_set(&self, slot: usize, deltas: &BlockFrame<'_>) -> Option<LightSet> {
        let (pos, color, block) = self.item_bytes.lights(slot);
        pos.iter().any(|l| l[3] > 0.0).then(|| {
            let mut out = pos;
            for (i, lp) in out.iter_mut().enumerate() {
                let ld = deltas.delta(block[i / 4][i % 4]);
                *lp = [ld[0] + lp[0], ld[1] + lp[1], ld[2] + lp[2], lp[3]];
            }
            LightSet { pos: out, color }
        })
    }

    /// **Item MM6 — the frame's end for this renderer's per-draw words** ([`FrameItems`]):
    /// the chunks are let go (the recorded draws and the queued writes hold what they still
    /// need until the submit lands), and the next frame starts with none — nothing is sized
    /// by a past frame. [`Self::flush_draw_frames`] runs it; a renderer drawn without one (the
    /// tunnel, the doll, a headless shot) runs it once a frame before it records.
    pub fn end_frame(&self) {
        let mut f = self.frame.lock().expect("frame items");
        f.chunks.clear();
        f.spare.clear();
        f.used = 0;
        f.gen = f.gen.wrapping_add(1);
        f.lit.clear();
    }

    /// **Item UIFRAME1 — the frame's end for a Viewport scene's renderer** (`ui/widgets.md`
    /// §4.7.3: a drawn doll creates no buffer or bind group per frame; its per-draw words go
    /// into the stores it already holds). As [`Self::end_frame`], but the chunks are emptied
    /// and KEPT: the next frame's [`Self::frame_chunk`] takes them back in order (the same
    /// caps, the same draw count frame to frame), so a steady doll writes only its per-draw
    /// words. A frame that needs more than they hold makes the rest, as before.
    pub fn end_frame_reusing(&self) {
        let mut f = self.frame.lock().expect("frame items");
        let mut kept = std::mem::take(&mut f.chunks);
        kept.append(&mut f.spare);
        for c in &mut kept {
            c.terms.clear();
            c.terms_ids.clear();
            c.terms_landed = 0;
            c.sets.clear();
            c.set_ids.clear();
            c.set_users.clear();
            c.sets_landed = 0;
            c.sets_dirty.clear();
            c.entry_set.clear();
        }
        f.spare = kept;
        f.used = 0;
        f.gen = f.gen.wrapping_add(1);
        f.lit.clear();
    }

    /// Item MM6: the chunk the next entry goes in — the last one, or a new one when it is
    /// full: [`FRAME_CHUNK_MIN`] entries for the frame's first, else as many as all the
    /// frame's chunks before it (within the device's storage-binding limit).
    fn frame_chunk(&self, f: &mut FrameItems) -> usize {
        if f.chunks.last().map_or(true, |c| f.used == c.cap) {
            let before: u32 = f.chunks.iter().map(|c| c.cap).sum();
            // Item DW2: the whole chunk is one binding — the head and every entry's three rows.
            let limit = ((self.device.limits().max_storage_buffer_binding_size as u64)
                .saturating_sub(FRAME_HEAD_SIZE)
                / FRAME_ENTRY_SIZE) as u32;
            let cap = before.max(FRAME_CHUNK_MIN).min(limit.max(1));
            // Item UIFRAME1: a kept chunk of this cap is taken back as it stands (its head
            // already names its tables).
            if f.spare.first().is_some_and(|c| c.cap == cap) {
                let c = f.spare.remove(0);
                f.chunks.push(c);
                f.used = 0;
                return f.chunks.len() - 1;
            }
            let terms_at = FRAME_HEAD_SIZE + u64::from(cap) * FRAME_ITEM_SIZE;
            let sets_at = terms_at + u64::from(cap) * DRAW_TERMS_SIZE;
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("statics-frame-items"),
                size: sets_at + u64::from(cap) * LIGHT_SET_SIZE,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            // The head names the tables (in 16-byte rows); the first words continue it.
            let head = [(terms_at / 16) as u32, (sets_at / 16) as u32, 0, 0];
            crate::upload::write(
                self.uploads.as_ref(),
                &self.queue,
                &buf,
                0,
                bytemuck::bytes_of(&head),
            );
            self.item_writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("statics-frame-items"),
                layout: &self.fam.items_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buf.as_entire_binding(),
                }],
            });
            f.chunks.push(FrameChunk {
                buf,
                bind,
                cap,
                terms_at,
                sets_at,
                terms: Vec::new(),
                terms_ids: HashMap::new(),
                terms_landed: 0,
                sets: Vec::new(),
                set_ids: HashMap::new(),
                set_users: Vec::new(),
                sets_landed: 0,
                sets_dirty: Vec::new(),
                entry_set: HashMap::new(),
            });
            f.used = 0;
        }
        f.chunks.len() - 1
    }

    /// Item MM6: land `staged` — consecutive entries of chunk `at.0` from entry `at.1` — and
    /// empty it. Item DW1: and that chunk's side-table entries made since its last landing.
    fn land_frame_items(&self, f: &mut FrameItems, staged: &mut Vec<FrameItem>, at: (usize, u32)) {
        if staged.is_empty() {
            return;
        }
        crate::upload::write(
            self.uploads.as_ref(),
            &self.queue,
            &f.chunks[at.0].buf,
            FRAME_HEAD_SIZE + u64::from(at.1) * FRAME_ITEM_SIZE,
            bytemuck::cast_slice(staged),
        );
        self.item_writes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        staged.clear();
        self.land_side_tables(&mut f.chunks[at.0]);
    }

    /// Item DW1: write chunk `c`'s override terms and light sets made since it last landed, and
    /// the reused light sets rewritten since. Item DW2: into their regions of the chunk's one
    /// buffer, each run continuing its region's last (the arena lands a region as one copy).
    fn land_side_tables(&self, c: &mut FrameChunk) {
        let write = |buf: &wgpu::Buffer, at: u64, bytes: &[u8]| {
            crate::upload::write(self.uploads.as_ref(), &self.queue, buf, at, bytes);
            self.item_writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        };
        if c.terms_landed < c.terms.len() {
            write(
                &c.buf,
                c.terms_at + c.terms_landed as u64 * DRAW_TERMS_SIZE,
                bytemuck::cast_slice(&c.terms[c.terms_landed..]),
            );
            c.terms_landed = c.terms.len();
        }
        for i in std::mem::take(&mut c.sets_dirty) {
            write(
                &c.buf,
                c.sets_at + u64::from(i) * LIGHT_SET_SIZE,
                bytemuck::bytes_of(&c.sets[i as usize]),
            );
        }
        if c.sets_landed < c.sets.len() {
            write(
                &c.buf,
                c.sets_at + c.sets_landed as u64 * LIGHT_SET_SIZE,
                bytemuck::cast_slice(&c.sets[c.sets_landed..]),
            );
            c.sets_landed = c.sets.len();
        }
    }

    /// Item MM6: a lit slot whose lights were re-selected after this frame recorded it
    /// (`reselect_object_lights`, PF4): its entries this frame take the new words. **Item DW1:**
    /// each entry names the new SET (its word's set index, a 4-byte write) — interned in its chunk, the
    /// set it named released — and a set made or reused for it is written.
    fn patch_frame_lights(&self, slot: usize) {
        // The set first, with no lock held: the frame's viewer is read and let go.
        let set = self.light_set(slot, &self.block_frame());
        let mut guard = self.frame.lock().expect("frame items");
        let f = &mut *guard;
        let Some(entries) = f.lit.get(&slot).cloned() else {
            return;
        };
        let field = FRAME_ITEM_SET_AT;
        for (c, e) in entries {
            let Some(chunk) = f.chunks.get_mut(c) else {
                continue;
            };
            let old = chunk.entry_set.get(&e).copied().unwrap_or(0);
            if old != 0 {
                chunk.set_users[(old - 1) as usize] -= 1;
            }
            let new = set.map_or(0, |l| chunk.place_set(l) + 1);
            chunk.entry_set.insert(e, new);
            crate::upload::write(
                self.uploads.as_ref(),
                &self.queue,
                &chunk.buf,
                FRAME_HEAD_SIZE + u64::from(e) * FRAME_ITEM_SIZE + field,
                bytemuck::bytes_of(&new),
            );
            self.item_writes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.land_side_tables(chunk);
        }
    }

    /// **Item FPS1 — one emitter's whole frame in ONE `Queue::write_buffer`.**
    ///
    /// `App::tick_particles` used to write an emitter with
    /// `set_object_pose` + one `set_part_nodraw` and one `set_part_translucency`
    /// per live mote: for the Holtburg meeting hall's 79 emitters and 475 motes
    /// that is 1,500 calls a frame, and a `write_buffer` call costs ~19 us
    /// whatever its size. This does the same work in one walk of the object's
    /// slots and one coalesced write — an emitter's slots are appended
    /// together, so they are one run.
    ///
    /// `parts[i]` is part `i`'s `(model, rot)` (`physics/animation.md` §3.10's
    /// pose write) and `terms[i]` is `(visible, translucency)` for the same
    /// part: `render/particles.md` §3.6's per-part draw state, where a free or
    /// culled slot is NoDraw and a live one carries `1 − t`. The per-slot
    /// arithmetic is [`Self::set_part_translucency`]'s, unchanged — only the
    /// number of device calls differs. **Item MM6:** it makes none — the words are the
    /// parts' CPU state, and a draw copies them into its per-draw words.
    pub fn set_particle_object(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object: usize,
        parts: &[(Mat4, Mat4)],
        origin: [f32; 3],
        terms: &[(bool, f32)],
    ) -> usize {
        let params_at = std::mem::offset_of!(ItemUniform, params);
        // §3.4's forced pair, resolved once instead of once per mote.
        let over = self.pipeline_for(
            device,
            Some((
                wgpu::BlendFactor::SrcAlpha,
                wgpu::BlendFactor::OneMinusSrcAlpha,
            )),
            false,
        );
        let index = std::mem::take(&mut self.item_slots_of);
        let mut n = 0;
        {
            let mut models = self.item_model.lock().expect("item models");
            let mut origins = self.item_origin.lock().expect("item origins");
            for &slot in index.get(&object).map(Vec::as_slice).unwrap_or(&[]) {
                if self.item_dead[slot] {
                    continue;
                }
                let part = self.item_parts[slot];
                // ---- the pose (`set_object_pose`'s body) ----
                // Item MM6: CPU only; the draw copies it into its per-draw words.
                if let Some((model, rot)) = parts.get(part) {
                    models[slot] = *model;
                    self.note_pose(slot, *model, *rot);
                }
                origins[slot] = Vec3::from(origin);
                let p0 = slot * self.item_stride as usize + params_at;
                // ---- the draw state (`set_part_nodraw` + `set_part_translucency`) ----
                let Some(&(visible, t)) = terms.get(part) else {
                    continue;
                };
                if !visible {
                    self.item_nodraw[slot] = true;
                    n += 1;
                    continue;
                }
                let alpha = (1.0 - t).clamp(0.0, 1.0);
                let has_alpha = alpha < 1.0;
                self.item_nodraw[slot] = t >= 1.0;
                let own = self.item_bind[slot];
                let force = has_alpha
                    && material::bound_material_forces_alpha(&material::BindState {
                        blend: if own.blends {
                            Some((
                                wgpu::BlendFactor::SrcAlpha,
                                wgpu::BlendFactor::OneMinusSrcAlpha,
                            ))
                        } else {
                            None
                        },
                        alpha_test_ref: if own.tests { Some(0) } else { None },
                        depth_write: true,
                        draw_alpha: 255,
                    });
                self.item_pipeline[slot] = if force { Some(over) } else { None };
                let test = if force { -1.0 } else { own.alpha_test };
                let draw = if has_alpha { alpha } else { own.draw_alpha };
                self.item_bytes.write(p0, bytemuck::cast_slice(&[test]));
                self.item_bytes.write(p0 + 4, bytemuck::cast_slice(&[draw]));
                n += 1;
            }
        }
        self.item_slots_of = index;
        let _ = queue;
        n
    }

    /// **Item FPS1** — the `Queue::write_buffer` calls made into the item
    /// buffer since the last take, and reset. What the cost guard counts.
    pub fn take_item_writes(&self) -> usize {
        self.item_writes
            .swap(0, std::sync::atomic::Ordering::Relaxed)
    }

    /// The slots `object` owns — empty for an object this list does not hold.
    fn slots_of(&self, object: usize) -> &[usize] {
        self.item_slots_of
            .get(&object)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Append a [`StaticsScene`] to this renderer — the per-scene machinery
    /// `new` runs once, run again on a LIVE renderer so an object (a dynamic,
    /// or a landblock's statics) enters the drawn set as one instantiation
    /// instead of a rebuild (HH1b). `world/objects.md`: the built mesh is a
    /// GfxObj record shared across objects; `physics/animation.md` 3.10/3.14:
    /// each object owns its part array. The batch `new` and this add append in
    /// the same (opaque, clip, alpha) order; `material.md` 3.6's clip-then-alpha
    /// flush and `portals.md` 4.3.2's cell walk decide the DRAWN order at
    /// record time, not this layout.
    ///
    /// Append-only for now: every mesh and material is uploaded (dedup by record
    /// and slot reuse are later HH1b steps). GPU buffer growth is a PLATFORM
    /// mapping (see the derived-readings ledger, platform kind).
    ///
    /// Answers the scene's mesh remap — `remap[i]` is the renderer's record for
    /// the scene's mesh `i` — so a caller can address one mesh later (HH7's
    /// in-place room re-burn); empty when the scene had no draws.
    pub fn add_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &StaticsScene,
    ) -> Vec<usize> {
        if scene.opaque.is_empty() && scene.clip.is_empty() && scene.alpha.is_empty() {
            return Vec::new();
        }
        let ms = |t: std::time::Instant| t.elapsed().as_secs_f64() * 1000.0;
        let t_meshes = std::time::Instant::now();
        // Meshes: dedup to the SAME GPU record when an already-uploaded object
        // shares it (`world/objects.md`), else upload. `mesh_remap[i]` is the
        // renderer index for this scene's mesh `i`.
        // Item MM6: each is its record's ONE device pair (S11.1 D1, [`record_mesh`]); item
        // MR1: a dead record's pair went in its destroy ([`release_mesh_record`]).
        let mut mesh_remap: Vec<usize> = Vec::with_capacity(scene.meshes.len());
        for m in &scene.meshes {
            let key = mesh_key(m);
            let idx = match self.mesh_ids.get(&key) {
                Some(&i) => i,
                None => {
                    let i = self.alloc_mesh(record_mesh(device, m));
                    self.mesh_ids.insert(key, i);
                    i
                }
            };
            mesh_remap.push(idx);
        }
        let ms_meshes = ms(t_meshes);
        let t_materials = std::time::Instant::now();
        // Materials: one device texture per surface RECORD (HH3c, as `new`).
        let mut mat_remap: Vec<usize> = Vec::with_capacity(scene.materials.len());
        for m in &scene.materials {
            if let Some(&i) = m.record.and_then(|d| self.mat_view_ids.get(&d.raw())) {
                mat_remap.push(i);
                continue;
            }
            // Item MM2 — `memory.md` §3.1 step 6: no device copy here; the first draw makes it.
            let view = match &m.kind {
                MaterialKind::Textured { bits, .. } => MatTex::texture(bits),
                MaterialKind::Solid { .. } => MatTex::white(&self.white_view),
            };
            let i = self.alloc_view(view);
            if let Some(d) = m.record {
                self.mat_view_ids.insert(d.raw(), i);
            }
            mat_remap.push(i);
        }
        let ms_materials = ms(t_materials);
        let t_items = std::time::Instant::now();

        let object_base = self.next_object;
        self.next_object += scene.objects;
        let stride = self.item_stride;
        let clip_end = scene.opaque.len() + scene.clip.len();
        let lists: [(&[DrawItem], bool); 3] = [
            (&scene.opaque, false),
            (&scene.clip, true),
            (&scene.alpha, true),
        ];
        let mut scene_item = 0usize;
        let (opaque_from, deferred_from) = (self.opaque.len(), self.deferred.len());
        for (list, is_deferred) in lists {
            for item in list {
                let slot = self.item_parts.len();
                self.filed
                    .entry(object_base + item.object)
                    .or_insert_with(|| (item.cell, item.cells.clone(), item.land_cells.clone()));
                self.item_parts.push(item.part);
                self.item_object.push(object_base + item.object);
                // Item FPS1: the index follows the push. The slots of one
                // appended object are contiguous and ascending, so this is the
                // same list `rebuild_slot_index` would build.
                self.item_slots_of
                    .entry(object_base + item.object)
                    .or_default()
                    .push(slot);
                self.item_base.push((item.model, item.rot));
                self.item_degrade.push(item.degrade.clone());
                self.item_block.push(item.block);
                self.item_level.push(item.level);
                self.item_mode.push(item.mode);
                self.item_frame
                    .lock()
                    .expect("item frames")
                    .push(item.frame);
                self.item_rot.lock().expect("item rots").push(item.rot);
                self.item_scale.push(item.scale);
                self.item_shell.push(item.shell);
                self.item_room
                    .push(item.light_mode == LightMode::CellGeometry || item.shell);
                self.item_lit_object
                    .push(item.light_mode == LightMode::IndoorObject && !item.shell);
                self.item_dead.push(false);
                self.item_nodraw.push(false);
                self.item_pipeline.push(None);
                self.item_particle.push(false);
                self.item_cone.push(item.cone);
                self.item_pick.push(item.pick.clone());
                self.item_shell_sphere.push(item.shell_sphere);
                self.item_player.push(item.player);
                self.item_sort.push(item.sort_center);
                self.item_origin_base.push(Vec3::from(item.object_origin));
                self.item_origin
                    .lock()
                    .expect("item origins")
                    .push(Vec3::from(item.object_origin));
                self.item_model
                    .lock()
                    .expect("item models")
                    .push(item.model);
                space::check_render_coord(item.model.w_axis.truncate().to_array());
                let mut light_block = [[0u32; 4]; 2];
                for (i, l) in item.lights.iter().take(8).enumerate() {
                    light_block[i / 4][i % 4] = self.block_index(l.cell);
                }
                let m = &scene.materials[item.material];
                let bs = m.bind_state(item.force_alpha);
                self.item_bind.push(SlotBind::of(&bs));
                let color = match m.kind {
                    MaterialKind::Solid { color } => [
                        unorm8((color >> 16) as u8),
                        unorm8((color >> 8) as u8),
                        unorm8(color as u8),
                        1.0,
                    ],
                    MaterialKind::Textured { .. } => [1.0; 4],
                };
                let u = ItemUniform {
                    model: item.model.to_cols_array(),
                    rot: item.rot.to_cols_array(),
                    color,
                    params: [
                        bs.alpha_test_ref.map_or(-1.0, |r| f32::from(r) / 255.0),
                        f32::from(bs.draw_alpha) / 255.0,
                        m.luminosity,
                        m.diffuse,
                    ],
                    light_pos: light_slots(&item.lights).0,
                    light_color: light_slots(&item.lights).1,
                    mode: [
                        f32::from(u8::from(item.light_mode == LightMode::CellGeometry)),
                        // `lighting.md` §3.8.4: `SetSurface` draws an additive
                        // surface with fog off.
                        f32::from(u8::from(m.type_bits & ac_dat::surface::TYPE_ADDITIVE != 0)),
                        0.0,
                        0.0,
                    ],
                    block: [self.block_index(item.block), 0, 0, 0],
                    light_block,
                    sky: [0.0, 1.0, 0.0, 0.0],
                };
                let off = slot as u64 * stride;
                if self.item_bytes.len() < off as usize + stride as usize {
                    self.item_bytes.resize(off as usize + stride as usize);
                }
                self.item_bytes.write(off as usize, bytemuck::bytes_of(&u));
                let clip = is_deferred && scene_item < clip_end;
                scene_item += 1;
                let draw = Draw {
                    pipeline: self.pipeline_for(device, bs.blend, bs.depth_write),
                    mesh: mesh_remap[item.mesh],
                    window: item.window,
                    range: item.indices.clone(),
                    mat_bind: self.mat_bind_for(mat_remap[item.material], item.stippled, u.terms()),
                    slot,
                    clip,
                };
                // Item CF2: the cell lists file PARTS ([`Self::file_parts`]).
                if is_deferred {
                    self.deferred.push(draw);
                } else {
                    self.opaque.push(draw);
                }
            }
        }
        let parts_from = self.parts.len();
        self.append_parts(opaque_from, deferred_from);
        self.file_parts(parts_from);
        let _ = queue;
        let (a, b, c) = self.add_scene_timing.get();
        self.add_scene_timing
            .set((a + ms_meshes, b + ms_materials, c + ms(t_items)));
        mesh_remap
    }

    /// Interned block-delta slot for a cell's landblock (HH1b: same table `new`
    /// built, extended).
    fn block_index(&mut self, cell: u32) -> u32 {
        let blocks = &mut self.blocks;
        let free = &mut self.block_free;
        *self.block_ids.entry(cell >> 16).or_insert_with(|| {
            // Item DC1: a freed row first — the table stays the size of what is
            // resident, not of every block ever visited.
            if let Some(i) = free.iter().position(|f| *f) {
                free[i] = false;
                blocks[i] = cell;
                return i as u32;
            }
            blocks.push(cell);
            free.push(false);
            (blocks.len() - 1) as u32
        })
    }

    /// **Item DC1 — a departed block's row leaves with its last object.** The
    /// table interns one row per landblock any slot or light names
    /// (`camera.md` §3.13.2: the delta is `(block − viewer_block)·192`, rebuilt
    /// every frame against every row). A row no LIVE slot names — neither as its
    /// own block nor as a light's — stands for nothing drawn, and after a
    /// cross-world teleport its delta is far past ±4992 m, which
    /// [`space::check_render_coord`] rightly refuses. Run by the release
    /// ([`Self::remove_objects_batch`] / [`Self::remove_object`]), the one place a
    /// block's objects leave this list.
    fn free_unreferenced_blocks(&mut self) {
        let size = std::mem::size_of::<ItemUniform>();
        let mut used = vec![false; self.blocks.len()];
        for slot in 0..self.item_dead.len() {
            if self.item_dead[slot] {
                continue;
            }
            let off = slot * self.item_stride as usize;
            if off + size > self.item_bytes.len() {
                continue;
            }
            let u: ItemUniform = bytemuck::pod_read_unaligned(&self.item_bytes[off..off + size]);
            if let Some(f) = used.get_mut(u.block[0] as usize) {
                *f = true;
            }
            for k in 0..8 {
                if u.light_pos[k][3] != 0.0 {
                    if let Some(f) = used.get_mut(u.light_block[k / 4][k % 4] as usize) {
                        *f = true;
                    }
                }
            }
        }
        for (i, u) in used.iter().enumerate() {
            if *u || self.block_free[i] {
                continue;
            }
            let word = self.blocks[i] >> 16;
            if self.block_ids.get(&word) == Some(&(i as u32)) {
                self.block_ids.remove(&word);
            }
            self.block_free[i] = true;
        }
    }

    /// Interned pipeline for a `(blend, depth_write)` — same table `new` built.
    fn pipeline_for(
        &mut self,
        device: &wgpu::Device,
        blend: Option<(wgpu::BlendFactor, wgpu::BlendFactor)>,
        depth_write: bool,
    ) -> usize {
        let key = (blend.map(|(s, d)| (s as u32, d as u32)), depth_write);
        if let Some(&i) = self.pipeline_ids.get(&key) {
            return i;
        }
        let pipeline = self
            .fam
            .pipeline(device, self.format, blend, depth_write, false);
        self.pipelines.push(pipeline);
        let i = self.pipelines.len() - 1;
        self.pipeline_ids.insert(key, i);
        i
    }

    /// Interned material bind group for a `(material view, wrap)` — same table
    /// `new` built, extended. Item MM2: made at its first draw ([`Self::material_bind`]).
    fn mat_bind_for(&mut self, mat: usize, wrap: bool, terms: DrawTerms) -> usize {
        if let Some(&i) = self.mat_bind_ids.get(&(mat, wrap)) {
            return i;
        }
        let i = self.alloc_bind(MatBind::new(mat, wrap, terms));
        self.mat_bind_ids.insert((mat, wrap), i);
        i
    }

    /// **Item MM2 — `ImgTex::GetD3DTexture`** (`world/memory.md` §3.1 step 6, S9): the draw's
    /// texture. It stamps the texture's `m_TimeUsed` / `m_FrameUsed`; when there is no device
    /// copy (first draw, or purged by S10) it makes one from the CPU copy (M2), keeps both, and
    /// builds the bind group over it. The 32-bit level 0 a compressed copy is decoded to for
    /// the upload is dropped when the upload is made. **Item MM3:** the stamps and the device
    /// copy are the RECORD's ([`material::DeviceCopy`]) — a copy another renderer made is
    /// bound, not made again; the answer is the texture group and the wrap's sampler group.
    fn material_bind(&self, i: usize) -> (wgpu::BindGroup, &wgpu::BindGroup) {
        let b = self.material_binds[i].as_ref().expect("a live draw's bind");
        let t = self.material_views[b.mat].as_ref().expect("a live view");
        let (view, made) = match &t.src {
            None => (t.white.clone().expect("a white slot holds its view"), 0),
            Some(rec) => {
                let (now, frame) = self.use_clock;
                rec.device.stamp(now, frame);
                match rec.device.current() {
                    Some(live) => live,
                    None => {
                        // Item MM11 — a record a whole-list purge left lost is restored first:
                        // its RenderSurface re-read and its CPU copy built at the live
                        // `fCurrentTextureScale` (`dat/texture.md` §3.6.1 (j) item 5); then the
                        // device copy from it, made with no lock held and installed.
                        rec.restore_if_lost();
                        let view = match rec.bits() {
                            Some(bits) => {
                                upload_rgba(&self.device, &self.queue, &bits, rec.scale())
                            }
                            // [DERIVED — spec silent] a restore that could not re-read its record
                            // (logged by `restore_if_lost`) binds the renderer's white.
                            None => self.white_view.clone(),
                        };
                        rec.device.install(view)
                    }
                }
            }
        };
        let sampler = self.fam.sampler_bind(b.wrap);
        let mut slot = b.bind.lock().expect("material bind");
        if let Some((g, on)) = slot.as_ref() {
            if *on == made {
                return (g.clone(), sampler);
            }
        }
        // Item DW1: the material's terms, made once with the group's first build.
        let terms = b.terms_buf.get_or_init(|| {
            use wgpu::util::DeviceExt;
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("statics-material-terms"),
                    contents: bytemuck::bytes_of(&b.terms),
                    usage: wgpu::BufferUsages::UNIFORM,
                })
        });
        let g = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("statics-texture"),
            layout: &self.fam.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: terms.as_entire_binding(),
                },
            ],
        });
        *slot = Some((g.clone(), made));
        (g, sampler)
    }

    /// **Item MM2 — S9's clock for this frame** (`world/memory.md` S9 / S10): the `Timer` local
    /// time and the device frame stamp a use stamps a texture with. Set before the frame's draw.
    pub fn set_use_clock(&mut self, now: f64, frame: u64) {
        self.use_clock = (now, frame);
    }

    /// **Item MM2 — `GraphicsResource::PurgeOldResources(age)`** over this renderer's textures
    /// (`world/memory.md` S10): every device copy that is not lost (it exists), thrashable (a
    /// texture's, not the white), not used this frame (`m_FrameUsed` ≠ the frame stamp), of
    /// non-zero size, and last used MORE than `age` seconds ago is purged — the view and the
    /// bind groups over it dropped; the CPU copy stays (M2), and the next draw rebuilds it.
    /// Answers how many were purged. **Item MM3:** the copy and its stamps are the record's, so
    /// a record shared with another renderer is purged once (by whichever walks it first) and
    /// every renderer's bind groups over it go in [`Self::drop_stale_binds`].
    pub fn purge_old_resources(&mut self, age: f64) -> usize {
        let (now, frame) = self.use_clock;
        let mut purged = 0;
        for t in self.material_views.iter().flatten() {
            if let Some(rec) = &t.src {
                if rec.device.purge_if_old(now, frame, age, rec.bytes()) {
                    purged += 1;
                }
            }
        }
        self.drop_stale_binds();
        purged
    }

    /// **Item MM3** — drop every bind group built over a device copy that is no longer the
    /// record's live one (S10 purged it, possibly from another renderer's walk), so the purged
    /// copy is freed; the next draw makes the copy again and rebuilds the group.
    pub fn drop_stale_binds(&mut self) {
        for b in self.material_binds.iter_mut().flatten() {
            let slot = b.bind.get_mut().expect("material bind");
            let Some((_, on)) = slot.as_ref() else {
                continue;
            };
            let live = self.material_views[b.mat].as_ref().and_then(MatTex::live);
            if live != Some(*on) {
                *slot = None;
            }
        }
    }

    // ---- item PF8: the device slots ------------------------------------------

    fn alloc_mesh(&mut self, m: Arc<GpuMesh>) -> usize {
        *self.gfx_held.entry(m.gfx).or_default() += 1;
        match self.mesh_free.pop() {
            Some(i) => {
                self.meshes[i] = Some(m);
                i
            }
            None => {
                self.meshes.push(Some(m));
                self.meshes.len() - 1
            }
        }
    }

    fn alloc_view(&mut self, v: MatTex) -> usize {
        match self.view_free.pop() {
            Some(i) => {
                self.material_views[i] = Some(v);
                i
            }
            None => {
                self.material_views.push(Some(v));
                self.material_views.len() - 1
            }
        }
    }

    fn alloc_bind(&mut self, b: MatBind) -> usize {
        match self.bind_free.pop() {
            Some(i) => {
                self.material_binds[i] = Some(b);
                i
            }
            None => {
                self.material_binds.push(Some(b));
                self.material_binds.len() - 1
            }
        }
    }

    /// **Item PF8** — every device object no LIVE draw references any more is
    /// freed: the mesh buffers (their dedup key with them, so a later add of
    /// the same bytes uploads again), the bind groups, and the texture views
    /// no surviving bind group samples (their record key with them). Run by
    /// the removal that killed the draws ([`Self::remove_object`] /
    /// [`Self::remove_objects_batch`]). A dead slot is skipped by every
    /// recorder, so nothing freed here can be bound. Answers
    /// `(meshes, views, binds)` freed.
    /// Item TEXV1: one live mesh of `gfx` fewer.
    fn release_gfx(&mut self, gfx: DataId) {
        if let Some(n) = self.gfx_held.get_mut(&gfx) {
            *n -= 1;
            if *n == 0 {
                self.gfx_held.remove(&gfx);
            }
        }
    }

    /// **Item TEXV1** — does a live device mesh of this renderer hold GfxObj `id`? This
    /// renderer's answer to `DBCache::GetDBOCache(6)->GetIfUsing(id)` (`render/sky.md`
    /// §3.6.2: `UpdateTexVelocity` drops a registry entry whose GfxObj is not in use). One
    /// lookup, no walk.
    pub fn holds_gfx(&self, id: DataId) -> bool {
        self.gfx_held.contains_key(&id)
    }

    /// **Item TEXV1** — this frame's `m_vUVDelta` per registered GfxObj (`render/sky.md`
    /// §3.6.2: `CGfxObj::TexVelocity` wrote each registered GfxObj's constructed mesh —
    /// `m_bUseUVAnimation = true`, `m_vUVDelta = total` — once per physics frame; a mesh
    /// not named draws untranslated). Every renderer that draws GfxObj subsets takes the
    /// same list; the draw reads it per subset ([`Self::record_draw`]).
    pub fn set_uv_deltas(&self, deltas: &[(DataId, [f32; 2])]) {
        let mut uv = self.uv.lock().expect("uv deltas");
        uv.clear();
        uv.extend(deltas.iter().copied());
    }

    fn free_unreferenced_device_objects(&mut self) -> (usize, usize, usize) {
        let mut mesh_used = vec![false; self.meshes.len()];
        let mut bind_used = vec![false; self.material_binds.len()];
        for d in self.opaque.iter().chain(self.deferred.iter()) {
            if self.item_dead[d.slot] {
                continue;
            }
            mesh_used[d.mesh] = true;
            bind_used[d.mat_bind] = true;
        }
        let mut freed = (0usize, 0usize, 0usize);
        for (i, used) in mesh_used.iter().enumerate() {
            if !*used && self.meshes[i].is_some() {
                if let Some(m) = self.meshes[i].take() {
                    self.release_gfx(m.gfx);
                }
                self.mesh_ids.retain(|_, v| *v != i);
                self.mesh_free.push(i);
                freed.0 += 1;
            }
        }
        let mut view_used = vec![false; self.material_views.len()];
        for (i, used) in bind_used.iter().enumerate() {
            if !*used && self.material_binds[i].is_some() {
                self.material_binds[i] = None;
                self.mat_bind_ids.retain(|_, v| *v != i);
                self.bind_free.push(i);
                freed.2 += 1;
            }
        }
        for (mat, _) in self.mat_bind_ids.keys() {
            view_used[*mat] = true;
        }
        for (i, used) in view_used.iter().enumerate() {
            if !*used && self.material_views[i].is_some() {
                self.material_views[i] = None;
                self.mat_view_ids.retain(|_, v| *v != i);
                self.view_free.push(i);
                freed.1 += 1;
            }
        }
        self.device_freed.0 += freed.0 as u64;
        self.device_freed.1 += freed.1 as u64;
        self.device_freed.2 += freed.2 as u64;
        freed
    }

    /// The device stores' census (item PF8): live slots of the total, and
    /// how many were freed since construction — `meshes`, `views`, `binds`.
    pub fn gpu_census(&self) -> String {
        let live = |n: usize, free: usize| n - free;
        format!(
            "meshes {}/{} ({} freed), views {}/{} ({} freed), binds {}/{} ({} freed), slots {} live / {} dead",
            live(self.meshes.len(), self.mesh_free.len()),
            self.meshes.len(),
            self.device_freed.0,
            live(self.material_views.len(), self.view_free.len()),
            self.material_views.len(),
            self.device_freed.1,
            live(self.material_binds.len(), self.bind_free.len()),
            self.material_binds.len(),
            self.device_freed.2,
            self.slot_count() - self.dead_slots(),
            self.dead_slots(),
        )
    }

    /// **Item DS2** — a removed object leaves its cells' lists AT ONCE: every part of a
    /// dead object is dropped from the per-cell filing (`parts_by_land`, `shell_parts_by_land`,
    /// `parts_by_cell`, the unregistered list) the moment its object is removed, so no
    /// per-frame walk that reads those lists meets it again. `world/crossing.md` §1.4 step
    /// 10 (`release_objs` / `leave_world`: the object leaves its cell's object list) and
    /// `world/cells.md` §3.8.3 (the per-cell lists are written when an object moves,
    /// enters or LEAVES). The dead slots' device words stay until HH13d's in-place
    /// compaction reclaims them; nothing here walks them.
    fn unfile_dead(&mut self) {
        let (dead, parts) = (&self.item_dead, &self.parts);
        let keep = |p: &usize| !dead[parts[*p].rep];
        for m in [&mut self.parts_by_land, &mut self.shell_parts_by_land] {
            m.retain(|_, v| {
                v.retain(keep);
                !v.is_empty()
            });
        }
        self.parts_by_cell.retain(|_, v| {
            v.retain(keep);
            !v.is_empty()
        });
        self.cell_filing_gen = self.cell_filing_gen.wrapping_add(1);
        self.unregistered_parts.retain(keep);
        self.part_unfiled.retain(keep);
        // Item FX14: a removed object's registration is gone ([`Self::remove_object_set`]
        // drops it first) — its shadow-object entries leave with it.
        let filed = &self.filed;
        for m in [&mut self.objects_by_land, &mut self.objects_by_cell] {
            m.retain(|_, v| {
                v.retain(|o| filed.contains_key(o));
                !v.is_empty()
            });
        }
        self.objects_unfiled.retain(|o| filed.contains_key(o));
    }

    /// Remove an object's items from the drawn set — HH1b's remove half. Its
    /// slots are marked DEAD, and every record path skips a dead slot, so
    /// nothing the object drew draws (`world/objects.md`'s delete; a landblock's
    /// statics leaving with its block, `world/cells.md` §3.8 step 4). The slots
    /// are not physically removed: the caller COMPACTS with a full rebuild when
    /// too many are dead (a dead-mask, a PLATFORM mapping — a removed object's
    /// object index is never reused, so its dead slots can never share a frame
    /// stamp with a live object). Returns how many slots were marked.
    pub fn remove_object(&mut self, object: usize) -> usize {
        self.remove_object_set(std::slice::from_ref(&object))
    }

    /// **Item CR2** — the objects' slots through the per-object index (an
    /// object's own parts, never a walk of every slot in the list — 763
    /// emitter removals on one crossing frame each walked ~28,000 slots), and
    /// the unreferenced-block / device scans ONCE for the set: a leaving
    /// block's emitters go as one batch, the way `destroy_static_objects`
    /// frees them on that frame (`world/crossing.md` §1.4 step 10).
    pub fn remove_object_set(&mut self, objects: &[usize]) -> usize {
        let mut n = 0;
        let index = std::mem::take(&mut self.item_slots_of);
        for &object in objects {
            self.filed.remove(&object);
            for &slot in index.get(&object).map(Vec::as_slice).unwrap_or(&[]) {
                if !self.item_dead[slot] {
                    self.item_dead[slot] = true;
                    n += 1;
                }
            }
        }
        self.item_slots_of = index;
        if n > 0 {
            self.unfile_dead();
            self.free_unreferenced_blocks();
            self.free_unreferenced_device_objects();
        }
        n
    }

    /// [`Self::remove_object`] over a contiguous object range — one scan for a
    /// whole landblock's fragment leaving with its block (HH3c, `world/cells.md`
    /// §3.8 step 4). Returns how many slots were marked.
    pub fn remove_objects(&mut self, objects: Range<usize>) -> usize {
        self.remove_objects_batch(std::slice::from_ref(&objects))
    }

    /// [`Self::remove_objects`] for several object ranges in ONE pass over the
    /// slots (item HH10): a crossing releases 85 blocks' scenes, and one scan
    /// per block was 85 scans of every slot — proportional to the resident
    /// square, which `cells.md` §3.8.1(d) says a shift never is.
    pub fn remove_objects_batch(&mut self, ranges: &[Range<usize>]) -> usize {
        if ranges.is_empty() {
            return 0;
        }
        self.filed
            .retain(|o, _| !ranges.iter().any(|r| r.contains(o)));
        let mut n = 0;
        for slot in 0..self.item_object.len() {
            if self.item_dead[slot] {
                continue;
            }
            let o = self.item_object[slot];
            if ranges.iter().any(|r| r.contains(&o)) {
                self.item_dead[slot] = true;
                n += 1;
            }
        }
        if n > 0 {
            self.unfile_dead();
            self.free_unreferenced_blocks();
            self.free_unreferenced_device_objects();
        }
        n
    }

    /// **Item HH10** — `add_scene`'s accumulated time since the last take:
    /// `(mesh keys + uploads, materials, items)`, ms.
    pub fn take_add_scene_timing(&self) -> (f64, f64, f64) {
        self.add_scene_timing.replace((0.0, 0.0, 0.0))
    }

    /// **HH7 — a kept cell's props take the crossing's light list**
    /// (`render/lighting.md` §3.6.3; `world/objects.md` §3.8.1's `flush_cells`
    /// refill): rewrite the eight hardware-light slots — and nothing else — of
    /// every live slot whose object lies in `objects`, in the CPU mirror and on
    /// the device. `lights_of(object − objects.start, part)` answers the slot's
    /// new list, `None` to leave it. The mesh, the material and the pose are
    /// not touched (the pose writers write the device directly, so the other
    /// words of the uniform are left alone). Returns the slots rewritten.
    pub fn set_objects_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        objects: Range<usize>,
        lights_of: impl Fn(usize, usize) -> Option<Vec<BlockLight>>,
    ) -> usize {
        let mut n = 0;
        for slot in 0..self.item_object.len() {
            let o = self.item_object[slot];
            if self.item_dead[slot] || !objects.contains(&o) {
                continue;
            }
            let Some(lights) = lights_of(o - objects.start, self.item_parts[slot]) else {
                continue;
            };
            if self.write_slot_lights(queue, slot, &lights) {
                n += 1;
            }
        }
        let _ = device;
        n
    }

    /// **Item TP1e — `render/lighting.md` §3.2.1(a) step 3 + §3.6.5**: the
    /// dynamic list is rebuilt from scratch every frame (`SmartBox::set_viewer`)
    /// and `minimize_envcell_lighting` arms ALL of it, as class 2, for every
    /// cell mesh `DrawEnvCell` draws. So every live cell ROOM mesh (never a
    /// building shell — sun and ambient only, §3.4.5(c) — and never an object
    /// part) takes `select_envcell_lights(lights)` in its eight slots; a slot
    /// whose lights did not move is not written. Returns the slots rewritten.
    pub fn arm_room_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        lights: &[BlockLight],
        only: Option<&std::collections::HashSet<u32>>,
    ) -> usize {
        let armed = lighting::select_envcell_lights(lights);
        let mut n = 0;
        for slot in 0..self.item_room.len() {
            if self.item_dead[slot] || !self.item_room[slot] || self.item_shell[slot] {
                continue;
            }
            // `DrawEnvCell` arms the list for the cell it draws, and only then.
            if only.is_some_and(|c| !c.contains(&self.item_block[slot])) {
                continue;
            }
            if self.write_slot_lights(queue, slot, &armed) {
                n += 1;
            }
        }
        let _ = device;
        n
    }

    /// **Item SG1 — `render/lighting.md` §3.6.1 / §3.6.3**: `DrawMeshInternal`
    /// runs `minimize_object_lighting` per object mesh, per frame, over
    /// `world_lights` as the frame holds them — the dynamic list (rebuilt every
    /// frame, §3.2.1(a)) first, then the static list (the entered cell's visible
    /// set, §3.4.2(c)), each by §3.6.4's sphere test on the RAW falloff, eight
    /// slots. So every live object slot ([`LightMode::IndoorObject`]) takes
    /// [`object_part_lights_at`] over `params` at its CURRENT model; a slot whose
    /// words did not move is not written. Before SG1 a slot kept the lights it
    /// was expanded under: a Town Network sign created at the arrival cell
    /// (`0x00070143`, whose 40 nearest lights hold only Al-Arqas's hall lamp)
    /// stayed dark after the walk to its hall (§3.6.12(e)). Returns the slots
    /// rewritten.
    pub fn reselect_object_lights(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        params: &SceneParams<'_>,
    ) -> usize {
        // Item PF4: exactly the lit slots this frame drew (`lit_drawn`), each once — not every
        // lit slot of every resident building (§3.2.2: once per mesh drawn in the cell pass).
        // Item DOOR2: `lit_drawn` holds what a cell pass drew (any object part, §3.6.1) and
        // what a lit slot drew in its own regime; nothing else reaches it (item DOOR5: a world
        // flush entry is `Land` and selects nothing).
        let drawn = self.take_lit_drawn();
        let models: Vec<(usize, Mat4)> = {
            let m = self.item_model.lock().expect("item models");
            drawn
                .into_iter()
                .filter(|&s| s < self.item_dead.len() && !self.item_dead[s])
                .map(|s| (s, m[s]))
                .collect()
        };
        let mut n = 0;
        for (slot, m) in models {
            let lights = object_part_lights_at(
                params,
                self.item_block[slot],
                m,
                self.item_scale[slot],
                self.item_cone[slot],
            );
            if self.write_slot_lights(queue, slot, &lights) {
                n += 1;
            }
        }
        // Item PF4: this runs after recording — no re-upload here (a grow would replace the
        // buffer the recorded draws bind). Every drawn slot is already on the device, and no
        // slot is added on this path.
        let _ = device;
        n
    }

    /// Item PF5: install this frame's landscape views (see `land_views`), reusing the lists.
    pub fn set_land_views(&self, viewer_cell: u32, views: &[Vec<glam::Vec4>]) {
        let mut g = self.land_views.lock().expect("land views");
        g.0 = viewer_cell;
        g.1.resize_with(views.len(), Vec::new);
        for (dst, src) in g.1.iter_mut().zip(views) {
            dst.clear();
            dst.extend_from_slice(src);
        }
    }

    /// Item PF5 / **RW2** — `viewconeCheck` of a land-pass part's drawing sphere (the
    /// object's `cone`, or a shell's `shell_sphere`) against this frame's landscape views:
    /// §3.9.9 with `object_scale = max(sx, sy, sz)`, the centre in the viewer's block frame;
    /// any view not `OUTSIDE` accepts; no views, or a sphere-less part, accepts. On the
    /// views and matrices the caller's walk read once (item RW2: not two locks per test).
    fn sphere_in(
        &self,
        g: &(u32, Vec<Vec<glam::Vec4>>),
        models: &[Mat4],
        slot: usize,
        sphere: Option<([f32; 3], f32)>,
    ) -> bool {
        let Some((lc, lr)) = sphere else {
            return true;
        };
        if g.1.is_empty() || self.objects_unregioned {
            return true;
        }
        let m = models[slot];
        let centre = m.transform_point3(glam::Vec3::from(lc))
            + ac_types::position::get_block_offset(g.0, self.item_block[slot]);
        let s = m
            .x_axis
            .truncate()
            .length()
            .max(m.y_axis.truncate().length())
            .max(m.z_axis.truncate().length());
        g.1.iter()
            .any(|planes| convert::view_accepts(planes, centre, lr * s))
    }

    /// Item PF4: this frame's drawn lit slots, emptied (their flags cleared).
    fn take_lit_drawn(&self) -> Vec<usize> {
        let mut g = self.lit_drawn.lock().expect("lit drawn");
        let (list, flag) = &mut *g;
        for &s in list.iter() {
            if let Some(f) = flag.get_mut(s) {
                *f = false;
            }
        }
        std::mem::take(list)
    }

    /// Item PF4: forget this frame's drawn lit slots without selecting (a plan with no light
    /// lists — an offline tool — keeps the lights each object was composed under).
    pub fn clear_lit_drawn(&self) {
        let _ = self.take_lit_drawn();
    }

    /// **Item TP1e (gate read-back)** — the eight hardware-light words
    /// (`light_pos`, `light_color`) every live cell ROOM slot holds in the
    /// mirror the device is written from, beside that slot's cell.
    pub fn room_light_words(&self) -> Vec<RoomLightWords> {
        let stride = self.item_stride as usize;
        let pos_at = std::mem::offset_of!(ItemUniform, light_pos);
        let mut out = Vec::new();
        for slot in 0..self.item_room.len() {
            if self.item_dead[slot] || !self.item_room[slot] || self.item_shell[slot] {
                continue;
            }
            let off = slot * stride + pos_at;
            let pos: [[f32; 4]; 8] = bytemuck::pod_read_unaligned(&self.item_bytes[off..off + 128]);
            let color: [[f32; 4]; 8] =
                bytemuck::pod_read_unaligned(&self.item_bytes[off + 128..off + 256]);
            out.push((self.item_block[slot], pos, color));
        }
        out
    }

    /// One slot's eight hardware-light words (`light_pos`, `light_color`,
    /// `light_block`) in the slot's CPU words, and (item MM6) in any entry this frame
    /// already recorded for it. `false` — nothing written — when the words are already these.
    fn write_slot_lights(
        &mut self,
        queue: &wgpu::Queue,
        slot: usize,
        lights: &[BlockLight],
    ) -> bool {
        let stride = self.item_stride as usize;
        // `light_pos` then `light_color`, contiguous; `light_block` apart.
        let pos_at = std::mem::offset_of!(ItemUniform, light_pos);
        let pos_end = std::mem::offset_of!(ItemUniform, mode);
        let blk_at = std::mem::offset_of!(ItemUniform, light_block);
        let blk_end = std::mem::offset_of!(ItemUniform, sky);
        let (pos, color) = light_slots(lights);
        let mut block = [[0u32; 4]; 2];
        for (i, l) in lights.iter().take(8).enumerate() {
            block[i / 4][i % 4] = self.block_index(l.cell);
        }
        let off = slot * stride;
        // A slot whose eight lights did not move is not written at all.
        if self.item_bytes[off + pos_at..off + pos_at + 128] == *bytemuck::bytes_of(&pos)
            && self.item_bytes[off + pos_at + 128..off + pos_end] == *bytemuck::bytes_of(&color)
            && self.item_bytes[off + blk_at..off + blk_end] == *bytemuck::bytes_of(&block)
        {
            return false;
        }
        self.item_bytes
            .write(off + pos_at, bytemuck::bytes_of(&pos));
        self.item_bytes
            .write(off + pos_at + 128, bytemuck::bytes_of(&color));
        self.item_bytes
            .write(off + blk_at, bytemuck::bytes_of(&block));
        // Item MM6: a draw this frame already recorded takes the new words (the PF4 selection
        // runs after recording).
        self.patch_frame_lights(slot);
        let _ = queue;
        true
    }

    /// **HH7 — `render/lighting.md` §3.4's re-burn, in place**: write a room
    /// mesh's re-burned vertices over its device record (same vertex count, new
    /// diffuse), and re-key the dedup table so a later add of the OLD bytes
    /// cannot land on the rewritten record.
    ///
    /// **Item MM6:** the pair is the record's (S11.1 D1, [`record_mesh`]). Drawn by this
    /// renderer alone, it is rewritten in place and re-keyed to the new bytes; drawn by
    /// another renderer too, this one takes the pair of the new bytes and the other keeps
    /// the old.
    pub fn rewrite_mesh(&mut self, queue: &wgpu::Queue, mesh: usize, data: &MeshData) {
        let old = self.meshes[mesh].clone().expect("a live mesh");
        let mut map = mesh_records();
        let id = data.record.id();
        let in_map = map.values().flatten().any(|p| Arc::ptr_eq(&p.mesh, &old));
        // `self.meshes[mesh]`, `old`, and the registry's own.
        let unique = Arc::strong_count(&old) == 2 + usize::from(in_map);
        if unique {
            for pairs in map.values_mut() {
                pairs.retain(|p| !Arc::ptr_eq(&p.mesh, &old));
            }
            map.retain(|_, pairs| !pairs.is_empty());
        }
        let new_taken = map.get(&id).is_some_and(|v| {
            v.iter()
                .any(|p| p.device == self.device && p.key == data.key)
        });
        if unique && !new_taken {
            crate::upload::write(
                self.uploads.as_ref(),
                queue,
                &old.vertices,
                0,
                bytemuck::cast_slice(&data.vertices),
            );
            if id != 0 {
                map.entry(id).or_default().push(RecordPair {
                    device: self.device.clone(),
                    key: data.key,
                    record: data.record.clone(),
                    mesh: old,
                });
            }
        } else {
            drop(map);
            self.release_gfx(old.gfx);
            *self.gfx_held.entry(data.gfx).or_default() += 1;
            self.meshes[mesh] = Some(record_mesh(&self.device, data));
        }
        self.mesh_ids.retain(|_, v| *v != mesh);
        self.mesh_ids.insert(mesh_key(data), mesh);
    }

    /// HH7's invariant (a self-comparison, never a score): one cell's live
    /// draws in the order they record — its opaque list, then its deferred
    /// list — each as its GfxObj, its mesh bytes' hash (0 for a ROOM mesh,
    /// whose §3.4 burn a crossing may legitimately keep), its material record,
    /// its pipeline key, index range, clip and window flags, LOD facts and the
    /// uploaded item uniform with its block-table indices resolved to block
    /// ids. Index-agnostic: two renderers filled in different orders agree
    /// exactly when the cell draws the same.
    pub fn debug_cell_signature(&self, cell: u32) -> Vec<String> {
        fn fnv(bytes: &[u8]) -> u64 {
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for b in bytes {
                h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01B3);
            }
            h
        }
        let mesh_hash: HashMap<usize, u64> = self.mesh_ids.iter().map(|(k, v)| (*v, k.1)).collect();
        let bind_mat: HashMap<usize, (usize, bool)> =
            self.mat_bind_ids.iter().map(|(k, v)| (*v, *k)).collect();
        let view_rec: HashMap<usize, u32> =
            self.mat_view_ids.iter().map(|(k, v)| (*v, *k)).collect();
        let pipe_key: HashMap<usize, (Option<(u32, u32)>, bool)> =
            self.pipeline_ids.iter().map(|(k, v)| (*v, *k)).collect();
        let size = std::mem::size_of::<ItemUniform>();
        let mut out = Vec::new();
        // Item CF2: the cell's parts, each with every level's subsets.
        let filed = self
            .parts_by_cell
            .get(&cell)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for (name, list, deferred) in [
            ("opaque", &self.opaque, false),
            ("deferred", &self.deferred, true),
        ] {
            let subsets = filed.iter().flat_map(|&pe| {
                self.parts[pe].levels.iter().flat_map(move |pl| {
                    if deferred {
                        pl.deferred.iter()
                    } else {
                        pl.opaque.iter()
                    }
                })
            });
            for &i in subsets {
                let d = &list[i];
                if self.item_dead[d.slot] {
                    continue;
                }
                let off = d.slot * self.item_stride as usize;
                let mut u: ItemUniform =
                    bytemuck::pod_read_unaligned(&self.item_bytes[off..off + size]);
                let room = u.mode[0] == 1.0;
                // A block-table row stands for a LANDBLOCK; its stored id is
                // whichever cell interned it first, so compare the block word.
                let block_word = |i: u32| self.blocks.get(i as usize).map_or(0, |c| c >> 16);
                u.block[0] = block_word(u.block[0]);
                for k in 0..8 {
                    let w = &mut u.light_block[k / 4][k % 4];
                    *w = if u.light_pos[k][3] == 0.0 {
                        0
                    } else {
                        block_word(*w)
                    };
                }
                let (mat, wrap) = bind_mat
                    .get(&d.mat_bind)
                    .copied()
                    .unwrap_or((usize::MAX, false));
                out.push(format!(
                    "{name} gfx {:#010x} mesh {:016x} rec {:?} wrap {wrap} pipe {:?} range {:?} clip {} window {:?} level {} mode {} cone {:?} sort {:?} item {:016x}",
                    self.meshes[d.mesh].as_ref().map_or(0, |m| m.gfx.raw()),
                    if room { 0 } else { mesh_hash.get(&d.mesh).copied().unwrap_or(0) },
                    view_rec.get(&mat),
                    pipe_key.get(&d.pipeline),
                    d.range,
                    d.clip,
                    d.window,
                    self.item_level[d.slot],
                    self.item_mode[d.slot],
                    self.item_cone[d.slot],
                    self.item_sort[d.slot],
                    fnv(bytemuck::bytes_of(&u)),
                ));
            }
        }
        out
    }

    /// Drop every dead slot IN PLACE (HH3c): the per-slot arrays, the two draw
    /// lists, every cell/land map and the item buffer are rewritten without a
    /// dead entry, in the order they had. Object indices are untouched (an
    /// index is never reused), so a caller's object→index table stays valid;
    /// what changes is the slot numbering, which nothing outside holds. The
    /// caller's compaction cue is [`Self::dead_slots`] against
    /// [`Self::slot_count`]; the platform row in the derived-readings ledger
    /// (HH1b's) carries this as the dead-mask's compaction. Returns the slots
    /// dropped.
    pub fn compact(&mut self, queue: &wgpu::Queue) -> usize {
        let n = self.item_dead.len();
        let dead: Vec<bool> = self.item_dead.clone();
        let dropped = dead.iter().filter(|d| **d).count();
        if dropped == 0 {
            return 0;
        }
        // Old slot → new slot.
        let mut new_slot = vec![usize::MAX; n];
        let mut k = 0;
        for (s, d) in dead.iter().enumerate() {
            if !d {
                new_slot[s] = k;
                k += 1;
            }
        }
        fn keep<T>(v: &mut Vec<T>, dead: &[bool]) {
            let mut i = 0;
            v.retain(|_| {
                let live = !dead[i];
                i += 1;
                live
            });
        }
        keep(&mut self.item_parts, &dead);
        keep(&mut self.item_object, &dead);
        // Item FPS1: the compaction RENUMBERS every slot, so the index is
        // rebuilt whole rather than patched.
        self.rebuild_slot_index();
        keep(&mut self.item_base, &dead);
        keep(&mut self.item_degrade, &dead);
        keep(&mut self.item_block, &dead);
        keep(&mut self.item_nodraw, &dead);
        keep(&mut self.item_pipeline, &dead);
        keep(&mut self.item_bind, &dead);
        keep(&mut self.item_particle, &dead);
        keep(&mut self.item_level, &dead);
        keep(&mut self.item_mode, &dead);
        keep(&mut self.item_frame.lock().expect("item frames"), &dead);
        keep(&mut self.item_rot.lock().expect("item rots"), &dead);
        keep(&mut self.item_scale, &dead);
        keep(&mut self.item_shell, &dead);
        keep(&mut self.item_room, &dead);
        keep(&mut self.item_lit_object, &dead);
        keep(&mut self.item_cone, &dead);
        keep(&mut self.item_pick, &dead);
        keep(&mut self.item_shell_sphere, &dead);
        keep(&mut self.item_player, &dead);
        keep(&mut self.item_sort, &dead);
        keep(&mut self.item_origin_base, &dead);
        keep(&mut self.item_origin.lock().expect("item origins"), &dead);
        keep(&mut self.item_model.lock().expect("item models"), &dead);
        self.item_dead = vec![false; k];
        // The slots' CPU words: each live slot's bytes move down to its new slot.
        let stride = self.item_stride as usize;
        for (s, &ns) in new_slot.iter().enumerate() {
            if ns != usize::MAX && ns != s {
                self.item_bytes
                    .copy_within(s * stride..(s + 1) * stride, ns * stride);
            }
        }
        // Item MM6: the CPU words hold the live slots and nothing past them; this frame's
        // recorded entries name old slot numbers, so the lit-slot index goes.
        self.item_bytes.truncate(k * stride);
        self.frame.get_mut().expect("frame items").lit.clear();
        // A held part material's originals follow their slot (`set_part_material`);
        // a dead slot's go with it.
        self.part_material_orig = std::mem::take(&mut self.part_material_orig)
            .into_iter()
            .filter_map(|(s, v)| {
                let ns = new_slot.get(s).copied().unwrap_or(usize::MAX);
                (ns != usize::MAX).then_some((ns, v))
            })
            .collect();
        // Item CLONE1: a held part translucency follows its slot the same way.
        self.part_translucency = std::mem::take(&mut self.part_translucency)
            .into_iter()
            .filter_map(|(s, v)| {
                let ns = new_slot.get(s).copied().unwrap_or(usize::MAX);
                (ns != usize::MAX).then_some((ns, v))
            })
            .collect();
        // The draw lists: drop a dead draw, renumber the survivors' slots and
        // offsets, and remember old draw index → new for the maps.
        let remap_list = |list: &mut Vec<Draw>| -> Vec<usize> {
            let mut old_to_new = vec![usize::MAX; list.len()];
            let mut out = Vec::with_capacity(list.len());
            for (i, d) in list.iter().enumerate() {
                let ns = new_slot[d.slot];
                if ns == usize::MAX {
                    continue;
                }
                old_to_new[i] = out.len();
                let mut d = d.clone();
                d.slot = ns;
                out.push(d);
            }
            *list = out;
            old_to_new
        };
        let op = remap_list(&mut self.opaque);
        let de = remap_list(&mut self.deferred);
        // Item CF2: the parts follow their draws, in the order they had. A part
        // dies whole, with its object.
        let mut new_pe = vec![usize::MAX; self.parts.len()];
        let mut parts = Vec::with_capacity(self.parts.len());
        let (mut level, mut null) = (Vec::new(), Vec::new());
        let (mut shadowed, mut filed) = (Vec::new(), Vec::new());
        let (mut cypt, mut want) = (Vec::new(), Vec::new());
        for (pe, mut e) in std::mem::take(&mut self.parts).into_iter().enumerate() {
            let Some(&rep) = new_slot.get(e.rep).filter(|s| **s != usize::MAX) else {
                continue;
            };
            for pl in &mut e.levels {
                for (v, tr) in [(&mut pl.opaque, &op), (&mut pl.deferred, &de)] {
                    v.retain_mut(|i| {
                        *i = tr[*i];
                        *i != usize::MAX
                    });
                }
            }
            e.rep = rep;
            new_pe[pe] = parts.len();
            parts.push(e);
            level.push(self.part_level[pe]);
            null.push(self.part_null[pe]);
            shadowed.push(self.part_shadowed.get(pe).copied().unwrap_or(true));
            filed.push(self.part_filed.get(pe).copied().unwrap_or(false));
            cypt.push(self.part_cypt.get(pe).copied().unwrap_or(f32::MAX));
            want.push(self.part_want.get(pe).copied().flatten());
        }
        self.parts = parts;
        self.part_level = level;
        self.part_null = null;
        self.part_shadowed = shadowed;
        // Item RW2: compaction runs between frames — every word reads "not drawn".
        self.part_stamp = std::iter::repeat_with(Default::default)
            .take(self.parts.len())
            .collect();
        self.part_filed = filed;
        self.part_cypt = cypt;
        self.part_want = want;
        keep(&mut self.item_pe, &dead);
        for p in &mut self.item_pe {
            *p = new_pe[*p];
        }
        // The walk's per-part marks name old parts.
        self.degrade_gate.clear();
        self.degrade_cell.clear();
        self.degrade_admitted.clear();
        let remap_map = |m: &mut HashMap<u32, Vec<usize>>, tr: &[usize]| {
            for v in m.values_mut() {
                v.retain_mut(|i| {
                    let ni = tr[*i];
                    *i = ni;
                    ni != usize::MAX
                });
            }
            m.retain(|_, v| !v.is_empty());
        };
        // Item CF2: the cell lists name parts — renumbered, in the order they had.
        remap_map(&mut self.parts_by_cell, &new_pe);
        self.bump_cell_filing();
        for m in [&mut self.parts_by_land, &mut self.shell_parts_by_land] {
            m.retain(|_, v| {
                v.retain_mut(|i| {
                    let ni = new_pe[*i];
                    *i = ni;
                    ni != usize::MAX
                });
                !v.is_empty()
            });
        }
        self.unregistered_parts.retain_mut(|p| {
            *p = new_pe[*p];
            *p != usize::MAX
        });
        self.part_unfiled.retain_mut(|p| {
            *p = new_pe[*p];
            *p != usize::MAX
        });
        // Item CMPFIX1: every part and slot number held across frames is now stale.
        self.renumber_epoch = self.renumber_epoch.wrapping_add(1);
        // This frame's drawn lit slots name old slots; a compaction runs between frames, when
        // the list is already taken, so this only guards a frame that never reached the take.
        {
            let (list, flag) = &mut *self.lit_drawn.get_mut().expect("lit drawn");
            list.clear();
            flag.clear();
        }
        let _ = queue;
        dropped
    }

    /// **`collision.md` §3.8.1(h): an object's registration is replaced
    /// wholesale on an accepted move** — re-file ONE object's draws under
    /// `cells` (item HH5: a mover's cells follow it, as the player's live
    /// registration does through [`Self::set_player_cells`]). The object's
    /// cell TAG (`DrawItem::cell`, its group) is unchanged: a move that changes
    /// the group (a room to the outdoors, a room to another room) is a
    /// per-object remove + add, since the object's light selection is its
    /// cell's (`render/lighting.md` §3.6.1). Every PART of the object (item
    /// CF2) leaves the per-cell / per-land-cell lists of its old registration
    /// and joins the new ones (appended — `add_shadows_to_cells` appends).
    /// Returns how many draws (subsets, every level) the re-filed parts hold;
    /// 0 for an object this renderer does not hold
    /// or a landscape static (whose land rectangle is not a registration a
    /// move replaces).
    pub fn set_object_cells(&mut self, object: usize, cells: &[u32]) -> usize {
        let Some((tag, old_cells, old_land)) = self.filed.get(&object).cloned() else {
            return 0;
        };
        if !old_land.is_empty() {
            return 0;
        }
        if old_cells == cells {
            return 0;
        }
        // Item CF2: the object's PARTS, each filed once per cell. Item RW1: only the parts
        // in its shadow cells — an emitter's free slots are in none.
        let pes: Vec<usize> = self
            .parts_of(object)
            .into_iter()
            .filter(|&pe| self.part_shadowed[pe])
            .collect();
        let drop_from = |m: &mut HashMap<u32, Vec<usize>>, c: u32, idx: &[usize]| {
            if let Some(v) = m.get_mut(&c) {
                v.retain(|p| !idx.contains(p));
                if v.is_empty() {
                    m.remove(&c);
                }
            }
        };
        // Leave the old registration.
        for &c in &old_cells {
            if c != tag {
                drop_from(&mut self.parts_by_cell, c, &pes);
            }
        }
        self.bump_cell_filing();
        // Item DOOR6: the land lists left and joined whatever the tag (`land_filing`).
        let old_land = land_filing(&old_cells, &[]);
        for &c in &old_land {
            self.parts_by_land.retain_in(c, |p| !pes.contains(p));
        }
        if old_land.is_empty() && tag == 0 {
            self.unregistered_parts.retain(|p| !pes.contains(p));
        }
        // Join the new one.
        for &c in cells {
            if c != tag {
                self.parts_by_cell
                    .entry(c)
                    .or_default()
                    .extend(pes.iter().copied());
            }
        }
        let new_land = land_filing(cells, &[]);
        for &c in &new_land {
            self.parts_by_land.or_default(c).extend(pes.iter().copied());
        }
        if new_land.is_empty() && tag == 0 {
            self.unregistered_parts.extend(pes.iter().copied());
        }
        // Item FX14: the emitter object's one shadow-object entry follows the cell change.
        self.unfile_emitter_object(object);
        self.filed.insert(object, (tag, cells.to_vec(), Vec::new()));
        self.file_emitter_object(object);
        self.refresh_part_filed(&pes);
        pes.iter().map(|&p| self.part_draws(p)).sum()
    }

    /// **Item RG1 — a REGROUP of an uploaded object, in place.** `render/lighting.md` §3.6.3
    /// chooses lights per object per CELL and `world/crossing.md` §1.2 keeps an object's
    /// parts and materials across a cell change: so an object whose group changes (the
    /// outdoors ↔ an interior cell, or one room to another) keeps every slot — meshes,
    /// materials, composed frames, the live pose — and only its FILING moves: (a) every PART
    /// (item CF2) leaves the per-cell lists of its old group and holding list and joins
    /// `tag`'s and `cells`' (`parts_by_cell`, appended as `add_shadows_to_cells` appends); (b) the land-cell lists, whatever the group (item DOOR6,
    /// `land_filing`), or for the landscape group (`tag` 0) holding none the unregistered
    /// list, are left / joined the same way, so the pass that draws it is the
    /// new group's; (c) the slot's OWN light mode follows the cell — an interior group is lit
    /// per mesh drawn (`item_lit_object`, re-selected by [`Self::reselect_object_lights`]
    /// on every frame it is drawn, §3.2.2), the landscape group arms no point light (the
    /// build's `OutdoorObject` arm), so its eight slots are cleared. **Item DOOR2:** that
    /// mode is read only by the slot's own regime ([`PassLight::Slot`] — a batched or
    /// `CreatureMode` draw; item DOOR5: not the world flush, which is `Land`); a cell walk's draw takes its pass's (`lighting.md` §3.6.1). Returns the draws the
    /// re-filed parts hold; 0 for an object this renderer does not hold, a landscape static, or an
    /// unchanged group and holding list.
    pub fn regroup_object(
        &mut self,
        queue: &wgpu::Queue,
        object: usize,
        tag: u32,
        cells: &[u32],
    ) -> usize {
        let Some((old_tag, old_cells, old_land)) = self.filed.get(&object).cloned() else {
            return 0;
        };
        if !old_land.is_empty() || (old_tag == tag && old_cells == cells) {
            return 0;
        }
        // Item CF2: the object's PARTS, each filed once per cell. Item RW1: only the parts
        // in its shadow cells — an emitter's free slots are in none.
        let pes: Vec<usize> = self
            .parts_of(object)
            .into_iter()
            .filter(|&pe| self.part_shadowed[pe])
            .collect();
        let drop_from = |m: &mut HashMap<u32, Vec<usize>>, c: u32, idx: &[usize]| {
            if let Some(v) = m.get_mut(&c) {
                v.retain(|p| !idx.contains(p));
                if v.is_empty() {
                    m.remove(&c);
                }
            }
        };
        // (a)/(b) Leave the old group and its holding list.
        self.bump_cell_filing();
        drop_from(&mut self.parts_by_cell, old_tag, &pes);
        for &c in &old_cells {
            if c != old_tag {
                drop_from(&mut self.parts_by_cell, c, &pes);
            }
        }
        // Item DOOR6: the land lists left and joined whatever the group (`land_filing`).
        let land = land_filing(&old_cells, &[]);
        for &c in &land {
            self.parts_by_land.retain_in(c, |p| !pes.contains(p));
        }
        if land.is_empty() && old_tag == 0 {
            self.unregistered_parts.retain(|p| !pes.contains(p));
        }
        // (a)/(b) Join the new group and its holding list.
        self.parts_by_cell
            .entry(tag)
            .or_default()
            .extend(pes.iter().copied());
        for &c in cells {
            if c != tag {
                self.parts_by_cell
                    .entry(c)
                    .or_default()
                    .extend(pes.iter().copied());
            }
        }
        let land = land_filing(cells, &[]);
        for &c in &land {
            self.parts_by_land.or_default(c).extend(pes.iter().copied());
        }
        if land.is_empty() && tag == 0 {
            self.unregistered_parts.extend(pes.iter().copied());
        }
        // (c) The light mode is the cell's.
        let slots = self.item_slots_of.get(&object).cloned().unwrap_or_default();
        for slot in slots {
            if self.item_dead[slot] {
                continue;
            }
            let lit = tag != 0 && !self.item_shell[slot];
            self.item_lit_object[slot] = lit;
            if tag == 0 {
                self.write_slot_lights(queue, slot, &[]);
            }
        }
        // Item FX14: the emitter object's one shadow-object entry follows the cell change.
        self.unfile_emitter_object(object);
        self.filed.insert(object, (tag, cells.to_vec(), Vec::new()));
        self.file_emitter_object(object);
        self.refresh_part_filed(&pes);
        pes.iter().map(|&p| self.part_draws(p)).sum()
    }

    /// **Item BD-A's measurement**: every cell whose draw list actually holds a
    /// part of `object` right now, read from the lists the cell passes consult
    /// (`parts_by_cell` / `parts_by_land` / `shell_parts_by_land`, item CF2)
    /// rather than from [`Self::filed`]'s record of them. `objects.md`
    /// §3.8.2(b) has the farthest of these draw the object, so this list is
    /// *the* answer to "which cells is this object drawn from", and comparing
    /// it against the object's live registration is what says whether ours
    /// keys the draw on where the object IS or on where it was uploaded.
    ///
    /// The cell TAG (`DrawItem::cell`, the object's own group) is included
    /// when the object has one; `0` — the landscape group — never is, since
    /// the land arm answers through `parts_by_land`. Sorted and deduped;
    /// empty for an object this renderer does not hold, and for one whose
    /// parts are all in `unregistered_parts` (filed under no cell at all), which
    /// [`Self::debug_unregistered`] reports separately.
    /// **Item DOOR6's log** — `object`'s registration as filed ([`Self::filed`]): its cell
    /// tag (0 = the landscape group), every held cell, and the cells that file into the land
    /// cells' object lists (`land_filing`). `None` for an object this renderer does not hold.
    pub fn filed_registration(&self, object: usize) -> Option<(u32, Vec<u32>, Vec<u32>)> {
        self.filed
            .get(&object)
            .map(|(tag, cells, land)| (*tag, cells.clone(), land_filing(cells, land)))
    }

    pub fn consulted_cells(&self, object: usize) -> Vec<u32> {
        let mine = |p: &usize| {
            self.parts
                .get(*p)
                .is_some_and(|e| self.item_object[e.rep] == object)
        };
        let mut cells: Vec<u32> = Vec::new();
        let lists = self
            .parts_by_cell
            .iter()
            .chain(self.parts_by_land.iter())
            .chain(self.shell_parts_by_land.iter());
        for (cell, idx) in lists {
            if *cell != 0 && idx.iter().any(mine) {
                cells.push(*cell);
            }
        }
        cells.sort_unstable();
        cells.dedup();
        cells
    }

    /// Item BD-A: how many of `object`'s draws are filed under NO cell — the
    /// draws (subsets, every level) of its parts on `unregistered_parts`, which
    /// no cell pass reaches. A non-zero answer for a dynamic is an object that
    /// is resident and drawn by nobody.
    pub fn debug_unregistered(&self, object: usize) -> usize {
        self.unregistered_parts
            .iter()
            .filter(|&&p| self.item_object[self.parts[p].rep] == object)
            .map(|&p| self.part_draws(p))
            .sum()
    }

    /// Every item slot's CURRENT model matrix (the uploaded one, then whatever
    /// the pose writers wrote) — for a path-against-path pin.
    pub fn debug_models(&self) -> Vec<Mat4> {
        self.item_model.lock().expect("item models").clone()
    }

    /// Do the two renderers file the same parts under the same cells, ORDER
    /// within a cell aside (a re-filed mover is appended where a batch build
    /// put it in list order)? For a path-against-path pin.
    pub fn debug_registration_equal(&self, other: &StaticsRenderer) -> Result<(), String> {
        fn norm(m: &HashMap<u32, Vec<usize>>) -> std::collections::BTreeMap<u32, Vec<usize>> {
            m.iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| {
                    let mut v = v.clone();
                    v.sort_unstable();
                    (*k, v)
                })
                .collect()
        }
        for (name, a, b) in [
            ("parts_by_cell", &self.parts_by_cell, &other.parts_by_cell),
            (
                "parts_by_land",
                &self.parts_by_land.to_map(),
                &other.parts_by_land.to_map(),
            ),
        ] {
            let (na, nb) = (norm(a), norm(b));
            if na != nb {
                let key = na
                    .keys()
                    .chain(nb.keys())
                    .find(|k| na.get(k) != nb.get(k))
                    .copied()
                    .unwrap_or(0);
                return Err(format!(
                    "{name} differs at {key:#x}: {:?} vs {:?}",
                    na.get(&key),
                    nb.get(&key)
                ));
            }
        }
        let mut ua = self.unregistered_parts.clone();
        let mut ub = other.unregistered_parts.clone();
        ua.sort_unstable();
        ub.sort_unstable();
        if ua != ub {
            return Err("unregistered_parts differs".into());
        }
        Ok(())
    }

    /// How many item slots are dead — the caller's cue to compact.
    pub fn dead_slots(&self) -> usize {
        self.item_dead.iter().filter(|d| **d).count()
    }

    /// The next `DrawItem::object` index an `add_scene` will hand out — a caller
    /// reads it before an add to learn the object indices it will assign (HH1b).
    pub fn next_object(&self) -> usize {
        self.next_object
    }

    /// How many item slots exist (dead ones included) — with [`Self::dead_slots`]
    /// the compaction ratio (HH1b).
    pub fn slot_count(&self) -> usize {
        self.item_parts.len()
    }

    /// HH1b's equivalence pin: does this renderer hold the SAME render-
    /// determining state as `batch`? Structural equality (the same draws in the
    /// same lists, the same cell/land maps, the same per-slot arrays, and the
    /// same uploaded item bytes) implies pixel equality by construction, so the
    /// probe asserts this AND renders both and diffs. `Ok(())` when identical;
    /// `Err` names the first field that differs. A regression pin, never a
    /// score (ADR 0009: it is a self-comparison, not a parity claim).
    pub fn debug_equal(&self, batch: &StaticsRenderer) -> Result<(), String> {
        fn map_eq(
            a: &std::collections::HashMap<u32, Vec<usize>>,
            b: &std::collections::HashMap<u32, Vec<usize>>,
            name: &str,
        ) -> Result<(), String> {
            if a.len() != b.len() {
                return Err(format!("{name}: {} cells vs {}", a.len(), b.len()));
            }
            for (k, va) in a {
                match b.get(k) {
                    Some(vb) if vb == va => {}
                    Some(vb) => {
                        return Err(format!("{name}[{k:#x}]: {va:?} vs {vb:?}"));
                    }
                    None => return Err(format!("{name}[{k:#x}] missing in batch")),
                }
            }
            Ok(())
        }
        macro_rules! eq {
            ($f:ident) => {
                if self.$f != batch.$f {
                    return Err(format!(
                        "{}: incremental {} vs batch {}",
                        stringify!($f),
                        self.$f.len(),
                        batch.$f.len()
                    ));
                }
            };
        }
        if self.opaque != batch.opaque {
            let at = self
                .opaque
                .iter()
                .zip(batch.opaque.iter())
                .position(|(a, b)| a != b);
            let detail = at
                .and_then(|i| self.opaque.get(i).zip(batch.opaque.get(i)).map(|(a, b)| {
                    format!(
                        " at {i}: inc(pipe {} mesh {} range {:?} mat {} slot {} clip {}) vs batch(pipe {} mesh {} range {:?} mat {} slot {} clip {})",
                        a.pipeline, a.mesh, a.range, a.mat_bind, a.slot, a.clip,
                        b.pipeline, b.mesh, b.range, b.mat_bind, b.slot, b.clip,
                    )
                }))
                .unwrap_or_default();
            return Err(format!(
                "opaque draws differ (len {} vs {}){detail}",
                self.opaque.len(),
                batch.opaque.len()
            ));
        }
        if self.deferred != batch.deferred {
            return Err(format!(
                "deferred draws differ (len {} vs {})",
                self.deferred.len(),
                batch.deferred.len()
            ));
        }
        eq!(item_object);
        eq!(item_block);
        eq!(item_parts);
        eq!(item_player);
        eq!(item_dead);
        eq!(item_sort);
        eq!(item_level);
        eq!(item_mode);
        eq!(item_shell);
        eq!(item_room);
        eq!(item_lit_object);
        eq!(item_scale);
        eq!(blocks);
        if self.item_cone != batch.item_cone {
            return Err("item_cone differs".into());
        }
        if self.item_shell_sphere != batch.item_shell_sphere {
            return Err("item_shell_sphere differs".into());
        }
        if self.next_object != batch.next_object {
            return Err(format!(
                "next_object {} vs {}",
                self.next_object, batch.next_object
            ));
        }
        let a_deg: Vec<bool> = self.item_degrade.iter().map(|d| d.is_some()).collect();
        let b_deg: Vec<bool> = batch.item_degrade.iter().map(|d| d.is_some()).collect();
        if a_deg != b_deg {
            return Err("item_degrade presence differs".into());
        }
        if self.parts != batch.parts {
            return Err(format!(
                "parts differ (len {} vs {})",
                self.parts.len(),
                batch.parts.len()
            ));
        }
        map_eq(&self.parts_by_cell, &batch.parts_by_cell, "parts_by_cell")?;
        map_eq(
            &self.parts_by_land.to_map(),
            &batch.parts_by_land.to_map(),
            "parts_by_land",
        )?;
        map_eq(
            &self.shell_parts_by_land.to_map(),
            &batch.shell_parts_by_land.to_map(),
            "shell_parts_by_land",
        )?;
        if self.unregistered_parts != batch.unregistered_parts {
            return Err("unregistered_parts differs".into());
        }
        // The uploaded item uniforms, over the slots actually used.
        let used = self.item_parts.len() * self.item_stride as usize;
        let bused = batch.item_parts.len() * batch.item_stride as usize;
        if self.item_stride != batch.item_stride {
            return Err("item_stride differs".into());
        }
        if self.item_bytes[..used] != batch.item_bytes[..bused] {
            return Err("uploaded item bytes differ".into());
        }
        Ok(())
    }

    /// Arm (or disarm) this frame's portal clip, and name the framebuffer rect
    /// the 3-D viewport occupies, which every group draws under.
    ///
    /// `None` restores the pre-B.7 behaviour -- every draw, in list order --
    /// which is what every OUTDOOR frame wants.
    pub fn set_cell_clip(&mut self, clip: Option<CellClip>, base: (u32, u32, u32, u32)) {
        self.clip = clip;
        self.clip_base = base;
    }

    /// The PLAYER's registration for the frames to come (`collision.md`
    /// §3.8.1(h) point 6): `Some((object, cells))` draws that object's parts
    /// under exactly those cells' regions, none other; `None` falls back to
    /// the cells the items were uploaded with.
    pub fn set_player_cells(&self, registration: Option<(usize, Vec<u32>)>) {
        *self.player_cells.lock().expect("player cells") = registration;
    }

    /// The instance indices of the player's children — every object whose
    /// registration follows the player's live one (item GG3).
    pub fn set_player_children(&self, objects: Vec<usize>) {
        *self.player_children.lock().expect("player children") = objects;
    }

    /// Does the LIVE registration hold this slot's object in `cell`? `Some` for
    /// the player and its children (the family the per-move registration
    /// covers), `None` for every other object (its uploaded cells decide).
    fn live_holds(
        &self,
        slot: usize,
        cell: u32,
        live: &Option<(usize, Vec<u32>)>,
        children: &[usize],
    ) -> Option<bool> {
        match live {
            Some((o, cells))
                if self.item_object[slot] == *o || children.contains(&self.item_object[slot]) =>
            {
                Some(registration_holds(cells, cell))
            }
            _ => None,
        }
    }

    /// The measurement knob — see `WorldGpu::dynamics_unclipped`.
    pub fn set_objects_unregioned(&mut self, on: bool) {
        self.objects_unregioned = on;
    }

    /// **Item SC2's sabotage knob**, for `parity part-origin` only: the
    /// pre-SC2 discriminator — a slot with no drawing sphere taken for cell
    /// geometry. Production never calls it.
    pub fn set_objects_by_cone_pre_sc2(&mut self, on: bool) {
        self.objects_by_cone_pre_sc2 = on;
    }

    /// **Item SC2** — is this slot CELL GEOMETRY (a room's own mesh or a
    /// building shell, drawn behind the cell's region, `envcell.md` §3.11) or
    /// an OBJECT part (a shadow-list part through the object pass, §3.11.3)?
    /// Decided by what the part IS — where the record site got it from
    /// ([`DrawItem::light_mode`] / [`DrawItem::shell`]) — never by whether it
    /// carries a drawing sphere: retail has no sphere-less class of drawable
    /// (A·R202), so "no sphere" tests nothing. The knob keeps the pre-SC2 test
    /// for the gate's sabotage arm.
    fn is_room_slot(&self, slot: usize) -> bool {
        if self.objects_by_cone_pre_sc2 {
            self.item_cone[slot].is_none()
        } else {
            self.item_room[slot]
        }
    }

    /// Is the submission trace armed? Read once per flush by the interleave so
    /// production tallies nothing.
    pub fn trace_armed(&self) -> bool {
        self.trace_on.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// **Item SC2** — record one `FlushAlphaList` the outdoor interleave made
    /// (`material.md` §3.6's table), while the trace is armed. Off in
    /// production.
    pub fn trace_flush(&self, ev: FlushEvent) {
        if self.trace_armed() {
            self.flush_trace.lock().expect("flush trace").push(ev);
        }
    }

    /// The flushes recorded since the last take, in frame order.
    pub fn take_flush_trace(&self) -> Vec<FlushEvent> {
        std::mem::take(&mut *self.flush_trace.lock().expect("flush trace"))
    }

    /// **Item SC2** — the live slots by what they ARE and what they CARRY:
    /// `(room & no sphere, object & sphere, object & NO sphere, room & sphere)`.
    /// The last two are the slots the pre-SC2 test classifies differently
    /// from [`Self::is_room_slot`]; in production both are 0 (A·R202: no
    /// retail record is sphere-less, and a room's or shell's cone is never
    /// filled).
    pub fn slot_census(&self) -> (usize, usize, usize, usize) {
        let mut c = (0, 0, 0, 0);
        for slot in 0..self.item_room.len() {
            if self.item_dead[slot] {
                continue;
            }
            match (self.item_room[slot], self.item_cone[slot].is_some()) {
                (true, false) => c.0 += 1,
                (false, true) => c.1 += 1,
                (false, false) => c.2 += 1,
                (true, true) => c.3 += 1,
            }
        }
        c
    }

    /// Set the pass's scissor and remember it for the trace. Every record arm
    /// sets its own through here, so [`Submit::scissor`] is exact. **Item RR2:** through the
    /// pass's shadow (`crate::passbinds`) — inside `record_world` the rect is the frame's
    /// viewport, already set as the pass opened, so nothing is sent; the trace store only
    /// while the trace is armed (an instrument, off the production path).
    fn scissor(&self, pass: &mut wgpu::RenderPass<'_>, r: (u32, u32, u32, u32)) {
        crate::passbinds::scissor(pass, r);
        if self.trace_armed() {
            *self.trace_scissor.lock().expect("trace scissor") = r;
        }
    }

    /// Mark which record arm is about to submit, for [`Submit::site`]. Item RR2: stored
    /// only while the trace is armed, as every `mark_*`.
    fn mark_site(&self, site: u8) {
        if self.trace_armed() {
            self.trace_site
                .store(site, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Arm (or disarm) item DO1's submission trace. Armed, every
    /// `draw_indexed` this renderer records appends a [`Submit`]; disarming
    /// clears what was collected. Off in production.
    pub fn set_trace(&self, on: bool) {
        self.trace_on
            .store(on, std::sync::atomic::Ordering::Relaxed);
        self.trace.lock().expect("trace").clear();
        self.flush_trace.lock().expect("flush trace").clear();
    }

    /// The submissions recorded since the last [`Self::take_trace`], in the
    /// order the frame made them.
    pub fn take_trace(&self) -> Vec<Submit> {
        std::mem::take(&mut *self.trace.lock().expect("trace"))
    }

    /// Mark the cell whose pass is about to submit, for [`Submit::cell`].
    fn mark_cell(&self, cell: u32) {
        if self.trace_armed() {
            self.trace_cell
                .store(cell, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Mark whether the submissions about to be recorded are §3.6's deferred
    /// flush rather than an inline draw.
    fn mark_deferred(&self, deferred: bool) {
        if self.trace_armed() {
            self.trace_deferred
                .store(deferred, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Mark which stamp generation is submitting, for [`Submit::group`].
    pub(crate) fn mark_group(&self, group: u8) {
        if self.trace_armed() {
            self.trace_group
                .store(group, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// `Render::viewer_pos` for the frame about to be recorded — the origin
    /// `world/envcell.md` §3.13.2.1 measures every part's viewer distance from.
    pub fn set_viewer(&self, viewer: Position) {
        *self.viewer.lock().expect("viewer") = Some(viewer);
    }

    /// **Item RW3** — `CPhysicsPart::UpdateViewerDistance()`'s exact anchor
    /// (`world/envcell.md` §3.13.2.1(a)/(b)): the Euclidean length from
    /// `Render::viewer_pos`'s origin to the part's scaled level-0 `sort_center` through
    /// its LIVE model — one `Position::get_offset` per part (`camera.md` §3.13.6) — and its
    /// direction, the literal `(0, 0, 1)` when the length is `<= F_EPSILON`. A building
    /// SHELL always takes it (h); any other part only on the object's NEAR arm (e).
    fn exact_anchor(&self, slot: usize, models: &[Mat4], viewer: &Position) -> (f32, Vec3) {
        let anchor = models[slot].transform_point3(glam::Vec3::from(self.item_sort[slot]));
        let off = ac_types::position::get_block_offset(viewer.objcell.raw(), self.item_block[slot])
            + anchor
            - viewer.frame.origin;
        viewer_heading_of(off)
    }

    /// `world/envcell.md` §3.13.2.1(f): `UpdateObjCell` compares the cell's own
    /// `GetViewerDistance` against `MAX_CELL_2D_DEGRADE_DISTANCE = 50.0` —
    /// `<=` runs the per-object arm (e), `>` hands every object in the cell the
    /// CELL's distance, so every part shares one key and the sort leaves the
    /// list as it stands. Indoors the base `CObjCell::GetViewerDistance`
    /// returns 0.0, so the per-object arm always runs there.
    fn cell_far(&self, cell: u32, viewer: Option<&Position>) -> bool {
        Self::cell_arm(cell, viewer).is_some()
    }

    /// `UpdateObjCell`'s CELL arm (`world/envcell.md` §3.13.2.1(f)): a LAND
    /// cell whose own 2-D distance exceeds `MAX_CELL_2D_DEGRADE_DISTANCE`
    /// hands every object in it that distance and the normalised 2-D direction
    /// through the 2-arg overloads — `Some((d, dir))`. Indoors
    /// (`CObjCell::GetViewerDistance` returns 0.0) and within 50 m it is
    /// `None`, and the per-object arm (e) runs.
    fn cell_arm(cell: u32, viewer: Option<&Position>) -> Option<(f32, Vec3)> {
        if !is_land_cell(cell) {
            return None;
        }
        let off = land_cell_offset(cell, viewer?);
        let d = (off.x * off.x + off.y * off.y).sqrt();
        // (f), A·R143: `GetViewerDistance` hands back the RAW `(x, y, 0)`;
        // `UpdateObjCell` normalises it — one reciprocal, three products — and
        // only past 50.0, so no epsilon guard is needed and `z` is exactly 0.
        (d > MAX_CELL_2D_DEGRADE_DISTANCE).then(|| {
            let r = 1.0f64 / d as f64;
            (
                d,
                Vec3::new((off.x as f64 * r) as f32, (off.y as f64 * r) as f32, 0.0),
            )
        })
    }

    /// **Item RW3 — `CPhysicsObj::UpdateViewerDistance()`** (`world/envcell.md`
    /// §3.13.2.1(e)): ONE offset from `Render::viewer_pos` to the object's own origin —
    /// its 3-D length is the object's `CYpt`; its squared 2-D length against
    /// `particle_distance_2dsq` (a `PARTICLE_EMITTER_PS` object) or
    /// `object_distance_2dsq` picks the arm: `None` NEAR (each part its exact anchor),
    /// `Some((d, dir))` FAR — the same `d` and `dir` for every part (A·R143).
    fn object_measure(
        &self,
        slot: usize,
        origins: &[Vec3],
        viewer: &Position,
    ) -> (f32, Option<(f32, Vec3)>) {
        let off = ac_types::position::get_block_offset(viewer.objcell.raw(), self.item_block[slot])
            + origins[slot]
            - viewer.frame.origin;
        let d2 = off.x * off.x + off.y * off.y;
        let knee = if self.item_particle[slot] {
            self.lod.particle_distance_2dsq
        } else {
            self.lod.object_distance_2dsq
        };
        // §3.13.2.1(e), A·R143: the FAR arm's `dir` is this very offset, normalised in
        // place — the SAME vector for every part.
        let (d, dir) = viewer_heading_of(off);
        (d, (d2 >= knee).then_some((d, dir)))
    }

    /// **Item EM2** — `CPhysicsObj::CYpt` of `object` as the last first pass
    /// wrote it ([`Self::obj_measure`]); `None` until a draw of an in-view cell
    /// wrote it on THIS device object (pass number 0). **Item SW3** — read in
    /// place, one indexed load: the caller holds the object (an emitter's bound
    /// device object; the census's held slots), so no table lookup stands in front
    /// of the word (`render/particles.md` §3.4.1: `ShouldDrawParticles` reads
    /// `physobj->CYpt`).
    /// **Item SW4** — every object's `CYpt` word (`(pass, CYpt, far arm)`; pass 0 = never
    /// measured), for a caller that reads them as fields (the sweep's `ShouldDrawParticles`).
    pub fn object_measures(&self) -> &[ObjMeasure] {
        &self.obj_measure
    }

    pub fn object_cypt(&self, object: usize) -> Option<f32> {
        self.obj_measure
            .get(object)
            .filter(|m| m.0 != 0)
            .map(|m| m.1)
    }

    /// **Item EM3 — an instrument (class D)**: one object's slots as the last
    /// first pass and [`Self::flush_draw_frames`] left them. Reads only.
    pub fn em3_object_census(&self, object: usize) -> Option<Em3Census> {
        let slots = self.item_slots_of.get(&object)?;
        let first = *slots.first()?;
        let mut c = Em3Census {
            mode: self.item_mode[first],
            level: self.part_level[self.item_pe[first]],
            obj_cypt: self.object_cypt(object).unwrap_or(f32::MAX),
            admit_cell: self
                .degrade_cell
                .get(self.item_pe[first])
                .copied()
                .unwrap_or(0),
            ..Em3Census::default()
        };
        for &s in slots {
            if self.item_dead[s] {
                continue;
            }
            c.slots += 1;
            let pe = self.item_pe[s];
            c.filed += usize::from(self.part_filed.get(pe).copied().unwrap_or(false));
            c.admitted += usize::from(self.degrade_gate.get(pe).copied().unwrap_or(0) != 0);
            c.nodraw += usize::from(self.item_nodraw[s]);
            let hidden = !self.slot_drawn(s, None);
            c.level_hidden += usize::from(hidden);
            let billboard = (2..=5).contains(&self.item_mode[s]) && !self.item_player[s];
            c.billboard += usize::from(billboard);
            // Item RW3: read off the state itself — the part's draw frame — not a per-flush
            // record. Item MM6: a draw uses exactly that frame ([`Self::drawn_pose`]).
            let want = billboard && self.part_want.get(pe).copied().flatten().is_some();
            c.want_facing += usize::from(want);
            c.lw1_kept += usize::from(
                billboard
                    && self.part_filed.get(pe).copied().unwrap_or(false)
                    && self.degrade_gate.get(pe).copied().unwrap_or(0) == 0,
            );
            let device = (2..=5).contains(&self.item_mode[s])
                && self.part_want.get(pe).copied().flatten().is_some();
            c.device_facing += usize::from(device);
            // A billboard part that would draw on its physics pose.
            if billboard && !self.item_nodraw[s] && !hidden && !device {
                c.edge_on += 1;
            }
        }
        Some(c)
    }

    /// The sort key of one part: `CPhysicsPart::CYpt` as this frame's
    /// [`Self::update_degrades`] left it — the object's (e) arm or the exact
    /// anchor (a), the LOD's own number. The cell arm (f) never reaches the
    /// sort: every part in a far cell shares its key and the list stands.
    /// `f32::MAX` — the constructor's `FLT_MAX` — until a distance was taken.
    fn part_key(&self, slot: usize) -> f32 {
        self.part_cypt
            .get(self.item_pe[slot])
            .copied()
            .unwrap_or(f32::MAX)
    }

    /// **Item TP2** — the per-cell sort's key for ONE deferred entry this
    /// renderer appended, so the caller can sort the cell's entries from
    /// EVERY renderer as one list.
    ///
    /// `world/portals.md` §4.3.2(j): *"`DrawObjCell(cell)` calls
    /// `DrawPartCell(cell->id, &cell->partcell, 0)` — the cell's own
    /// `CPartCell` and nothing else; there is no per-object visit anywhere, so
    /// an object is drawn exactly where a `CShadowPart` put it."* A cell holds
    /// **one** shadow-part list and a static's `CShadowPart` and a dynamic's
    /// sit in it side by side. This renderer is half of that list, so
    /// [`Self::sort_cell_parts`] over its own slice is only half of
    /// `CShadowPart::insertion_sort`; `renderer.rs` merges the halves and
    /// sorts once more.
    pub fn alpha_key(&self, a: &AlphaRef) -> f32 {
        self.deferred
            .get(a.draw)
            .map(|d| self.part_key(d.slot))
            .unwrap_or(f32::NAN)
    }

    /// Whether this cell takes `UpdateObjCell`'s CELL arm
    /// (`world/envcell.md` §3.13.2.1(f)): past
    /// `MAX_CELL_2D_DEGRADE_DISTANCE = 50.0` every object in the cell is
    /// handed the CELL's own distance, so **every key ties** and the list
    /// stands in its append order. The merge must not sort then — the
    /// per-part `CYpt` this renderer keeps is not the key retail compares out
    /// there.
    ///
    /// **Item RR1:** the viewer is the frame's context's — no lock per cell.
    pub fn cell_ties(&self, ctx: &FrameCtx, cell: u32) -> bool {
        self.cell_far(cell, ctx.viewer.as_ref())
    }

    /// `CShadowPart::insertion_sort` (`portals.md` §4.3.2(j): "Within one cell,
    /// the parts draw farthest first" — the key is `CPhysicsPart+0x00`, the
    /// viewer distance, in DESCENDING order; `animation.md` §3.14: the order
    /// between a wielder's parts and its weapon's parts "is the cell's own sort
    /// of shadow parts, never the tree"). Run once per cell over that cell's
    /// object draws, opaque and deferred alike — the deferred lists then take
    /// the sorted traversal as their insertion order (`material.md` §3.6: no
    /// sort at the flush; translucent-vs-translucent order is traversal order).
    /// A stable sort: equal keys — a far cell's, one part's subsets — keep the
    /// list order. The key is [`Self::part_key`].
    fn sort_cell_parts<T: Copy>(
        &self,
        items: &mut [T],
        slot: impl Fn(&T) -> usize,
        cell: u32,
        viewer: Option<&Position>,
    ) {
        if self.cell_far(cell, viewer) || items.len() < 2 {
            return;
        }
        // §3.13.2.1(j): `insertion_sort` breaks on `≤` — a STABLE descending
        // sort; equal keys keep the pre-sort list order (the wielder's parts,
        // then each child's, as uploaded). A NaN key never moves.
        // Item RORD1: the § loop itself.
        insertion_sort(items, |a| self.part_key(slot(a)));
    }

    /// **`UpdateObjCell` + `CPhysicsPart::Draw`, per frame** (`world/envcell.md`
    /// §3.13): the LOD pick, the mesh swap, the part sort's key and the
    /// billboard's aim, all from ONE viewer distance per part.
    ///
    /// Per slot, [`Self::viewer_distance`]'s `CYpt` is kept as the per-cell
    /// sort's key (§3.13.2.1(j)) and handed, divided by `gfxobj_scale.z` (c),
    /// to `get_degrade` under this frame's [`LodFrame`] — §3.13.2.3's one line,
    /// `x = max(0, d / scale.z − DegradeDistance)`, the first level with
    /// `x < thr(i)`, no hysteresis. A slot draws iff the selected level is ITS
    /// level and names a mesh: the level switch is which slot draws
    /// (`world/objects.md` §3.8, a pointer change), and a DID-0 level is
    /// `CPhysicsPart::Draw`'s `return` (§3.13.3). The PLAYER's parts are
    /// pinned at level 0 / mode 1 without a call (§3.13.2.1(d)). A land cell
    /// farther than 50 m re-decides at admission ([`Self::cell_arm`], (f)).
    ///
    /// Retail recomputes `deg_level` immediately before a cell's objects draw
    /// — `DrawObjCellForDummies` calls `UpdateObjCell` first — so this is a
    /// per-frame decision and not a build-time filter, and it has to be: the
    /// reveal (§3.13.4) flips inside a frame.
    ///
    /// **The billboard** (§3.13.1a): a drawn slot whose level's
    /// `degrade_mode` is 2–5 wants `calc_draw_frame`'s frame — the part's
    /// physics frame re-aimed at `viewer_heading` by `set_vector_heading` (2)
    /// or `rotate_around_axis_to_vector(0|1|2)` (3/4/5), `physics/frame.md`
    /// §3.5, on the WORLD `viewer_heading` with no transform into part space
    /// (A·R143) — for every arm, the FAR object's shared `dir` included — and
    /// [`Self::flush_draw_frames`] writes it. As retail re-aims at the tail of
    /// the distance update only when the selected mesh is non-NULL, a hidden
    /// slot is never re-aimed.
    pub fn update_degrades(&mut self, viewer: &Position, lod: &LodFrame) {
        self.update_degrades_where(viewer, lod, None, None, false);
    }

    /// [`Self::update_degrades`] under **item LV1's gate**: `UpdateObjCell(cell)`
    /// runs only for a land cell whose `in_view` word is not `OUTSIDE`
    /// (`world/cells.md` §3.8.2(k), `DrawBlock` pass 1), so a slot whose object
    /// is registered in land cells NONE of which is in view is not visited — its
    /// `CYpt`, level and draw frame stand as the last visit left them. A slot
    /// with no land registration (an indoor object, an unregistered item) is
    /// visited as before: `CObjCell::IsInView` is the constant 1 for an EnvCell.
    /// `None` is the ungated walk.
    ///
    /// **Item PF4 — `env_drawn`**, `world/envcell.md` §3.13.2.1(k): an EnvCell's objects are
    /// re-measured by `DrawObjCellForDummies`, i.e. only for a cell DRAWN this frame. A slot
    /// filed in EnvCells none of which `env_drawn` names — and in no land cell in view — is not
    /// visited: it is not drawn this frame, and the frame that draws its cell re-measures it
    /// first. A slot filed nowhere is visited as before. `None` is ungated.
    /// **Item LW1** — the per-object degrade / CYpt pass runs for the cells
    /// the caller names and for nothing else. `render/particles.md` §3.4.2
    /// item 3: *"`RenderDeviceD3D::DrawBlock` runs `UpdateObjCell` in its first
    /// pass, and only for a land cell whose `IsInView` is non-zero"*;
    /// `cells.md` §3.8.2's word is that test (item LV1), and `visits.land` is
    /// its readers' list — the in-view cells of the in-view blocks, in the
    /// frame's order (item DOOR7, [`VisitOrder::land`]). `env_cells` is the
    /// frame's drawn interior cells. A cell out of view costs its one word in
    /// the land view and nothing here: none of its objects is touched. The
    /// slots no cell files are measured every pass, as before; `None` for
    /// both lists (the [`Self::update_degrades`] callers) measures every slot.
    ///
    /// Before LW1 this body walked every filed cell of every map and wrote a
    /// gate bit on every object — in view or not — then walked every slot to
    /// skip the held ones (a `resize` of two per-slot tables per frame besides).
    ///
    /// **Item DOOR7 — which visit's arm a part draws with** (`world/envcell.md` §3.13.2.1(l),
    /// A·R495): every visit re-measures and no stamp stops a later one, so the level a part
    /// draws at is the LAST write before its first draw. `visits` carries the frame's order
    /// ([`VisitOrder`]): its `land` list is `DrawBlock`'s loop 1 in frame order, so within a
    /// block the last registered in-view cell writes, and a later block's loop 1 — after the
    /// part's draw in the first block's loop 2 — does not. A part an accepted doorway walk
    /// visits (`building_cells`) takes the interior arm (`degrade_cell` 0, the per-object arm
    /// (e)) when that building pass comes at or before every registered land cell's
    /// `DrawSortCell` (`L_b` farther, or `L_b` one of them: the building draws first), else
    /// the land arm. `pass3` — this renderer draws the indoor walk (`PView::DrawCells(0)`) —
    /// makes a part in `pass3_cells` take the interior arm: that visit is the frame's last
    /// writer and precedes the *N+1* draw.
    pub fn update_degrades_where(
        &mut self,
        viewer: &Position,
        lod: &LodFrame,
        visits: Option<&VisitOrder>,
        env_cells: Option<&[u32]>,
        pass3: bool,
    ) {
        let land_cells = visits.map(|v| &v.land[..]);
        self.lod = *lod;
        *self.viewer.get_mut().expect("viewer") = Some(*viewer);
        const ADMITTED: u8 = 2;
        // Item CF2: the walk is over PARTS — `UpdateObjCell` measures each part once.
        let n = self.parts.len();
        let mut gate = std::mem::take(&mut self.degrade_gate);
        if gate.len() != n {
            gate.clear();
            gate.resize(n, 0);
        }
        let mut cell_of = std::mem::take(&mut self.degrade_cell);
        if cell_of.len() != n {
            cell_of.clear();
            cell_of.resize(n, 0);
        }
        let mut env_at = std::mem::take(&mut self.degrade_env_at);
        if env_at.len() != n {
            env_at.clear();
            env_at.resize(n, u32::MAX);
        }
        let mut admitted = std::mem::take(&mut self.degrade_admitted);
        for &p in &admitted {
            if p < n {
                gate[p] = 0;
                cell_of[p] = 0;
                env_at[p] = u32::MAX;
            }
        }
        admitted.clear();
        let mut env_parts = std::mem::take(&mut self.degrade_env_parts);
        env_parts.clear();
        let gated = land_cells.is_some() || env_cells.is_some();
        self.degrade_gated = gated;
        // Item RW3 — W12: a building shell is measured at `DrawBuilding`
        // ([`Self::measure_shells`]), not by its cell's `UpdateObjCell`.
        if let Some(cells) = land_cells {
            for &cell in cells {
                let Some(idx) = self.parts_by_land.get(&cell) else {
                    continue;
                };
                for &p in idx {
                    // Item DOOR7 — (l) outdoor 3: the part draws in the loop 2 of the FIRST
                    // block that lists it, so the last loop-1 write of THAT block is the one
                    // drawn; a nearer block's loop 1 writes after the draw.
                    if gate[p] == 0 {
                        gate[p] = ADMITTED;
                        admitted.push(p);
                        cell_of[p] = cell;
                    } else if cell_of[p] >> 16 == cell >> 16 {
                        cell_of[p] = cell;
                    }
                }
            }
        }
        if let Some(cells) = env_cells {
            for &cell in cells {
                if cell & 0xFFFF < 0x100 {
                    continue;
                }
                let Some(idx) = self.parts_by_cell.get(&cell) else {
                    continue;
                };
                // Item DOOR7: this interior visit's place in the frame — pass 3 decides the
                // one word as a visit ahead of every land draw would (the frame's last
                // writer, before the *N+1* draw); a building pass at its `DrawSortCell`.
                let at = visits.and_then(|v| {
                    if pass3 && v.pass3_cells.contains(&cell) {
                        Some(0)
                    } else {
                        v.building_cells.get(&cell).copied()
                    }
                });
                for &p in idx {
                    if gate[p] == 0 {
                        gate[p] = ADMITTED;
                        admitted.push(p);
                    }
                    if let Some(at) = at {
                        if env_at[p] == u32::MAX {
                            env_parts.push(p);
                        }
                        env_at[p] = env_at[p].min(at);
                    }
                }
            }
        }
        // Item DOOR7 — (l) outdoor 3: the interior visit's arm when it comes at or before
        // every registered land cell's `DrawSortCell` (in view or not: loop 2 draws every
        // cell's objects), else the land arm the loop above kept.
        if let Some(v) = visits {
            for &p in &env_parts {
                let at = env_at[p];
                let rep = self.parts[p].rep;
                let first_land =
                    self.filed
                        .get(&self.item_object[rep])
                        .and_then(|(_, cells, land)| {
                            land_filing_iter(cells, land)
                                .filter_map(|c| v.rank(c))
                                .min()
                        });
                if first_land.map_or(true, |l| at <= l) {
                    cell_of[p] = 0;
                }
            }
        }
        let models = std::mem::take(self.item_model.get_mut().expect("item models"));
        let origins = std::mem::take(self.item_origin.get_mut().expect("item origins"));
        let frames = std::mem::take(self.item_frame.get_mut().expect("item frames"));
        // Item BR1: the cell's `GetViewerDistance` + compare, once per cell (the
        // admitted list is filed cell by cell) — `arm` memoises the last cell's.
        let mut arm: Option<(u32, Option<(f32, Vec3)>)> = None;
        // Item PD1 / RW3 — `envcell.md` §3.13.2.1(e)/(k), `particles.md` §3.4.2: `UpdateObjCell`
        // measures an OBJECT once — its own origin distance (`CPhysicsObj::
        // UpdateViewerDistance`), shared by every part — and then its parts: the object's
        // word ([`Self::obj_measure`]) carries this pass's number, so a second part of the
        // same object reads it instead of measuring again.
        self.degrade_gen = self.degrade_gen.wrapping_add(1).max(1);
        if self.obj_measure.len() < self.next_object {
            self.obj_measure
                .resize(self.next_object, (0, f32::MAX, None));
        }
        // Item FX14 — W7: `UpdateObjCell` calls `UpdateViewerDistance` once per
        // `shadow_object_list` entry of each in-view cell, with no test on the object
        // (`render/particles.md` §3.4.3 item 2, `[A7.uoc]`): the emitter objects filed in
        // those cells are measured here whether or not a particle of theirs is live, so the
        // next sweep's `ShouldDrawParticles` reads the `CYpt` this pass wrote (§3.4.2 step 3).
        // Their live particles, filed as parts, are measured below and share the word.
        {
            let by_land = std::mem::take(&mut self.objects_by_land);
            let by_cell = std::mem::take(&mut self.objects_by_cell);
            let unfiled = std::mem::take(&mut self.objects_unfiled);
            if gated {
                for &cell in land_cells.unwrap_or(&[]) {
                    for &o in by_land.get(&cell).map(Vec::as_slice).unwrap_or(&[]) {
                        self.degrade_object(o, viewer, &origins, cell, &mut arm);
                    }
                }
                for &cell in env_cells.unwrap_or(&[]) {
                    if cell & 0xFFFF < 0x100 {
                        continue;
                    }
                    for &o in by_cell.get(&cell).map(Vec::as_slice).unwrap_or(&[]) {
                        self.degrade_object(o, viewer, &origins, cell, &mut arm);
                    }
                }
            } else {
                for (&cell, objs) in by_land.iter().chain(by_cell.iter()) {
                    for &o in objs {
                        self.degrade_object(o, viewer, &origins, cell, &mut arm);
                    }
                }
            }
            for &o in &unfiled {
                self.degrade_object(o, viewer, &origins, 0, &mut arm);
            }
            self.objects_by_land = by_land;
            self.objects_by_cell = by_cell;
            self.objects_unfiled = unfiled;
        }
        if gated {
            for &p in &admitted {
                self.degrade_part(p, viewer, &models, &origins, &frames, cell_of[p], &mut arm);
            }
            for k in 0..self.part_unfiled.len() {
                let p = self.part_unfiled[k];
                self.degrade_part(p, viewer, &models, &origins, &frames, cell_of[p], &mut arm);
            }
        } else {
            for (p, &cell) in cell_of.iter().enumerate() {
                self.degrade_part(p, viewer, &models, &origins, &frames, cell, &mut arm);
            }
        }
        *self.item_model.get_mut().expect("item models") = models;
        *self.item_origin.get_mut().expect("item origins") = origins;
        *self.item_frame.get_mut().expect("item frames") = frames;
        // Item RW3 — W9: `CShadowPart::insertion_sort` of each IN-VIEW cell's own part
        // list, in place, after its parts were measured (`envcell.md` §3.13.2.1(j)): a
        // STABLE descending sort on `CYpt`; past the (f) cell arm every key is the
        // cell's and the list stands. An out-of-view cell's list keeps its order.
        if let Some(cells) = land_cells {
            let viewer = Some(viewer);
            for &cell in cells {
                if self.cell_far(cell, viewer) {
                    continue;
                }
                // Item RR1: sorted where it lies — the list keeps its slot (the draw walk
                // reaches it by index, [`CellLists`]).
                let Some(list) = self.parts_by_land.get_mut(&cell) else {
                    continue;
                };
                // Item RORD1: the § loop itself (a list that keeps its order from frame to
                // frame is nearly sorted, so the sort costs ~n).
                if list.len() > 1 {
                    let key = &self.part_cypt;
                    insertion_sort(list, |&p| key[p]);
                }
            }
        }
        // **Item RORD2** — the same W9 for each DRAWN EnvCell (`envcell.md` §3.13.2.1(k):
        // `DrawObjCellForDummies` runs `UpdateObjCell` and then (j)'s in-place
        // `insertion_sort` when the count exceeds 1). The cell's own list, sorted where it
        // lies, so it keeps its order to the next frame that draws the cell. An EnvCell's
        // `GetViewerDistance` is 0.0: never the cell arm, always sorted.
        if let Some(cells) = env_cells {
            for &cell in cells {
                if cell & 0xFFFF < 0x100 {
                    continue;
                }
                // Out of the map for the sort (its key reads the renderer), back in place.
                let mut list = match self.parts_by_cell.get_mut(&cell) {
                    Some(l) if l.len() > 1 => std::mem::take(l),
                    _ => continue,
                };
                insertion_sort(&mut list, |&p| self.env_sort_key(p));
                if let Some(l) = self.parts_by_cell.get_mut(&cell) {
                    *l = list;
                }
            }
        }
        self.degrade_gate = gate;
        self.degrade_cell = cell_of;
        self.degrade_admitted = admitted;
        self.degrade_env_at = env_at;
        self.degrade_env_parts = env_parts;
    }

    /// One PART's `UpdateObjCell` work (`envcell.md` §3.13.2.1(f), item EM2's
    /// object CYpt): the cell arm, the object's measure, the part's distance, its
    /// degrade level, its draw frame. **Item RW3** (`render/pipeline.md` §3.10.9 (f) 3):
    /// one distance per OBJECT (its word, [`Self::obj_measure`], once per pass), one
    /// level per non-NULL part, no NoDraw skip (`particles.md` §3.4.3); the part's ONE
    /// `CYpt` and `deg_level` words and — only at a non-NULL level — its draw frame
    /// (`calc_draw_frame`, §3.13.1a). No per-level slot write.
    #[allow(clippy::too_many_arguments)]
    fn degrade_part(
        &mut self,
        pe: usize,
        viewer: &Position,
        models: &[Mat4],
        origins: &[Vec3],
        frames: &[ac_dat::setup::Frame],
        cell: u32,
        arm: &mut Option<(u32, Option<(f32, Vec3)>)>,
    ) {
        let rep = self.parts[pe].rep;
        if self.item_dead[rep] {
            return;
        }
        let shared = self.measure_object(rep, viewer, origins, cell, arm);
        // The part: the shared (d, dir) on the far arms, else the exact anchor (a).
        let (cypt, heading) = match shared {
            Some((d, dir)) => (d, dir),
            None => self.exact_anchor(rep, models, viewer),
        };
        self.measure_part(pe, cypt, heading, models, frames);
    }

    /// **Item FX14** — one emitter OBJECT's `UpdateObjCell` visit from its cell's object list
    /// (`render/pipeline.md` §3.10.9 W7–W8): its `CYpt` word only — its live particles are
    /// measured as parts by [`Self::degrade_part`].
    fn degrade_object(
        &mut self,
        object: usize,
        viewer: &Position,
        origins: &[Vec3],
        cell: u32,
        arm: &mut Option<(u32, Option<(f32, Vec3)>)>,
    ) {
        if let Some(rep) = self.emitter_rep(object) {
            self.measure_object(rep, viewer, origins, cell, arm);
        }
    }

    /// The OBJECT half of one `UpdateObjCell` visit (`envcell.md` §3.13.2.1(e)/(f)): the cell
    /// arm, then the object's `CYpt` word ([`Self::obj_measure`]) once per pass. Returns the
    /// shared far-arm `(d, dir)` its parts take, `None` on the near arm.
    fn measure_object(
        &mut self,
        rep: usize,
        viewer: &Position,
        origins: &[Vec3],
        cell: u32,
        arm: &mut Option<(u32, Option<(f32, Vec3)>)>,
    ) -> Option<(f32, Vec3)> {
        // `envcell.md` §3.13.2.1(f): `UpdateObjCell` asks the CELL first — past
        // `MAX_CELL_2D_DEGRADE_DISTANCE` every object in it takes the cell's 2-D
        // distance and direction, and the per-object arm (e) is not run; within it
        // (or indoors) (e) runs per object. Item BR1: the cell's answer once per
        // cell, and (e) only where the cell hands the object to it.
        let cell_arm = match *arm {
            Some((c, a)) if c == cell => a,
            _ => {
                let a = Self::cell_arm(cell, Some(viewer));
                *arm = Some((cell, a));
                a
            }
        };
        // Item EM2 / RW3 — `CPhysicsObj::UpdateViewerDistance` (§3.13.2.1(e)): the
        // OBJECT's `CYpt` (the 3-D length to its own origin) and its near/far split,
        // once per object per pass; under (f) the cell's distance and `dir` instead —
        // for the object and every part (`particles.md` §3.4.2 arm 3).
        let object = self.item_object[rep];
        let gen = self.degrade_gen;
        match cell_arm {
            Some((d, dir)) => {
                if let Some(m) = self.obj_measure.get_mut(object) {
                    *m = (gen, d, Some((d, dir)));
                }
                Some((d, dir))
            }
            None => match self.obj_measure.get(object) {
                Some(&(g, _, far)) if g == gen => far,
                _ => {
                    let (obj, far) = self.object_measure(rep, origins, viewer);
                    if let Some(m) = self.obj_measure.get_mut(object) {
                        *m = (gen, obj, far);
                    }
                    far
                }
            },
        }
    }

    /// **Item RW3** — the part overload's tail (`envcell.md` §3.13.2.1(b)/(c), §3.13.1a):
    /// `CYpt`, `get_degrade(CYpt / gfxobj_scale.z)` into the part's ONE `deg_level` word,
    /// and `calc_draw_frame` at `heading` — only when the selected level names a mesh.
    fn measure_part(
        &mut self,
        pe: usize,
        cypt: f32,
        heading: Vec3,
        models: &[Mat4],
        frames: &[ac_dat::setup::Frame],
    ) {
        let rep = self.parts[pe].rep;
        // §3.13.2.1(c): `get_degrade(CYpt / gfxobj_scale.z)` — the part's
        // scale as the device holds it NOW (a particle's changes every tick).
        let scale_z = models[rep].z_axis.truncate().length();
        let (level, null) = self.pick_level_at(pe, cypt, scale_z);
        self.part_level[pe] = level as u8;
        self.part_null[pe] = null;
        self.part_cypt[pe] = cypt;
        if null {
            // A NULL level never has its frame recomputed (§3.13.2.1).
            return;
        }
        // Every subset of a level is one GfxObj: its first slot is the part's frame.
        let slot = self
            .level_subsets(pe, level, false)
            .first()
            .map(|&i| self.opaque[i].slot)
            .or_else(|| {
                self.level_subsets(pe, level, true)
                    .first()
                    .map(|&i| self.deferred[i].slot)
            });
        self.part_want[pe] = slot.and_then(|slot| self.draw_frame(slot, heading, frames, models));
    }

    /// **Item RW3 — `DrawBuilding`'s shell measure** (`render/pipeline.md` §3.10.9 W12,
    /// `envcell.md` §3.13.2.1(h)): the shell part of every building the frame draws, by
    /// the no-arg part overload — the exact anchor, never a cell or object arm — once per
    /// building, whether its cell is in view or not. `cells` are the buildings' land
    /// cells.
    pub fn measure_shells(&mut self, viewer: &Position, cells: &[u32]) {
        *self.viewer.get_mut().expect("viewer") = Some(*viewer);
        let models = std::mem::take(self.item_model.get_mut().expect("item models"));
        let frames = std::mem::take(self.item_frame.get_mut().expect("item frames"));
        let shells = std::mem::take(&mut self.shell_parts_by_land);
        for cell in cells {
            for &pe in shells.get(cell).into_iter().flatten() {
                let rep = self.parts[pe].rep;
                if self.item_dead[rep] {
                    continue;
                }
                let (cypt, heading) = self.exact_anchor(rep, &models, viewer);
                self.measure_part(pe, cypt, heading, &models, &frames);
            }
        }
        self.shell_parts_by_land = shells;
        *self.item_model.get_mut().expect("item models") = models;
        *self.item_frame.get_mut().expect("item frames") = frames;
    }

    /// **Item CF2** — `get_degrade` for part `pe` at `cypt`: the selected
    /// `gfxobj[]` level and whether that level names no mesh (§3.13.3's NULL).
    /// The PLAYER's parts are pinned at level 0 without a call (§3.13.2.1(d)); a
    /// part with no table is level 0. `scale_z` is `gfxobj_scale.z` (the record's
    /// own when the live one is not positive, §3.13.2.1(c)).
    fn pick_level_at(&self, pe: usize, cypt: f32, scale_z: f32) -> (usize, bool) {
        let rep = self.parts[pe].rep;
        if self.item_player[rep] {
            return (0, false);
        }
        let Some(pd) = &self.item_degrade[rep] else {
            return (0, false);
        };
        let scale_z = if scale_z > 0.0 { scale_z } else { pd.scale_z };
        let (level, _) = pd.table.get_degrade(cypt / scale_z, &self.lod.state);
        (level, pd.table.levels[level].is_nodraw())
    }

    /// `CPhysicsPart::calc_draw_frame` (§3.13.1a) for a billboard slot: the
    /// physics frame re-aimed at `heading` by its level's mode, as the
    /// `(model, rot)` pair the builder bakes. `None` for a rigid slot — mode 1,
    /// anything outside 2–5, and every PLAYER part (`deg_mode` forced 1).
    fn draw_frame(
        &self,
        slot: usize,
        heading: Vec3,
        frames: &[ac_dat::setup::Frame],
        models: &[Mat4],
    ) -> Option<(Mat4, Mat4)> {
        let mode = self.item_mode[slot];
        if self.item_player[slot] || !(2..=5).contains(&mode) {
            return None;
        }
        let f = frames[slot];
        // The part's `gfxobj_scale` as the device holds it NOW — a particle's
        // changes every tick (`render/particles.md` §3.5), and the billboard
        // keeps it (`calc_draw_frame` re-aims `pos`; the scale is the part's).
        let m = models[slot];
        let scale = [
            m.x_axis.truncate().length(),
            m.y_axis.truncate().length(),
            m.z_axis.truncate().length(),
        ];
        let mut af =
            ac_types::Frame::new(Vec3::from(f.origin), ac_types::Quat::from_array(f.quat))?;
        if mode == 2 {
            af.set_vector_heading(heading);
        } else {
            af.rotate_around_axis_to_vector((mode - 3) as usize, heading);
        }
        let draw = ac_dat::setup::Frame {
            origin: af.origin.to_array(),
            quat: af.quat().to_array(),
        };
        Some((
            convert::model_to_world_ac(&draw, scale),
            convert::model_rotation(&draw),
        ))
    }

    /// **Item CF2 — the level a part draws** (`CPhysicsPart::Draw`'s
    /// `gfxobj[deg_level]`, `world/envcell.md` §3.13.3), for the instruments (item
    /// RW2: the draw walk reads the word itself, [`Self::draw_gates`]): part `pe`'s
    /// `deg_level` word as this frame's walk wrote it, or — from a cell whose arm is
    /// `arm` — `UpdateObjCell(cell)`'s re-pick at the cell's distance
    /// (§3.13.2.1(f)), a building shell excepted ((h)). `None` when that level
    /// names no mesh: the draw's `return`.
    fn level_in(&self, pe: usize, arm: Option<(f32, Vec3)>) -> Option<usize> {
        let rep = self.parts[pe].rep;
        let (level, null) = match arm {
            Some((d, _)) if !self.item_shell[rep] => {
                let scale_z = self.item_degrade[rep].as_ref().map_or(1.0, |pd| pd.scale_z);
                self.pick_level_at(pe, d, scale_z)
            }
            _ => (usize::from(self.part_level[pe]), self.part_null[pe]),
        };
        (!null).then_some(level)
    }

    /// Item CF2: is `slot`'s subset on the level its part draws (see
    /// [`Self::level_in`])? For the instruments only (`degrade_counts`,
    /// `debug_slots`, `debug_degrade`, the EM3 census) — no draw path asks it.
    fn slot_drawn(&self, slot: usize, arm: Option<(f32, Vec3)>) -> bool {
        self.level_in(self.item_pe[slot], arm) == Some(usize::from(self.item_level[slot]))
    }

    /// **The frame's end for this renderer's draws** (item MM6). Before MM6 this wrote the
    /// frame's billboard draw frames and the queued pose writes into the per-slot device
    /// buffer; now no slot has device words. Each draw's transform — its part's draw frame
    /// ([`Self::part_want`]) or its physics pose — went into THIS frame's per-draw words when
    /// it was recorded (`render/pipeline.md` §3.10.9 (f) 6: *"A transform exists only for a
    /// drawn part. It is made at draw time"*; `world/memory.md` S11.1 / X8). What is left is
    /// letting those words go ([`Self::end_frame`]): call it once a frame, after recording and
    /// before the submit, or before recording on a path that records no land-object pass.
    pub fn flush_draw_frames(&mut self, queue: &wgpu::Queue) {
        let _ = queue;
        self.end_frame();
    }

    /// Every slot's per-frame LOD and draw-frame state, read-only — what item
    /// WL7's measurement diffs between two cameras (`world/envcell.md`
    /// §3.13.1a/§3.13.2.1). `want` is the object arm's billboard frame from
    /// [`Self::update_degrades`]; `drawn` is what [`Self::flush_draw_frames`]
    /// last wrote (the cell arm's where it admitted the slot); `None` in both
    /// means the slot draws on its physics pose.
    pub fn debug_slots(&self) -> Vec<SlotDebug> {
        let mut mesh_of = vec![usize::MAX; self.item_parts.len()];
        let mut draw_of: Vec<Option<(usize, bool, bool)>> = vec![None; self.item_parts.len()];
        for (d, deferred) in self
            .opaque
            .iter()
            .map(|d| (d, false))
            .chain(self.deferred.iter().map(|d| (d, true)))
        {
            mesh_of[d.slot] = d.mesh;
            draw_of[d.slot] = Some((d.pipeline, deferred, d.clip));
        }
        let pipe_key: HashMap<usize, (Option<(u32, u32)>, bool)> =
            self.pipeline_ids.iter().map(|(k, v)| (*v, *k)).collect();
        let factor = |f: u32| -> wgpu::BlendFactor {
            [
                wgpu::BlendFactor::Zero,
                wgpu::BlendFactor::One,
                wgpu::BlendFactor::Src,
                wgpu::BlendFactor::OneMinusSrc,
                wgpu::BlendFactor::SrcAlpha,
                wgpu::BlendFactor::OneMinusSrcAlpha,
                wgpu::BlendFactor::Dst,
                wgpu::BlendFactor::OneMinusDst,
                wgpu::BlendFactor::DstAlpha,
                wgpu::BlendFactor::OneMinusDstAlpha,
            ]
            .into_iter()
            .find(|b| *b as u32 == f)
            .unwrap_or(wgpu::BlendFactor::Zero)
        };
        let params_at = std::mem::offset_of!(ItemUniform, params);
        let models = self.item_model.lock().expect("item models");
        // Item MM6: what a draw uses — the part's draw frame where it billboards.
        let drawn = |slot: usize| {
            (2..=5)
                .contains(&self.item_mode[slot])
                .then(|| self.part_want.get(self.item_pe[slot]).copied().flatten())
                .flatten()
        };
        (0..self.item_parts.len())
            .map(|slot| SlotDebug {
                slot,
                object: self.item_object[slot],
                part: self.item_parts[slot],
                gfx: self
                    .meshes
                    .get(mesh_of[slot])
                    .and_then(|m| m.as_ref())
                    .map_or(DataId::new(0), |m| m.gfx),
                level: self.item_level[slot],
                mode: self.item_mode[slot],
                has_table: self.item_degrade[slot].is_some(),
                shell: self.item_shell[slot],
                dead: self.item_dead[slot],
                hidden: !self.slot_drawn(slot, None),
                nodraw: self.item_nodraw[slot],
                blend: draw_of[slot]
                    .and_then(|(p, _, _)| pipe_key.get(&self.item_pipeline[slot].unwrap_or(p)))
                    .and_then(|k| k.0)
                    .map(|(s, d)| (factor(s), factor(d))),
                depth_write: draw_of[slot]
                    .and_then(|(p, _, _)| pipe_key.get(&self.item_pipeline[slot].unwrap_or(p)))
                    .is_some_and(|k| k.1),
                forced: self.item_pipeline[slot].is_some(),
                alpha_test: {
                    let p = slot * self.item_stride as usize + params_at;
                    bytemuck::pod_read_unaligned(&self.item_bytes[p..p + 4])
                },
                draw_alpha: {
                    let p = slot * self.item_stride as usize + params_at + 4;
                    bytemuck::pod_read_unaligned(&self.item_bytes[p..p + 4])
                },
                own_alpha_test: self.item_bind[slot].alpha_test,
                own_draw_alpha: self.item_bind[slot].draw_alpha,
                deferred: draw_of[slot].is_some_and(|(_, d, _)| d),
                clip: draw_of[slot].is_some_and(|(_, _, c)| c),
                cypt: self.part_key(slot),
                want: self
                    .part_want
                    .get(self.item_pe[slot])
                    .copied()
                    .flatten()
                    .map(|(m, _)| m),
                drawn: drawn(slot).map(|(m, _)| m),
                model: models[slot],
                block: self.item_block[slot],
            })
            .collect()
    }

    /// [`DegradeDebug`] for one slot — §3.13.2's decision with every input it
    /// reads, taken exactly as [`Self::pick_level_at`] takes them this frame
    /// (item DG1). The player pin is REPORTED, not applied, so the same row can
    /// be printed for a pinned slot and an unpinned one and compared.
    pub fn debug_degrade(&self, slot: usize) -> DegradeDebug {
        let model_z = {
            let models = self.item_model.lock().expect("item models");
            models[slot].z_axis.truncate().length()
        };
        let pd = self.item_degrade[slot].as_ref();
        let scale_z = if model_z > 0.0 {
            model_z
        } else {
            pd.map_or(1.0, |p| p.scale_z)
        };
        let cypt = self.part_key(slot);
        DegradeDebug {
            slot,
            object: self.item_object[slot],
            part: self.item_parts[slot],
            level: self.item_level[slot],
            cypt,
            scale_z,
            x: ((cypt / scale_z).abs() - self.lod.state.degrade_distance).max(0.0),
            bands: pd.map_or_else(Vec::new, |p| {
                p.table
                    .levels
                    .iter()
                    .map(|l| (l.min_dist, l.ideal_dist, l.max_dist, l.is_nodraw()))
                    .collect()
            }),
            selected: pd.map(|p| p.table.get_degrade(cypt / scale_z, &self.lod.state)),
            hidden: !self.slot_drawn(slot, None),
            pinned: self.item_player[slot],
        }
    }

    /// Every slot's `model` as a draw of it now carries it ([`Self::drawn_pose`], item MM6:
    /// the words a draw's [`FrameItem`] is built from — no per-slot device copy exists to read
    /// back). What a draw actually uses, where [`Self::debug_slots`]' `model` is the live pose.
    pub fn debug_read_models(&self, device: &wgpu::Device, queue: &wgpu::Queue) -> Vec<Mat4> {
        let _ = (device, queue);
        let models = self.item_model.lock().expect("item models");
        (0..self.item_parts.len())
            .map(|slot| self.drawn_pose(slot, &models))
            .collect()
    }

    /// Every live slot's `(object, part, params, mode)` as a draw of it now carries them — the
    /// slot's CPU words (item MM6), what [`Self::set_part_material`] wrote.
    pub fn debug_read_part_words(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Vec<(usize, usize, [f32; 4], [f32; 4])> {
        let _ = (device, queue);
        let bytes = &self.item_bytes;
        let params_at = std::mem::offset_of!(ItemUniform, params);
        let mode_at = std::mem::offset_of!(ItemUniform, mode);
        (0..self.item_parts.len())
            .filter(|&slot| !self.item_dead[slot])
            .map(|slot| {
                let off = slot * self.item_stride as usize;
                let p: [f32; 4] =
                    bytemuck::pod_read_unaligned(&bytes[off + params_at..off + params_at + 16]);
                let m: [f32; 4] =
                    bytemuck::pod_read_unaligned(&bytes[off + mode_at..off + mode_at + 16]);
                (self.item_object[slot], self.item_parts[slot], p, m)
            })
            .collect()
    }

    /// How many parts `object`'s live slots name (the highest part index + 1) — the part
    /// array a whole-object `SetLighting` walks. 0 for an object with no live slot.
    pub fn object_part_count(&self, object: usize) -> usize {
        self.slots_of(object)
            .iter()
            .copied()
            .filter(|&s| !self.item_dead[s])
            .map(|s| self.item_parts[s] + 1)
            .max()
            .unwrap_or(0)
    }

    /// Item DL1 (2026-10-05) — `object`'s live part-0 pose: the `model` [`Self::debug_slots`]
    /// reports for the lowest live part-0 slot `object` owns, read through the object's own
    /// slot list (`--debug-line`'s `sel … drawn`) instead of a record for every slot.
    pub fn object_part0_model(&self, object: usize) -> Option<Mat4> {
        let slot = self
            .slots_of(object)
            .iter()
            .copied()
            .filter(|&s| self.item_parts[s] == 0 && !self.item_dead[s])
            .min()?;
        Some(self.item_model.lock().expect("item models")[slot])
    }

    /// `CPhysicsPart::SetTranslucency(t)` (`render/particles.md` §3.6, [A15]):
    /// `t == 1.0` sets NoDraw; otherwise the bit is cleared and the part's
    /// copied material carries `1 − t` in all four alphas, with `has_alpha =
    /// any alpha < 1`. Only while `has_alpha` stands does `render/material.md`
    /// §3.4's bound-material arm ([`material::bound_material_forces_alpha`],
    /// A·R178) look at the surface: it binds SRCALPHA/INVSRCALPHA with alpha
    /// test off and depth write off ONLY when the surface was not already
    /// blending or was alpha-testing; a surface already blending without a test
    /// keeps its own pair, `1 − t` riding as the source factor (the portal's
    /// additive motes SUM). At `t == 0` no alpha is below 1, so `has_alpha` is
    /// clear and the arm is not taken: the part draws with its SURFACE's own
    /// state again — §3.6's "a particle whose `t` returns to the surface's own
    /// translucency restores the shared material" (item WS2: the arrival
    /// bubble's fade left every body subset depth-write-off at `t = 0`).
    /// Returns the slots written.
    pub fn set_part_translucency(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        object: usize,
        part: usize,
        t: f32,
    ) -> usize {
        let params_at = std::mem::offset_of!(ItemUniform, params);
        let alpha = (1.0 - t).clamp(0.0, 1.0);
        let has_alpha = alpha < 1.0;
        let over = self.pipeline_for(
            device,
            Some((
                wgpu::BlendFactor::SrcAlpha,
                wgpu::BlendFactor::OneMinusSrcAlpha,
            )),
            false,
        );
        let mut n = 0;
        // Item FPS1: this object's slots, not every slot in the list.
        let index = std::mem::take(&mut self.item_slots_of);
        for &slot in index.get(&object).map(Vec::as_slice).unwrap_or(&[]) {
            if self.item_parts[slot] != part || self.item_dead[slot] {
                continue;
            }
            self.item_nodraw[slot] = t >= 1.0;
            let own = self.item_bind[slot];
            let force = has_alpha
                && material::bound_material_forces_alpha(&material::BindState {
                    blend: if own.blends {
                        Some((
                            wgpu::BlendFactor::SrcAlpha,
                            wgpu::BlendFactor::OneMinusSrcAlpha,
                        ))
                    } else {
                        None
                    },
                    alpha_test_ref: if own.tests { Some(0) } else { None },
                    depth_write: true,
                    draw_alpha: 255,
                });
            self.item_pipeline[slot] = if force { Some(over) } else { None };
            // The forced arm drops the alpha test; otherwise the surface's own.
            let test = if force { -1.0 } else { own.alpha_test };
            // The material's alpha while `has_alpha` stands; the shared
            // material's (the surface's own upload) once it is clear.
            let draw = if has_alpha { alpha } else { own.draw_alpha };
            if has_alpha {
                self.part_translucency.insert(slot, alpha);
            } else {
                self.part_translucency.remove(&slot);
            }
            let p0 = slot * self.item_stride as usize + params_at;
            self.item_bytes.write(p0, bytemuck::cast_slice(&[test]));
            self.item_bytes.write(p0 + 4, bytemuck::cast_slice(&[draw]));
            n += 1;
        }
        self.item_slots_of = index;
        // Item MM6: the slot's CPU words; a draw copies them into its per-draw words.
        let _ = queue;
        n
    }

    /// Mark one object as an emitter's hidden object (`PARTICLE_EMITTER_PS`,
    /// `render/particles.md` §3.3): §3.13.2.1(e) measures its NEAR/FAR knee
    /// against `Render::particle_distance_2dsq`. Returns the slots marked.
    pub fn set_object_particle(&mut self, object: usize, on: bool) -> usize {
        let mut n = 0;
        for slot in 0..self.item_parts.len() {
            if self.item_object[slot] == object && !self.item_dead[slot] {
                self.item_particle[slot] = on;
                n += 1;
            }
        }
        // Item FX14: a `PARTICLE_EMITTER_PS` object holds its shadow-object entry from its
        // creation (`render/particles.md` §3.3 step 3), live particles or not.
        if on {
            self.file_emitter_object(object);
        } else {
            self.unfile_emitter_object(object);
        }
        n
    }

    /// `CPhysicsPart::draw_state & 1` for one part of one object: `on` = NoDraw.
    pub fn set_part_nodraw(&mut self, object: usize, part: usize, on: bool) -> usize {
        let mut n = 0;
        // Item FPS1: this object's slots, not every slot in the list.
        let index = std::mem::take(&mut self.item_slots_of);
        for &slot in index.get(&object).map(Vec::as_slice).unwrap_or(&[]) {
            if self.item_parts[slot] == part && !self.item_dead[slot] {
                self.item_nodraw[slot] = on;
                n += 1;
            }
        }
        self.item_slots_of = index;
        n
    }

    /// **A part's private `CMaterial`** — `render/lighting.md` §3.6.10, bound by
    /// `CPhysicsPart::Draw` through `SetCurrentMaterial`, which switches BOTH colour
    /// sources to `FromMaterial`. `Some((luminosity, diffuse))` makes every subset of
    /// `part` of `object` draw with `C_D = diffuse`, `C_A = (1, 1, 1)` (the material's
    /// `Ambient`, which neither setter writes), `C_E = luminosity` — unless the subset's
    /// own `CSurface.luminosity > 0`, which `RenderMeshSubset` stamps over the emissive —
    /// and the material's alpha `1 − curTranslucency` (this family never writes
    /// translucency: 1.0, or the part's own `1 − t` while it carries one — item CLONE1).
    /// `None` drops it: the vertex sources and the surface's own luminosity come back, and
    /// its own alpha unless the part carries a translucency. Only those four words are written. Returns the slots touched.
    pub fn set_part_material(
        &mut self,
        queue: &wgpu::Queue,
        object: usize,
        part: usize,
        material: Option<(f32, f32)>,
    ) -> usize {
        let params_at = std::mem::offset_of!(ItemUniform, params);
        let mode_at = std::mem::offset_of!(ItemUniform, mode);
        let mut n = 0;
        for slot in 0..self.item_parts.len() {
            if self.item_object[slot] != object
                || self.item_parts[slot] != part
                || self.item_dead[slot]
            {
                continue;
            }
            let off = slot * self.item_stride as usize;
            let p = off + params_at;
            let m = off + mode_at;
            let bytes = &self.item_bytes;
            let [_, surface_lum] = *self.part_material_orig.entry(slot).or_insert_with(|| {
                let f: &[f32] = bytemuck::cast_slice(&bytes[p + 4..p + 12]);
                [f[0], f[1]]
            });
            // Item CLONE1: `Diffuse.a` is the part's translucency's (`1 − curTranslucency`,
            // §3.6.10), which neither arm touches; with none it is the material's 1.0 and,
            // dropped, the surface's own upload.
            let held = self.part_translucency.get(&slot).copied();
            let (alpha, emissive, flag, diffuse) = match material {
                Some((lum, dif)) => {
                    let emissive = if surface_lum > 0.0 { surface_lum } else { lum };
                    (held.unwrap_or(1.0), emissive, 1.0, dif)
                }
                None => {
                    self.part_material_orig.remove(&slot);
                    let own = self.item_bind[slot].draw_alpha;
                    (held.unwrap_or(own), surface_lum, 0.0, 0.0)
                }
            };
            self.item_bytes
                .write(p + 4, bytemuck::cast_slice(&[alpha, emissive]));
            self.item_bytes
                .write(m + 8, bytemuck::cast_slice(&[flag, diffuse]));
            n += 1;
        }
        // Item MM6: the slot's CPU words; a draw copies them into its per-draw words.
        let _ = queue;
        n
    }

    /// How many item slots this frame's [`Self::update_degrades`] is skipping,
    /// and how many carry a table at all — the numbers a gate and the debug
    /// toggle want to report.
    pub fn degrade_counts(&self) -> (usize, usize) {
        (
            (0..self.item_pe.len())
                .filter(|&s| !self.slot_drawn(s, None))
                .count(),
            self.item_degrade.iter().filter(|d| d.is_some()).count(),
        )
    }

    /// A pose writer rewrote `slot`'s physics `(model, rot)`: keep the rotation (a slot that
    /// stops billboarding goes back on it) and — for a billboard slot — take its physics
    /// frame back off the pair.
    fn note_pose(&self, slot: usize, model: Mat4, rot: Mat4) {
        self.item_rot.lock().expect("item rots")[slot] = rot;
        if (2..=5).contains(&self.item_mode[slot]) {
            let q = glam::Quat::from_mat4(&rot);
            self.item_frame.lock().expect("item frames")[slot] = ac_dat::setup::Frame {
                origin: model.w_axis.truncate().to_array(),
                quat: [q.w, q.x, q.y, q.z],
            };
        }
    }

    /// Rewrite every item's `model` / `rot` pair from a per-PART transform list
    /// — `physics/animation.md` §3.10's pose write (item MM6: the slots' CPU pose; each draw
    /// carries it to the device in its per-draw words).
    ///
    /// `parts[i]` is part `i`'s `(model, rot)`, in the same part indexing
    /// [`DrawItem::part`] carries; one part is several subsets and they all take
    /// its matrices. Nothing else in the item block moves — material, lights,
    /// blend state and the index range are all still the ones baked at
    /// creation, which is what makes this cheap enough to do per step.
    ///
    /// A slot whose part is outside `parts` is left alone, which is §3.10's law
    /// 3 (*"the tail is not reset"*) expressed at the GPU rather than at the
    /// pose.
    pub fn set_part_transforms(&self, queue: &wgpu::Queue, parts: &[(Mat4, Mat4)]) {
        let mut models = self.item_model.lock().expect("item models");
        for (slot, &part) in self.item_parts.iter().enumerate() {
            let Some((model, rot)) = parts.get(part) else {
                continue;
            };
            models[slot] = *model;
            self.note_pose(slot, *model, *rot);
        }
        let _ = queue;
    }

    /// Move ONE placed object — every subset whose [`DrawItem::object`] is
    /// `object` — by a rigid `delta` applied in front of the transforms it was
    /// uploaded with: `model = delta · base_model`, `rot = R(delta) · base_rot`.
    ///
    /// This is `physics/animation.md` §3.11's `draw_pos` copy for a body the
    /// local simulation moves: the sweep commits the object position at most
    /// 30 times a second, the draw reads it every frame, and nothing is
    /// re-instantiated to do so. Before it existed the player's own body could
    /// only move when the whole dynamics list was rebuilt on its 250 ms
    /// cadence — a metre per pop at a run, which is what "teleports two feet"
    /// looked like.
    ///
    /// `delta` is `M(now) · M(uploaded)⁻¹` for the OBJECT's own frame (both
    /// through `convert::model_to_world_ac` at unit scale), so each part's
    /// baked placement inside the object is preserved: `delta · (M(uploaded) ·
    /// L_part) = M(now) · L_part`. The rotation applied to `rot` is `delta`'s
    /// upper 3×3, which for a rigid delta is exactly the object's turn.
    ///
    /// Returns how many item slots were rewritten — 0 says the object is not in
    /// this list, which a caller should treat as "rebuild", never as "moved".
    pub fn set_object_delta(&self, queue: &wgpu::Queue, object: usize, delta: Mat4) -> usize {
        let rot_delta = Mat4::from_mat3(glam::Mat3::from_mat4(delta));
        let mut n = 0;
        let mut models = self.item_model.lock().expect("item models");
        let mut origins = self.item_origin.lock().expect("item origins");
        // Item FPS1: this object's slots, not every slot in the list.
        for &slot in self.slots_of(object) {
            let (base_model, base_rot) = self.item_base[slot];
            let model = delta * base_model;
            let rot = rot_delta * base_rot;
            models[slot] = model;
            self.note_pose(slot, model, rot);
            origins[slot] = delta.transform_point3(self.item_origin_base[slot]);
            n += 1;
        }
        let _ = queue;
        n
    }

    /// **Item CR3 — a CELL CHANGE for uploaded objects: their slots re-expressed
    /// in `cell`'s landblock, nothing re-created.** `CellManager::ChangePosition`'s
    /// crossing path (`world/crossing.md` §1.2) moves the player's `CPhysicsObj`
    /// to its new cell and keeps its parts, materials and textures; retail
    /// rebuilds 0 objects on a crossing (§1.5 step 16 drains the lost-cell table
    /// for the ENTERING blocks' dynamics; the player is in neither set). Here
    /// every number a slot holds block-local — the baked model and origin
    /// (`item_base`, `item_origin_base`), the live pose (`item_model`,
    /// `item_origin`, `item_frame`), a billboard frame (`item_want`) — takes the
    /// one delta `camera.md` §3.13.2 names (`(old_block − new_block)·192`, exact
    /// to the bit), the slot's [`DrawItem::block`] becomes `cell` and its CPU words'
    /// block-row index follows (item MM6: the next draw carries both). One
    /// unreferenced-row scan for the set.
    /// Returns the slots re-celled; 0 when no object is in the list.
    ///
    /// Before CR3 the player family's block change (item TE1) REPLACED the
    /// family through the incremental plan — the dressed body's materials
    /// decoded and its textures re-uploaded on every landblock crossing,
    /// `dyn-add` 9–12 ms on each recorded walked crossing.
    pub fn set_objects_block(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        objects: &[usize],
        cell: u32,
    ) -> usize {
        let mut n = 0;
        let stride = self.item_stride as usize;
        let block_at = std::mem::offset_of!(ItemUniform, block);
        let index = std::mem::take(&mut self.item_slots_of);
        for &object in objects {
            for &slot in index.get(&object).map(Vec::as_slice).unwrap_or(&[]) {
                if self.item_dead[slot] {
                    continue;
                }
                let old = self.item_block[slot];
                if old >> 16 == cell >> 16 {
                    // The same landblock: a cell change within it moves nothing
                    // block-local; the slot's block word alone follows.
                    self.item_block[slot] = cell;
                    n += 1;
                    continue;
                }
                let off = Vec3::from(space::block_delta(cell, old));
                let (mut base_model, base_rot) = self.item_base[slot];
                base_model.w_axis += off.extend(0.0);
                self.item_base[slot] = (base_model, base_rot);
                self.item_origin_base[slot] += off;
                let pe = self.item_pe[slot];
                if self.parts.get(pe).is_some_and(|e| e.rep == slot) {
                    if let Some(Some((m, _))) = self.part_want.get_mut(pe) {
                        m.w_axis += off.extend(0.0);
                    }
                }
                let (model, rot) = {
                    let mut models = self.item_model.lock().expect("item models");
                    let rots = self.item_rot.lock().expect("item rots");
                    let mut origins = self.item_origin.lock().expect("item origins");
                    models[slot].w_axis += off.extend(0.0);
                    origins[slot] += off;
                    (models[slot], rots[slot])
                };
                // The live pose, re-expressed (`note_pose` keeps `item_frame` with it); the
                // next draw carries it (item MM6).
                self.note_pose(slot, model, rot);
                self.item_block[slot] = cell;
                let bi = self.block_index(cell);
                let at = slot * stride + block_at;
                if at + 16 <= self.item_bytes.len() {
                    let word: [u32; 4] = [bi, 0, 0, 0];
                    self.item_bytes.write(at, bytemuck::bytes_of(&word));
                }
                n += 1;
            }
        }
        self.item_slots_of = index;
        if n > 0 {
            self.free_unreferenced_blocks();
        }
        let _ = (device, queue);
        n
    }

    /// Rewrite ONE placed object's items from a per-PART transform list —
    /// [`Self::set_part_transforms`] scoped to `object`, for a merged scene
    /// where `part` alone cannot address anything (see [`DrawItem::object`]).
    ///
    /// This is what plays an animated DYNAMIC on screen: a door's `On`/`Off`
    /// (`physics/animation.md` §3.10's pose write) arrives at the device as
    /// the same `(model, rot)` pair per part that the scene builder baked at
    /// rest, and every subset of that part takes it. A part outside `parts` is
    /// left at its baked pose (§3.10 law 3). Returns how many item slots were
    /// written — a caller that gets 0 has no such object uploaded.
    pub fn set_object_part_transforms(
        &self,
        queue: &wgpu::Queue,
        object: usize,
        parts: &[(Mat4, Mat4)],
    ) -> usize {
        let mut n = 0;
        let mut models = self.item_model.lock().expect("item models");
        // Item FPS1: this object's slots, not every slot in the list.
        for &slot in self.slots_of(object) {
            let Some((model, rot)) = parts.get(self.item_parts[slot]) else {
                continue;
            };
            models[slot] = *model;
            self.note_pose(slot, *model, *rot);
            n += 1;
        }
        let _ = queue;
        n
    }

    /// **A mover's pose, exactly as the scene builder bakes it** (item HH5,
    /// `physics/animation.md` §3.10/§3.14: the part frames recomputed
    /// absolutely from the object's frame every tick): `parts` is the object's
    /// instantiation at its fresh frame — one `(model, rot)` per part through
    /// `convert::model_to_world_ac` / `model_rotation`, the same arithmetic
    /// `build_scene` ran at upload, so a posed object and a freshly built one
    /// hold bit-identical models — and `origin` is the object's fresh origin
    /// (`world/envcell.md` §3.13.2.1(e)'s object anchor), both block-local to
    /// the block the object was UPLOADED in (the caller takes the fresh frame
    /// into it by one `get_block_offset`, as the player's pose does). Returns
    /// the slots written; 0 says the object is not in this list.
    pub fn set_object_pose(
        &self,
        queue: &wgpu::Queue,
        object: usize,
        parts: &[(Mat4, Mat4)],
        origin: [f32; 3],
    ) -> usize {
        let n = self.set_object_part_transforms(queue, object, parts);
        if n > 0 {
            let mut origins = self.item_origin.lock().expect("item origins");
            // Item FPS1: this object's slots, not every slot in the list.
            for &slot in self.slots_of(object) {
                origins[slot] = Vec3::from(origin);
            }
        }
        n
    }

    /// Write the frame's view→clip matrix (in the VIEWER's block space), the
    /// pass's sun and ambient, and this frame's block-delta table against
    /// `viewer_cell` — `Render::viewer_pos.objcell_id`. Per-item model
    /// matrices and bind states are baked at creation, block-local; the delta
    /// is what puts each of them in the viewer's block this frame
    /// (`camera.md` §3.13.2, §3.13.5: computed every frame, unconditionally).
    pub fn set_view_proj(&self, queue: &wgpu::Queue, vp: Mat4, sky: &SkyParams, viewer_cell: u32) {
        let d = glam::Vec3::from(sky.dir_to_sun).normalize();
        let g = Globals {
            view_proj: vp.to_cols_array(),
            sun_dir: [d.x, d.y, d.z, 0.0],
            sun_color: [sky.sun_color[0], sky.sun_color[1], sky.sun_color[2], 0.0],
            ambient: [sky.ambient[0], sky.ambient[1], sky.ambient[2], 0.0],
            // §3.7.1: `BeginScene`'s one bias on every sampler, every frame.
            lod_bias: [self.prefs.lod_bias(), 0.0, 0.0, 0.0],
            land_sun: [sky.land_sun[0], sky.land_sun[1], sky.land_sun[2], 0.0],
            fog: [[0.0; 4]; 3],
        };
        // Everything before the fog: `set_fog` owns the rest (lighting.md §3.8).
        let fog_at = std::mem::offset_of!(Globals, fog);
        // Item PF1: each range is written only when its bytes differ from what it holds.
        write_if_changed(
            self.uploads.as_ref(),
            queue,
            &self.globals,
            0,
            &bytemuck::bytes_of(&g)[..fog_at],
            &self.last_globals,
        );
        // Item RR4: the viewer's cell, which each draw's block delta is taken against at the
        // draw (no table over the resident blocks, `render/pipeline.md` §3.10.9 W10).
        *self.frame_viewer.lock().expect("frame viewer") = Some(viewer_cell);
    }

    /// **One sky object's per-frame state** (`render/sky.md` §3.6.1/§3.6.2), on
    /// a [`Self::new_sky_pass`] renderer: every slot of `object` takes the
    /// part's three terms — with a private `CMaterial` bound, `C_D = diffuse`
    /// and `C_A = (1, 1, 1)` (its `Ambient`, which no setter writes — A·R166,
    /// `lighting.md` §3.6.10), the alpha `1 − translucency`, and `C_E = luminosity` unless
    /// the subset's OWN `CSurface.luminosity` is `> 0`, which
    /// `RenderMeshSubset` stamps over the emissive for that draw; without one,
    /// the vertex sources and the surface's own terms — its NoDraw bit. Its GfxObj's
    /// `m_vUVDelta` (§3.6.2) is no longer written here: the draw reads the one registry
    /// per subset on every renderer ([`Self::set_uv_deltas`], item TEXV1). A renderer
    /// that is not a sky pass ignores the call.
    pub fn set_sky_object(
        &mut self,
        queue: &wgpu::Queue,
        object: usize,
        terms: &ac_world::sky::PartTerms,
    ) {
        let Some(sky) = self.sky.as_mut() else {
            return;
        };
        let params_at = std::mem::offset_of!(ItemUniform, params);
        let sky_at = std::mem::offset_of!(ItemUniform, sky);
        let material = terms.has_material();
        for slot in 0..self.item_object.len() {
            if self.item_object[slot] != object || self.item_dead[slot] {
                continue;
            }
            sky.nodraw[slot] = terms.no_draw;
            let [surface_lum, surface_alpha] = sky.surface[slot];
            let emissive = if surface_lum > 0.0 {
                surface_lum
            } else if material {
                terms.luminosity
            } else {
                surface_lum
            };
            let alpha = if material {
                1.0 - terms.translucency
            } else {
                surface_alpha
            };
            let words = [
                f32::from(u8::from(material)),
                if material { terms.diffuse } else { 1.0 },
                0.0,
                0.0,
            ];
            let off = slot * self.item_stride as usize;
            let p = off + params_at;
            // Only the words this call owns — `params.y`/`.z` and `sky` (item MM6: the slot's
            // CPU words; the draw carries them, with the live pose, in its per-draw words).
            let pair = [alpha, emissive];
            self.item_bytes.write(p + 4, bytemuck::cast_slice(&pair));
            self.item_bytes
                .write(off + sky_at, bytemuck::cast_slice(&words));
        }
        let _ = queue;
    }

    /// **`GameSky::Draw(0)`'s pass 0** (`render/sky.md` §3.2–§3.3; `render/pipeline.md`
    /// §3.10.9 W5) into an already-begun pass: `DrawRecursive` over each sky object — its
    /// part array, then its children's, an emitter's particle parts among them
    /// (`render/particles.md` §3.10 item 4) — which is this renderer's part order. **Item
    /// RW5:** each part takes `CPhysicsPart::Draw`'s gates as any object's part does
    /// ([`Self::draw_gates`], item RW2): NoDraw, the frame stamp, the `deg_level` word
    /// `UpdateViewerDistanceRecursive` left, ONE `viewconeCheck` of the level's drawing
    /// sphere; then its subsets, all inline, the pipelines ALWAYS / no depth write. No list
    /// is built: the walk reads the parts in place. `views` is the indoor frame's outside
    /// view (§3.3: `DrawMesh` with a non-null `PortalList` accepts or rejects the WHOLE
    /// GfxObj by `viewconeCheck` per view and draws it whole — no scissor, item PV1,
    /// `envcell.md` §3.11.3); outdoors (item PF5) the one default view, under which the mesh
    /// is offered once and `viewconeCheck` still rejects it (`render/pipeline.md`
    /// §3.10.6.1(c)). `None` accepts every mesh.
    pub fn record_sky(&self, pass: &mut wgpu::RenderPass<'_>, views: Option<&[Vec<glam::Vec4>]>) {
        self.record_sky_parts(pass, views, None);
    }

    /// **`GameSky::Draw(1)`'s pass 1** — `DrawObjCellForDummies(after_sky_cell)`
    /// (`render/sky.md` §3.2; `world/objects.md` §3.8.2(f); `render/pipeline.md` §3.10.9 W5):
    /// the cell's part list `insertion_sort`ed IN PLACE, descending `CYpt` and stable
    /// (`world/envcell.md` §3.13.2.1(j)) — the list persists and each draw re-orders it —
    /// then `DrawPartCell` ascending, each part through [`Self::draw_gates`] (item RW5).
    pub fn record_sky_cell(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        views: Option<&[Vec<glam::Vec4>]>,
    ) {
        let Some(sky) = &self.sky else {
            return;
        };
        let mut order = sky.cell_order.lock().expect("sky cell order");
        if order.len() != self.parts.len() {
            order.clear();
            order.extend(0..self.parts.len());
        }
        if order.len() > 1 {
            // `CShadowPart::insertion_sort` breaks on `≤`: equal keys keep the list's order.
            // Item RORD1: the § loop itself.
            insertion_sort(&mut order, |&pe| self.part_cypt_of(pe));
        }
        self.record_sky_parts(pass, views, Some(&order));
    }

    /// **Item RW5** — W5's part walk for both sky passes: `order` the parts' order (pass 1's
    /// sorted cell list), `None` the part array's own (pass 0).
    fn record_sky_parts(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        views: Option<&[Vec<glam::Vec4>]>,
        order: Option<&[usize]>,
    ) {
        let Some(sky) = &self.sky else {
            return;
        };
        // §3.3: an outside view with no region accepts no mesh.
        if views.is_some_and(|v| v.is_empty()) {
            return;
        }
        // The installed view: `Render::PortalList` for this draw. Every sky slot is filed in
        // the ONE sky block (`render/sky.md` §3.4(c): each object carries the viewer's cell),
        // so with no viewer set the block term is that block's to itself — zero.
        let viewer = *self.viewer.lock().expect("viewer");
        let block = viewer
            .map(|v| v.objcell.raw())
            .or_else(|| self.item_block.first().copied())
            .unwrap_or(0);
        self.set_land_views(block, views.unwrap_or(&[]));
        // W16 / W21: the sky's parts are in no other walk, so one stamp generation per pass.
        let stamp = Stamp::default();
        // Item FX11 / RR1: the parts are gated in walk order under the views and matrices of
        // the pass's ONE context, which the recording reads too — nothing locks them twice.
        let ctx = self.frame_ctx();
        let draws: Vec<&Draw> = {
            let (views, models) = (&*ctx.views, &*ctx.models);
            let gates = |pe: usize| -> &[usize] {
                // (1) NoDraw — `sky.md` §3.6.1 gate (b): the bit a translucency of 1.0 set.
                if sky.nodraw[self.parts[pe].rep] {
                    return &[];
                }
                // [DERIVED — `render/sky.md` §3.4 tests a sky part with its drawing sphere; a part
                // with none (a leaf-rooted drawing BSP) is ACCEPTED, the object pass's reading
                // (`dat/gfxobj.md` §3.6.1: retail tests uninitialised leaf bytes). Item FX1.]
                match self.draw_gates(pe, &stamp, views, models, |s| self.item_cone[s], |_| true) {
                    Some((opaque, _)) => {
                        self.stamp_part(pe, NO_CELL, &stamp);
                        opaque
                    }
                    None => &[],
                }
            };
            match order {
                Some(order) => order
                    .iter()
                    .flat_map(|&pe| gates(pe))
                    .map(|&i| &self.opaque[i])
                    .collect(),
                None => (0..self.parts.len())
                    .flat_map(gates)
                    .map(|&i| &self.opaque[i])
                    .collect(),
            }
        };
        self.mark_site(SITE_SKY);
        self.record_list(pass, draws, &ctx);
    }

    /// `pipeline.md` §3.7.1's other writer of the bias: `CreatureMode::Render`
    /// forces −1.4 on all sixteen samplers while drawing the character
    /// preview whenever `Render.TextureFiltering < 2` — a caller drawing that
    /// preview writes it here after [`Self::set_view_proj`].
    /// Item UB1: make this renderer one of a family whose writes land in ONE upload per
    /// frame ([`crate::upload`]). The family's owner calls [`crate::upload::FrameUploads::submit`]
    /// after its last write and before its frame's submit.
    pub fn set_uploads(&mut self, uploads: crate::upload::SharedUploads) {
        self.uploads = Some(uploads);
    }

    /// Item UB1: land the family's recorded writes now (a readback reads the device).
    pub fn submit_uploads(&self) {
        if let Some(u) = &self.uploads {
            u.lock().expect("frame uploads").submit();
        }
    }

    pub fn set_lod_bias(&self, queue: &wgpu::Queue, bias: f32) {
        let at = std::mem::offset_of!(Globals, lod_bias) as u64;
        // Item PF1: this overwrites part of `set_view_proj`'s range — its shadow is stale.
        self.last_globals.lock().expect("last globals").clear();
        crate::upload::write(
            self.uploads.as_ref(),
            queue,
            &self.globals,
            at,
            bytemuck::cast_slice(&[bias, 0.0, 0.0, 0.0]),
        );
    }

    /// `lighting.md` §3.8: this frame's fog states and the eye the radial
    /// distance is measured from. A renderer nobody calls this on keeps the
    /// zeroed tail — FOGENABLE off.
    pub fn set_fog(&self, queue: &wgpu::Queue, fog: &crate::fog::FogFrame) {
        let at = std::mem::offset_of!(Globals, fog) as u64;
        // Item PF1: written only when the fog's bytes change.
        write_if_changed(
            self.uploads.as_ref(),
            queue,
            &self.globals,
            at,
            bytemuck::cast_slice(&fog.uniform()),
            &self.last_fog,
        );
    }

    /// The landblocks this list's items and lights are measured from — the
    /// delta table's rows, in slot order.
    pub fn blocks(&self) -> &[u32] {
        &self.blocks
    }

    /// Submit `draws` in order. **Item CF2:** every caller hands in the subsets
    /// of the level each part's word names ([`Self::drawn_at`] /
    /// [`Self::level_in`]) — the level was decided where the part was read off
    /// its cell's list, so nothing here tests a level.
    /// **Item RR1:** the matrices are the walk's ([`FrameCtx`], taken once a frame).
    fn record_list<'a, I: IntoIterator<Item = &'a Draw>>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        draws: I,
        ctx: &FrameCtx,
    ) {
        self.record_list_lit(pass, draws, ctx, PassLight::Slot);
    }

    /// [`Self::record_list`] inside one of `lighting.md` §3.6.1's two passes (item DOOR2):
    /// every draw takes `light`, the pass's regime, not its slot's.
    fn record_list_lit<'a, I: IntoIterator<Item = &'a Draw>>(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        draws: I,
        ctx: &FrameCtx,
        light: PassLight,
    ) {
        let mut frame = ctx.frame.borrow_mut();
        let mut rec = Recording::open(&mut frame);
        for d in draws {
            self.record_draw(pass, ctx, &mut frame, &mut rec, d, None, light);
        }
        self.close_recording(&mut frame, rec);
    }

    /// **Item RR3** — one draw into an open [`Recording`] (`render/pipeline.md` §3.10.9.1 CLIENT
    /// (1)): its 64-byte matrix and the two indices of its row, nothing else of the slot read.
    /// The terms are the material's (its bind group, made once) unless the slot's resolved word
    /// says they differ — then this frame's override entry (CLIENT (3)); a lit slot's ≤ 8
    /// lights a set (CLIENT (4)). The word is resolved at the slot's first draw after its
    /// words change ([`Self::slot_word`]). **Item DOOR2:** `light` is the pass's regime
    /// ([`PassLight`]) — a land pass names no light set, a cell pass names the part's
    /// selection; [`PassLight::Slot`] keeps the slot's own.
    #[allow(clippy::too_many_arguments)]
    fn record_draw(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        ctx: &FrameCtx,
        frame: &mut FrameItems,
        rec: &mut Recording,
        d: &Draw,
        pose: Option<Mat4>,
        light: PassLight,
    ) {
        // `draw_state & 1` (NoDraw) and a removed slot: not recorded at all,
        // and nothing it would have bound is bound.
        if self.item_dead[d.slot] || self.item_nodraw[d.slot] {
            return;
        }
        // `sky.md` §3.6.1 gate (b): `CPhysicsPart::Draw` skips a part whose
        // `draw_state & 1` (NoDraw) a translucency of 1.0 set.
        if self.sky.as_ref().is_some_and(|s| s.nodraw[d.slot]) {
            return;
        }
        // `material.md` §3.7(j): a shell subset's two draws — the inline one
        // only inside an open window, the deferred one only outside it.
        let open = self.window_open.load(std::sync::atomic::Ordering::Relaxed);
        match d.window {
            Window::Open if !open => return,
            Window::Closed if open => return,
            _ => {}
        }
        // §3.4's CMaterial-override arm: the slot's private material blends
        // SRCALPHA/INVSRCALPHA over its surface's own class.
        let pipe = self.item_pipeline[d.slot].unwrap_or(d.pipeline);
        if pipe != rec.pipeline {
            crate::passbinds::pipeline(pass, &self.pipelines[pipe]);
            if !rec.globals {
                crate::passbinds::group(pass, 0, &self.globals_bind);
                rec.globals = true;
            }
            rec.pipeline = pipe;
        }
        if d.mesh != rec.bound {
            let m = self.meshes[d.mesh].as_ref().expect("a live draw's mesh");
            crate::passbinds::vertex(pass, &m.vertices);
            crate::passbinds::index(pass, &m.indices, wgpu::IndexFormat::Uint16);
            rec.bound = d.mesh;
        }
        if d.mat_bind != rec.mat {
            let (tex, sampler) = self.material_bind(d.mat_bind);
            crate::passbinds::group(pass, 2, &tex);
            crate::passbinds::group(pass, 3, sampler);
            rec.mat = d.mat_bind;
        }
        // Item PF4: a lit indoor object drawn this frame takes its selection (§3.2.2).
        // **Item DOOR2** (`lighting.md` §3.6.1): in a cell pass EVERY object part does —
        // `minimize_object_lighting` runs because the pass cleared `useSunlight`, whichever
        // cell the object stands in; in a land pass none does.
        let selects = match light {
            PassLight::Cell => true,
            PassLight::Land => false,
            PassLight::Slot => self.item_lit_object[d.slot],
        };
        if selects {
            let mut g = self.lit_drawn.lock().expect("lit drawn");
            let (list, flag) = &mut *g;
            if flag.len() <= d.slot {
                flag.resize(self.item_parts.len().max(d.slot + 1), false);
            }
            if !flag[d.slot] {
                flag[d.slot] = true;
                list.push(d.slot);
            }
        }
        // `objects.md` §3.8.2(a): the stamp is written inside
        // `DrawMeshInternal`, "at the moment a mesh is actually
        // submitted" — so DO1's trace is taken here and nowhere else.
        if self.trace_on.load(std::sync::atomic::Ordering::Relaxed) {
            self.trace.lock().expect("trace").push(Submit {
                object: self.item_object[d.slot],
                part: self.item_parts[d.slot],
                slot: d.slot,
                cell: self.trace_cell.load(std::sync::atomic::Ordering::Relaxed),
                deferred: self
                    .trace_deferred
                    .load(std::sync::atomic::Ordering::Relaxed),
                clip: d.clip,
                group: self.trace_group.load(std::sync::atomic::Ordering::Relaxed),
                scissor: *self.trace_scissor.lock().expect("trace scissor"),
                site: self.trace_site.load(std::sync::atomic::Ordering::Relaxed),
                cone: self.item_cone[d.slot].is_some(),
                room: self.item_room[d.slot],
                particle: self.item_particle[d.slot],
                seq: TRACE_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            });
        }
        // Item MM6: this draw's words, appended to the frame's chunk.
        let full = frame.chunks.last().map_or(true, |c| frame.used == c.cap);
        if full {
            self.land_frame_items(frame, &mut rec.staged, rec.staged_at);
        }
        let chunk = self.frame_chunk(frame);
        let entry = frame.used;
        frame.used += 1;
        if rec.staged.is_empty() {
            rec.staged_at = (chunk, entry);
        }
        // Item RR3: the matrix and the slot's resolved word; the terms and the lights are read
        // only for a slot that has them.
        let word = self.slot_word(d.slot, d.mat_bind);
        let model = pose.unwrap_or_else(|| self.drawn_pose(d.slot, &ctx.models));
        let m = Self::frame_item(word, &ctx.deltas, model);
        let c = &mut frame.chunks[chunk];
        // **Item TEXV1 — `RenderMeshSubset`'s per-subset read** (`render/sky.md` §3.6.2):
        // `if (mesh->m_bUseUVAnimation)` stage 0 takes the mesh's `m_vUVDelta` as a pure
        // translation (`D3DTS_TEXTURE0`, `COUNT3`: `(s + dU, t + dV)`), else none. The mesh is
        // the GfxObj's ([`GpuMesh::gfx`]); the delta is the one registry's for that GfxObj,
        // whichever renderer, pass or object draws it — one lookup per subset, into the
        // frame's list (empty on a frame with no registered GfxObj: no read at all).
        let scroll = if ctx.uv.is_empty() {
            None
        } else {
            self.meshes[d.mesh]
                .as_ref()
                .and_then(|m| ctx.uv.get(&m.gfx))
                .copied()
        };
        let over = match scroll {
            Some([du, dv]) => {
                let mut t = self.item_bytes.terms(d.slot);
                t.sky[2] = du;
                t.sky[3] = dv;
                c.intern_terms(t) + 1
            }
            None if word & SLOT_OVER != 0 => c.intern_terms(self.item_bytes.terms(d.slot)) + 1,
            None => 0,
        };
        // Item DOOR2: a land pass arms the sun alone (§3.6.1) and names no set; a cell pass
        // names the part's selection; a slot-regime draw (a room's `minimize_envcell_lighting`
        // arm, a batched or `CreatureMode` draw) its own lights — never a selection a cell pass
        // made for an object the slot itself does not light.
        let named = match light {
            PassLight::Land => false,
            PassLight::Cell => true,
            PassLight::Slot => self.item_lit_object[d.slot] || self.item_room[d.slot],
        };
        let set = if named && word & SLOT_LIT != 0 {
            self.light_set(d.slot, &ctx.deltas)
                .map_or(0, |l| c.place_set(l) + 1)
        } else {
            0
        };
        if selects {
            c.entry_set.insert(entry, set);
            frame.lit.entry(d.slot).or_default().push((chunk, entry));
        }
        rec.staged.push(FrameItem::new(m, over, set, light));
        let key = (u64::from(frame.gen) << 32) | chunk as u64;
        if rec.items != key {
            crate::passbinds::group(pass, 1, &frame.chunks[chunk].bind);
            rec.items = key;
        }
        // Item DE2: the item is the instance; `vs_main` reads `items[instance_index]`.
        pass.draw_indexed(d.range.clone(), 0, entry..entry + 1);
    }

    /// Item RR3: an open [`Recording`]'s staged entries landed, and its list handed back to
    /// the frame for the next.
    fn close_recording(&self, frame: &mut FrameItems, mut rec: Recording) {
        self.land_frame_items(frame, &mut rec.staged, rec.staged_at);
        frame.staged = rec.staged;
    }

    /// Record the opaque static draws into an already-begun pass (after
    /// terrain — pipeline.md §3.6 order): every part, in part order, at the level
    /// its word names (item CF2). A renderer with a cell clip armed records nothing
    /// here — **item RW5:** its cells are `PView::DrawCells`' walk
    /// (`renderer::record_world`: [`Self::room_walls`], [`Self::room_objects`]),
    /// whose deferred subsets go to the frame's ONE clip list and ONE alpha list.
    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.clip.is_some() {
            return;
        }
        let ctx = self.frame_ctx();
        self.record_list(
            pass,
            (0..self.parts.len())
                .flat_map(|pe| self.drawn_at(pe, false))
                .map(|&i| &self.opaque[i]),
            &ctx,
        );
    }

    /// §3.6 `FlushAlphaList(0.0)` for a renderer drawn on its own (a viewport scene, a
    /// tool): the deferred pass, after ALL opaque geometry — the clip list first, then the
    /// alpha list, each in part order, no sort; blend/depth states per entry (§3.4 with
    /// each entry's `forceAlpha`). Nothing with a cell clip armed (see [`Self::record`]).
    pub fn flush_alpha(&self, pass: &mut wgpu::RenderPass<'_>) {
        if self.clip.is_some() {
            return;
        }
        let ctx = self.frame_ctx();
        for clip in [true, false] {
            self.record_list(
                pass,
                (0..self.parts.len())
                    .flat_map(|pe| self.drawn_at(pe, true))
                    .map(|&i| &self.deferred[i])
                    .filter(|d| d.clip == clip),
                &ctx,
            );
        }
    }
}

/// **Item RW3** — one object's `CPhysicsObj::CYpt` word: the pass that wrote it, the
/// distance, and the (e) FAR arm's shared `(d, dir)` (`None` NEAR).
pub type ObjMeasure = (u32, f32, Option<(f32, Vec3)>);

/// **Item RW2** — the device's `m_nFrameStamp` (`render/pipeline.md` §3.10.9
/// W16 / W21, `world/portals.md` §4.3.2(j), §5.6.2 (d)): one frame number; each
/// non-player part carries its own word (`CPhysicsPart+0xDC`,
/// [`StaticsRenderer::part_stamp`]) compared against it. One generation spans a
/// whole outdoor frame — landscape, rooms and all; [`Stamp::next_frame`] is the
/// `Flip`'s `+= 1`. Numbers come from one process counter, so two stamps never
/// share a generation.
#[derive(Debug)]
pub struct Stamp {
    frame: u32,
}

static STAMP_FRAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

impl Default for Stamp {
    fn default() -> Self {
        Stamp {
            frame: STAMP_FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }
}

impl Stamp {
    /// A new frame number: every part's word now reads "not drawn this frame".
    pub fn next_frame(&mut self) {
        self.frame = STAMP_FRAME.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One mesh submission, recorded **at the submit** — the moment
/// [`StaticsRenderer::record_list`] calls `draw_indexed`, which is this
/// client's `RenderDeviceD3D::DrawMeshInternal`. `world/objects.md` §3.8.2(a):
/// `SetDrawnThisFrame` has exactly one call site, inside `DrawMeshInternal`,
/// "so the stamp is set at the moment a mesh is actually submitted" — so a
/// measurement of "how many times did this part draw" has to be taken here and
/// not from a parallel walk of the admission rules (item DO1).
#[derive(Debug, Clone, Copy)]
pub struct Submit {
    pub object: usize,
    pub part: usize,
    pub slot: usize,
    /// The cell whose pass submitted it, as the recorder marked it.
    /// [`NO_CELL`] where a list is recorded outside any per-cell walk.
    pub cell: u32,
    /// Submitted at §3.6's deferred flush rather than inline.
    pub deferred: bool,
    /// On the CLIP list rather than the alpha list (§3.6 drains clip first).
    pub clip: bool,
    /// Which stamp generation submitted it: `0` the outdoor interleave's one
    /// frame [`Stamp`], `1` an indoor frame's landscape half, `2` its cell
    /// half — `objects.md` §3.8.2(d)'s two stamps per indoor frame.
    pub group: u8,
    /// **Item SC1** — the scissor rectangle in force at the submit, as the
    /// renderer last set it (`x, y, w, h`). `envcell.md` §3.11.3 and, since
    /// item PV1, `portals.md` §5.3.1 (e): objects AND room meshes are drawn
    /// WHOLE, so for every submit this is the frame's full rect.
    pub scissor: (u32, u32, u32, u32),
    /// **Item SC1** — which record arm made the submit, one of the `SITE_*`
    /// constants.
    pub site: u8,
    /// **Item SC1** — the slot carries a drawing sphere (`DrawItem::cone`).
    pub cone: bool,
    /// **Item SC1** — the slot is a cell's own room mesh or a building shell
    /// (`DrawItem::light_mode == CellGeometry`, or `shell`): the geometry the
    /// cell's own pass draws. Everything else is an object part.
    pub room: bool,
    /// The slot belongs to a particle emitter object.
    pub particle: bool,
    /// **Item TP2** — a monotonic counter shared by EVERY renderer, stamped at
    /// the submit. Each renderer keeps its own trace, so without one number
    /// the two traces cannot be interleaved — and the thing TP2 had to measure
    /// is exactly the interleave: whether a cell's static parts and its
    /// dynamic parts reach §3.6's deferred lists as ONE descending-`CYpt` run
    /// (`world/portals.md` §4.3.2(j): a cell has one `CPartCell`) or as two
    /// concatenated halves. Trace-only; it selects nothing and is never read
    /// by production.
    pub seq: u64,
}

/// [`Submit::seq`]'s counter. Monotonic for the process — a measurement
/// compares two submits of the same frame, so it needs no reset.
static TRACE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Two submits are the SAME submission when everything the recorder decided
/// about them agrees. [`Submit::seq`] is deliberately excluded: it is a
/// process-wide ordinal for interleaving two renderers' traces of ONE frame
/// (item TP2), so two frames of the same scene never share it, and a check
/// that compares a trace against a trace — `part-origin`, `object-whole`,
/// `building-flush` — is asking whether the same draws were made in the same
/// order, not whether they were made at the same moment.
impl PartialEq for Submit {
    fn eq(&self, o: &Submit) -> bool {
        self.object == o.object
            && self.part == o.part
            && self.slot == o.slot
            && self.cell == o.cell
            && self.deferred == o.deferred
            && self.clip == o.clip
            && self.group == o.group
            && self.scissor == o.scissor
            && self.site == o.site
            && self.cone == o.cone
            && self.room == o.room
            && self.particle == o.particle
    }
}

impl Eq for Submit {}

/// [`Submit::site`]: `room_walls` in `DrawInside`'s walk (a cell's mesh, or the
/// landscape group's non-objects, drawn whole).
pub const SITE_CLIPPED_ROOM: u8 = 1;
/// [`Submit::site`]: `room_objects` in `DrawInside`'s walk.
pub const SITE_CLIPPED_OBJECT: u8 = 2;
/// [`Submit::site`]: `room_walls` in a building's doorway walk (`DrawCells(1)`).
pub const SITE_ROOMS_ROOM: u8 = 3;
/// [`Submit::site`]: `room_objects` in a building's doorway walk.
pub const SITE_ROOMS_OBJECT: u8 = 4;
/// [`Submit::site`]: `land_cell_objects` (a land cell's object pass).
pub const SITE_LAND_OBJECTS: u8 = 5;
/// [`Submit::site`]: `record_shells`.
pub const SITE_SHELLS: u8 = 6;
/// [`Submit::site`]: `record_sky`.
pub const SITE_SKY: u8 = 8;

/// A [`Submit::site`] as a word, for a measurement's print.
pub fn site_name(site: u8) -> &'static str {
    match site {
        SITE_CLIPPED_ROOM => "clipped-room",
        SITE_CLIPPED_OBJECT => "clipped-object",
        SITE_ROOMS_ROOM => "rooms-room",
        SITE_ROOMS_OBJECT => "rooms-object",
        SITE_LAND_OBJECTS => "land-objects",
        SITE_SHELLS => "shells",
        SITE_SKY => "sky",
        _ => "?",
    }
}

/// [`Submit::cell`] for a draw recorded outside any per-cell walk.
pub const NO_CELL: u32 = u32::MAX;

/// One translucent subset held for §3.6's `FlushAlphaList`: an index into its
/// renderer's deferred list. **No scissor** (item PV1, `render/material.md`
/// §3.6, A·R382: *"`AlphaListEntry` has no view, cell, clip-plane, viewport or
/// scissor member"*) — the flush draws every entry under the frame's
/// viewport rect.
///
/// **Item MM6** (`world/memory.md` S11.1, *"the alpha-sorted parts: a CPU queue of at most
/// 3000 + 3000 entries, each carrying its matrix"*): the entry carries the part's transform as
/// it stood at the append (`AddMeshToAlphaList`'s world-matrix copy; ours carries the normal
/// rotation beside it), and the flush draws with that copy — it reaches the device only as
/// the flushed draw's per-draw words.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlphaRef {
    draw: usize,
    /// The part's matrix at the append (item RR3: its matrix alone — `material.md` §3.6's
    /// entry carries the part's `SetTransform` word, `render/pipeline.md` §3.10.9.1 (c)).
    pose: Mat4,
    /// The cell whose pass appended it — carried so a measurement can report
    /// the drain's per-entry cell (item DO1); it selects no state.
    cell: u32,
    /// The record arm that appended it ([`Submit::site`]), for the trace.
    site: u8,
}

impl AlphaRef {
    /// The entry for deferred draw `draw` of `r`, carrying its slot's transform now
    /// ([`StaticsRenderer::drawn_pose`]) — `models` the caller holds.
    fn of(r: &StaticsRenderer, draw: usize, cell: u32, site: u8, models: &[Mat4]) -> AlphaRef {
        let slot = r.deferred[draw].slot;
        AlphaRef {
            draw,
            pose: r.drawn_pose(slot, models),
            cell,
            site,
        }
    }

    /// The record arm that appended it ([`Submit::site`]).
    pub fn site(&self) -> u8 {
        self.site
    }
}

/// **Item RR1 — `D3DPolyRender`'s two lists, the CLIP list and the ALPHA list**
/// (`render/material.md` §3.6: *"both lists are fixed arrays of 3,000 entries (overflow returns
/// false and the subset is simply not drawn that frame)"*; `render/pipeline.md` §3.10.9 W18 and
/// (f) 7). An append past a list's 3,000th entry is `AddMeshToAlphaList`'s refusal, at the
/// append; the flush's gate is the two counts against `f × 3000` (`[W14.thresh]`), with no walk
/// of either list; the drain is the clip list, then the alpha list, each in insertion order.
/// Each entry is `(renderer, entry)`.
#[derive(Default)]
pub struct AlphaLists {
    clip: Vec<(usize, AlphaRef)>,
    alpha: Vec<(usize, AlphaRef)>,
    /// One cell's deferred half before it is ordered and appended
    /// ([`Self::stage`] / [`Self::append_staged`]).
    staged: Vec<(usize, AlphaRef)>,
}

impl AlphaLists {
    /// Each list's capacity (`render/material.md` §3.6).
    pub const CAP: usize = material::ALPHA_LIST_CAP;

    /// `AddMeshToAlphaList`: onto the clip list when `clip`, else the alpha list; refused
    /// when that list already holds [`Self::CAP`] entries.
    pub fn push(&mut self, rid: usize, a: AlphaRef, clip: bool) {
        let list = if clip {
            &mut self.clip
        } else {
            &mut self.alpha
        };
        if list.len() < Self::CAP {
            list.push((rid, a));
        }
    }

    /// The two counts `(clip, alpha)` — what W18's gate compares.
    pub fn counts(&self) -> (usize, usize) {
        (self.clip.len(), self.alpha.len())
    }

    /// The held entries in drain order: the clip list, then the alpha list.
    pub fn drain_order(&self) -> impl Iterator<Item = &(usize, AlphaRef)> {
        self.clip.iter().chain(self.alpha.iter())
    }

    /// Both lists emptied (the drain's end).
    pub fn clear(&mut self) {
        self.clip.clear();
        self.alpha.clear();
        self.staged.clear();
    }

    /// The staging list for one cell's deferred half, emptied.
    pub fn stage(&mut self) -> &mut Vec<(usize, AlphaRef)> {
        self.staged.clear();
        &mut self.staged
    }

    /// The staged entries appended in their order, each to its list (`clip` names it).
    pub fn append_staged(&mut self, clip: impl Fn(&(usize, AlphaRef)) -> bool) {
        let staged = std::mem::take(&mut self.staged);
        for e in &staged {
            self.push(e.0, e.1, clip(e));
        }
        self.staged = staged;
        self.staged.clear();
    }
}

/// **Item SC2** — one `FlushAlphaList(0.0)` the outdoor interleave made
/// (`material.md` §3.6's table: `DrawBuilding`, ONE per building, before the
/// building's own geometry), recorded by [`StaticsRenderer::trace_flush`]
/// with what the held lists carried at that moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushEvent {
    /// The building's land cell (its sort cell, `world/portals.md` §4.3.2).
    pub building: u32,
    /// Where in `DrawBuilding` the flush was made: `0` before the portal pass
    /// (§3.6's one), `1` before the shell pass (the pre-SC2 second flush —
    /// only under `Interleave::shell_flush_pre_sc2`).
    pub phase: u8,
    /// Entries drained from the CLIP list.
    pub clip: usize,
    /// Entries drained from the ALPHA list.
    pub alpha: usize,
    /// Of those, entries a ROOM arm appended (`SITE_ROOMS_ROOM`,
    /// `SITE_CLIPPED_ROOM`) — the ones a second flush moved.
    pub room: usize,
}

/// An OUTDOOR land cell id — low word 1…64 (`world/cells.md` §3.1).
fn is_land_cell(c: u32) -> bool {
    c != 0 && (1..=0x40).contains(&(c & 0xFFFF))
}

/// **Item DOOR6 — the ONE land-filing rule**, read by every site that files or unfiles
/// an object's parts ([`StaticsRenderer::file_part`] / `unfile_part`,
/// [`StaticsRenderer::set_object_cells`], [`StaticsRenderer::regroup_object`]): the LAND
/// cells of the registration — a landscape static's live shadows (`land`), else the held
/// cells that are land cells — go into the land-cell object lists **whatever the object's
/// own cell (its tag) is**. `physics/collision.md` §3.8.1 "(d′) consequence": a
/// physics-BSP dynamic whose `objcell` is an `EnvCell` reaches the land rectangle, and
/// `add_shadows_to_cells` (g) puts it in every one of their object lists, so a land cell's
/// object pass (`world/portals.md` §4.3.2(j), `world/objects.md` §3.8.2(b)/(d)) can draw a
/// part the doorway cell's view rejected. Only the landscape group (tag 0) holding no land
/// cell goes to the unregistered list; an interior-tagged object is held by its tag.
fn land_filing(cells: &[u32], land: &[u32]) -> Vec<u32> {
    land_filing_iter(cells, land).collect()
}

/// [`land_filing`]'s one rule without the allocation — what the degrade pass reads per
/// object (item DOOR7).
fn land_filing_iter<'a>(cells: &'a [u32], land: &'a [u32]) -> impl Iterator<Item = u32> + 'a {
    let held = land.is_empty();
    land.iter().copied().chain(
        cells
            .iter()
            .copied()
            .filter(move |c| held && is_land_cell(*c)),
    )
}

/// **Item DOOR7 — the frame's `UpdateObjCell` visits in retail's order** (`world/envcell.md`
/// §3.13.2.1 (k)/(l)): what [`StaticsRenderer::update_degrades_where`] needs to give each part
/// the arm of the LAST write before its first draw. Built once per frame by the caller from the
/// walks it already makes (the §4.3.2 order, the land view, the building clips); reused.
#[derive(Debug, Default)]
pub struct VisitOrder {
    /// `DrawBlock`'s loop 1, frame-wide: every in-view land cell of every drawn block, blocks
    /// far → near, each block's cells in `draw_array` order (`world/portals.md` §4.3.2).
    pub land: Vec<u32>,
    /// The resident square's slot `(0, 0)` as a block `(x, y)` and its width — [`Self::rank`]'s
    /// index.
    pub origin: (i32, i32),
    pub mid: i32,
    /// Per slot × 64 cells, the cell's `DrawSortCell` position in the frame (loop 2, every cell
    /// of a drawn block — `alwaysDrawObjects`); `u32::MAX` for a block not drawn.
    pub ranks: Vec<u32>,
    /// Per interior cell an accepted doorway walk lists: the position of the FIRST building
    /// pass that walks it — its land cell's `DrawSortCell`, where `DrawBuilding` runs before
    /// the cell's own objects (§3.13.2.1(l) steps 2–6).
    pub building_cells: HashMap<u32, u32>,
    /// The indoor walk's cells — pass 3 (`PView::DrawCells(0)`), visited after every land
    /// draw of the frame (§3.13.2.1(l), indoor viewer 2).
    pub pass3_cells: std::collections::HashSet<u32>,
}

impl VisitOrder {
    /// The cell's `DrawSortCell` position this frame; `None` for a block not drawn.
    pub fn rank(&self, cell: u32) -> Option<u32> {
        let low = cell & 0xFFFF;
        if !(1..=0x40).contains(&low) {
            return None;
        }
        let (sx, sy) = (
            (cell >> 24) as i32 - self.origin.0,
            ((cell >> 16) & 0xFF) as i32 - self.origin.1,
        );
        if !(0..self.mid).contains(&sx) || !(0..self.mid).contains(&sy) {
            return None;
        }
        let i = ((sx * self.mid + sy) * 64) as usize + (low - 1) as usize;
        self.ranks.get(i).copied().filter(|&r| r != u32::MAX)
    }
}

/// Does a registration hold a drawing cell? The LANDSCAPE group (cell 0) is
/// every landcell's object pass in one (`portals.md` §4.3.2(j)), so it holds
/// the object whenever any registered cell is a landcell; a room holds it
/// when the registration names it.
fn registration_holds(cells: &[u32], cell: u32) -> bool {
    if cell == 0 {
        cells
            .iter()
            .any(|c| ac_types::position::is_outdoor_cell(*c))
    } else {
        cells.contains(&cell)
    }
}

/// `MAX_CELL_2D_DEGRADE_DISTANCE` — 50.0 in both images (`world/envcell.md`
/// §3.13.2.1(f)).
pub const MAX_CELL_2D_DEGRADE_DISTANCE: f32 = 50.0;
/// `CLandCell::GetViewerDistance` (`world/envcell.md` §3.13.2.1(f), A·R134):
/// the 2-D length of `get_offset` from `Render::viewer_pos` to the cell's own
/// `pos`, whose origin `CLandBlockStruct::ConstructPolygons` writes as
/// `((2i + 1) · half_square_length, (2j + 1) · half_square_length, 0)` — the
/// cell's own CENTRE in block-local coordinates (`half_square_length` = 12,
/// `cells.md` §3.1), with `i = (idx − 1) >> 3`, `j = (idx − 1) & 7`.
pub fn land_cell_distance(cell: u32, viewer: &Position) -> f32 {
    let d = land_cell_offset(cell, viewer);
    (d.x * d.x + d.y * d.y).sqrt()
}

/// `CPhysicsPart::UpdateViewerDistance`'s tail and `CPhysicsObj::
/// UpdateViewerDistance`'s FAR arm (`world/envcell.md` §3.13.2.1(b)/(e),
/// A·R143): `(d, viewer_heading)` for the viewer→target offset `off` — the
/// Euclidean length, and `off` scaled by ONE reciprocal `1/d` that never
/// rounds to `float` (only the three products do); the literal `(0, 0, 1)`
/// when `d <= F_EPSILON`. A world direction, viewer → target.
pub fn viewer_heading_of(off: Vec3) -> (f32, Vec3) {
    let d = off.length();
    if d <= F_EPSILON {
        return (d, Vec3::Z);
    }
    let r = 1.0f64 / d as f64;
    (
        d,
        Vec3::new(
            (off.x as f64 * r) as f32,
            (off.y as f64 * r) as f32,
            (off.z as f64 * r) as f32,
        ),
    )
}

/// `CLandCell::GetViewerDistance`'s out vector: the `get_offset` from
/// `Render::viewer_pos` to the cell's own `pos`, its `z` forced to 0.
fn land_cell_offset(cell: u32, viewer: &Position) -> Vec3 {
    let idx = (cell & 0xFFFF).wrapping_sub(1);
    let (i, j) = ((idx >> 3) as f32, (idx & 7) as f32);
    let centre = Vec3::new((2.0 * i + 1.0) * 12.0, (2.0 * j + 1.0) * 12.0, 0.0);
    let d = ac_types::position::get_block_offset(viewer.objcell.raw(), cell) + centre
        - viewer.frame.origin;
    Vec3::new(d.x, d.y, 0.0)
}

/// `world/portals.md` §4.3.2(g)'s per-cell recording — `DrawBuilding`'s rooms
/// and shell, and `DrawObjCell` — driven by `renderer::record_world`'s
/// interleave. Every method takes the frame's shared [`Stamp`] and pushes its
/// translucent subsets onto the frame's alpha list instead of drawing them.
impl StaticsRenderer {
    /// Whether any landscape object or shell is registered in `cell`.
    pub fn has_land(&self, cell: u32) -> bool {
        self.parts_by_land.contains_key(&cell) || self.shell_parts_by_land.contains_key(&cell)
    }

    /// **Item RR1** — the slot of `cell`'s landscape object list ([`CellLists`]), for the
    /// frame's step list to carry to the draw walk; `None` when no object part is filed there.
    pub fn land_list(&self, cell: u32) -> Option<u32> {
        self.parts_by_land.index(cell)
    }

    /// Whether any building shell part is registered in `cell`.
    pub fn has_shells(&self, cell: u32) -> bool {
        self.shell_parts_by_land.contains_key(&cell)
    }

    /// **Item RR4** — one landblock's land cells as the frame's step list reads them
    /// (`render/pipeline.md` §3.10.9 W10, `draw_array` by pointer): per cell (`[low − 1]`) the
    /// slot of its object list ([`Self::land_list`]; [`NO_LIST`] = none), and whether a shell
    /// is registered there. One lookup per block; none per cell.
    pub fn land_block(&self, block_word: u32) -> LandBlock<'_> {
        LandBlock {
            objects: self.parts_by_land.block(block_word),
            shells: self.shell_parts_by_land.block(block_word),
        }
    }

    /// The PLAYER's live registration, when the caller has set one.
    pub fn player_registration(&self) -> Option<Vec<u32>> {
        self.player_cells
            .lock()
            .expect("player cells")
            .as_ref()
            .map(|(_, c)| c.clone())
    }

    /// How many landscape draws (the subsets, every level, of the parts that
    /// carry no land registration) are drawn by NOTHING (item RR1, `render/pipeline.md`
    /// §3.10.9 (g)): a non-zero count is a filing defect.
    pub fn unregistered(&self) -> usize {
        self.unregistered_parts
            .iter()
            .map(|&p| self.part_draws(p))
            .sum()
    }

    /// The viewport rect every landscape draw is under.
    fn full(&self) -> (u32, u32, u32, u32) {
        self.clip_base
    }

    /// **Item RW2** — W14 (2): the cell that drew part `pe` this frame, when its word
    /// holds `stamp`'s frame number; `None` when it was not drawn this frame.
    fn stamped_by(&self, pe: usize, stamp: &Stamp) -> Option<u32> {
        let w = self
            .part_stamp
            .get(pe)?
            .load(std::sync::atomic::Ordering::Relaxed);
        ((w >> 32) as u32 == stamp.frame).then_some(w as u32)
    }

    /// **Item RW2** — W16's write: part `pe` drawn this frame, by `cell`.
    fn stamp_part(&self, pe: usize, cell: u32, stamp: &Stamp) {
        if let Some(w) = self.part_stamp.get(pe) {
            w.store(
                (u64::from(stamp.frame) << 32) | u64::from(cell),
                std::sync::atomic::Ordering::Relaxed,
            );
        }
    }

    /// **Item RW2 — `CPhysicsPart::Draw`'s gates for one part of a cell's list, in
    /// retail's order** (`render/pipeline.md` §3.10.9 W14–W16 and (f) 4: *"NoDraw, then the
    /// frame stamp, then the NULL level, then a per-part sphere test against the view,
    /// then the draw"*; `render/particles.md` §3.4.3): a part that fails a check costs
    /// nothing past it. (1) `draw_state & 1`; (2) the part's stamp word against the
    /// frame (the player's parts are never stamped, §3.8.2(c)); (3) the `deg_level` word
    /// as the degrade pass left it — no re-pick here; (4) ONE `viewconeCheck` of the
    /// level's drawing sphere (`sphere` picks the object's or the shell's); then the
    /// subsets of that level, `(opaque, deferred)`. No draw frame is made here.
    /// `views` / `models` are the frame's landscape views and the part matrices, read
    /// once by the caller's walk. **Item RR1:** `held` — whether the list's owner still
    /// holds the part in this cell (the player family's live registration) — is asked
    /// only BEHIND the NoDraw bit (`render/particles.md` §3.4.3: a frozen part costs its
    /// bit test and nothing more).
    #[allow(clippy::too_many_arguments)]
    fn draw_gates(
        &self,
        pe: usize,
        stamp: &Stamp,
        views: &(u32, Vec<Vec<glam::Vec4>>),
        models: &[Mat4],
        sphere: impl Fn(usize) -> Option<([f32; 3], f32)>,
        held: impl Fn(usize) -> bool,
    ) -> Option<(&[usize], &[usize])> {
        let rep = self.parts[pe].rep;
        // (1) NoDraw — the first test (a removed part is no part).
        if self.item_dead[rep] || self.item_nodraw[rep] {
            return None;
        }
        // Item RR1: the registration test, behind the bit.
        if !held(rep) {
            return None;
        }
        // (2) the frame stamp.
        if !self.item_player[rep] && self.stamped_by(pe, stamp).is_some() {
            return None;
        }
        // (3) the NULL level.
        if self.part_null[pe] {
            return None;
        }
        let level = usize::from(self.part_level[pe]);
        let opaque = self.level_subsets(pe, level, false);
        let deferred = self.level_subsets(pe, level, true);
        // (4) one sphere per part: the level's GfxObj, which every subset shares.
        let slot = opaque
            .first()
            .map(|&i| self.opaque[i].slot)
            .or_else(|| deferred.first().map(|&i| self.deferred[i].slot))?;
        if !self.sphere_in(views, models, slot, sphere(slot)) {
            return None;
        }
        Some((opaque, deferred))
    }

    /// `DrawObjCell(cell)` on an outdoor frame (`world/portals.md` §4.3.2(j)):
    /// the objects registered in `cell`, each non-player part admitted only if
    /// no earlier (farther) cell drew it; `PortalList` is NULL outdoors — the one
    /// default view, tested once per part (item RW2). **Item LG4 (U61):** this renderer's half of the cell's ONE
    /// shadow-part list — the admitted opaque draws and deferred entries, each
    /// half already in this renderer's `insertion_sort` order — handed back for
    /// the caller to merge with every other renderer's half and draw
    /// ([`Self::record_object_run`]); nothing is drawn here.
    pub fn land_cell_objects(&self, cell: u32, stamp: &mut Stamp) -> CellObjects {
        let mut out = CellObjects::default();
        let ctx = self.frame_ctx();
        let list = self.land_list(cell);
        self.land_cell_objects_into(&ctx, list, cell, stamp, &mut out);
        out
    }

    /// **Item LW1** — [`Self::land_cell_objects`] into the caller's lists,
    /// reused across cells and frames (the derived ledger's platform row: the
    /// recorder's per-cell output lists are one scratch). The cell's own part
    /// list (`parts_by_land`, item CF2) is read in place — `cells.md`
    /// §3.8.3's persistent list, written only when an object enters, leaves or
    /// moves; nothing here rebuilds it. **Item RW2:** each part passes
    /// [`Self::draw_gates`] — NoDraw, the stamp word, the `deg_level` word the
    /// degrade pass left (whether the cell is in view or not: for an `OUTSIDE`
    /// cell pass 1 never ran, `cells.md` §3.8.2(k), and the part keeps its word),
    /// one sphere — and its level's subsets go to the lists.
    ///
    /// **Item RR1 — one visit, W13's shape** (`render/pipeline.md` §3.10.9 W13 / W14, (f) 4):
    /// the list is reached by its slot `list` ([`Self::land_list`], carried by the step) — no
    /// lookup — and everything the gates read is the frame's `ctx`, taken once — no lock. Per
    /// part the NoDraw bit is the first test; the player family's registration sits behind it.
    pub fn land_cell_objects_into(
        &self,
        ctx: &FrameCtx,
        list: Option<u32>,
        cell: u32,
        stamp: &mut Stamp,
        out: &mut CellObjects,
    ) {
        out.opaque.clear();
        out.deferred.clear();
        out.site = SITE_LAND_OBJECTS;
        let Some(list) = list else {
            return;
        };
        for &pe in self.parts_by_land.at(list) {
            self.land_part_into(ctx, pe, cell, stamp, out);
        }
        // Item RW3 — W9: no sort here. The cell's own list was sorted in place by the
        // degrade pass when the cell was in view (`insertion_sort`, §3.13.2.1(j)); the
        // walk reads it in that order, so each half comes out sorted.
    }

    /// **Item RORD1** — W13's per-slot body (`render/pipeline.md` §3.10.9 W13 / W14) for ONE
    /// part of this renderer: its gates, its stamp, its level's subsets appended to `out`
    /// (whose site [`Self::land_cell_objects_into`] set). The walk over a cell's ONE list
    /// across both renderers (`renderer.rs` `draw_merged_cell`) calls it part by part, in that
    /// list's persistent order.
    pub fn land_part_into(
        &self,
        ctx: &FrameCtx,
        pe: usize,
        cell: u32,
        stamp: &mut Stamp,
        out: &mut CellObjects,
    ) {
        // Item RW2: `UpdateObjCell(cell)`'s arm (`world/envcell.md` §3.13.2.1(f)) is the
        // degrade pass's (`degrade_part`), which leaves the `deg_level` word and the draw
        // frame; the draw re-picks nothing and makes no draw frame (`pipeline.md`
        // §3.10.9 (c) row 3, (f) 4).
        let (live, children) = (&*ctx.live, ctx.children.as_slice());
        let held = |rep: usize| self.live_holds(rep, cell, live, children) != Some(false);
        // Item RW2: retail's four checks, the first failing one ends the part.
        let Some((opaque, deferred)) = self.draw_gates(
            pe,
            stamp,
            &ctx.views,
            &ctx.models,
            |s| self.item_cone[s],
            held,
        ) else {
            return;
        };
        // Item PICK1 — §3.9.3: the pick test, after the part's reject, before its draw.
        self.select_part(ctx, pe);
        if !self.item_player[self.parts[pe].rep] {
            self.stamp_part(pe, cell, stamp);
        }
        out.opaque.extend_from_slice(opaque);
        // Item MM6: each alpha entry carries its part's transform.
        out.deferred.extend(
            deferred
                .iter()
                .map(|&i| AlphaRef::of(self, i, cell, SITE_LAND_OBJECTS, &ctx.models)),
        );
    }

    /// **Item RORD1** — the parts of the land-cell list in slot `list`, in its order.
    pub fn land_parts(&self, list: u32) -> &[usize] {
        self.parts_by_land.at(list)
    }

    /// **Item RORD1** — slot `list`'s content word: changes whenever a part enters or leaves
    /// the list (never on W9's in-place re-order), so a holder of the cell's ONE list across
    /// renderers patches it only on a filing change.
    pub fn land_list_gen(&self, list: u32) -> u32 {
        self.parts_by_land.gen(list)
    }

    /// **Item RORD1** — part `pe`'s `CYpt`, W9's key (`world/envcell.md` §3.13.2.1(j)); a part
    /// never measured holds the constructor's `FLT_MAX` (`render/pipeline.md` §3.10.9 (d)).
    pub fn part_cypt_of(&self, pe: usize) -> f32 {
        self.part_cypt.get(pe).copied().unwrap_or(f32::MAX)
    }

    /// **Item RORD2** — W9's key for a part of an EnvCell's list (`world/envcell.md`
    /// §3.13.2.1(j)): its `CYpt`. A ROOM slot (the cell's own walls) keys `f32::MAX`, one
    /// constant, so the stable sort never moves one room slot past another.
    ///
    /// [DERIVED — platform] retail's `shadow_part_list` holds no walls (`DrawEnvCell` draws
    /// the cell's structure); ours files them in the same list, and the walls pass
    /// ([`Self::room_walls`]) reads them in list order. One constant key leaves the walls'
    /// order as filed and the object parts' order exactly the stable sort of the object parts
    /// alone.
    pub fn env_sort_key(&self, pe: usize) -> f32 {
        match self.parts.get(pe) {
            Some(e) if self.is_room_slot(e.rep) => f32::MAX,
            _ => self.part_cypt_of(pe),
        }
    }

    /// **Item RORD2** — the parts filed in cell `cell` ([`Self::parts_by_cell`]), in the
    /// list's persistent order; empty when none.
    pub fn env_parts(&self, cell: u32) -> &[usize] {
        self.parts_by_cell
            .get(&cell)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// **Item RORD2** — [`Self::parts_by_cell`]'s content word ([`Self::cell_filing_gen`]).
    pub fn cell_filing_gen(&self) -> u32 {
        self.cell_filing_gen
    }

    /// **Item CMPFIX1** — the renumber epoch: moves at every [`Self::compact`], which renumbers
    /// every slot and part, so a holder of part numbers rebuilds when it differs from its own.
    pub fn renumber_epoch(&self) -> u32 {
        self.renumber_epoch
    }

    fn bump_cell_filing(&mut self) {
        self.cell_filing_gen = self.cell_filing_gen.wrapping_add(1);
    }

    /// The per-cell sort's key for one of this renderer's OPAQUE draws — the
    /// opaque twin of [`Self::alpha_key`], so the caller can sort a cell's
    /// opaque draws from every renderer as one list (item LG4, U61).
    pub fn opaque_key(&self, draw: usize) -> f32 {
        self.opaque
            .get(draw)
            .map(|d| self.part_key(d.slot))
            .unwrap_or(f32::NAN)
    }

    /// Draw a run of this renderer's OPAQUE draws out of a cell's merged
    /// shadow-part list — consecutive entries of the list that are this
    /// renderer's, in the list's order, under the site and LOD check the
    /// cell's pass chose ([`CellObjects`]) — whole, under the frame's viewport
    /// rect (item PV1).
    pub fn record_object_run(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        ctx: &FrameCtx,
        cell: u32,
        of: &CellObjects,
        run: &[usize],
    ) {
        let full = self.full();
        if run.is_empty() || full.2 == 0 || full.3 == 0 {
            return;
        }
        self.scissor(pass, full);
        self.mark_cell(cell);
        self.mark_site(of.site);
        self.record_list_lit(
            pass,
            run.iter().map(|&i| &self.opaque[i]),
            ctx,
            of.pass_light(cell),
        );
    }

    /// The DEFERRED half of [`Self::land_cell_objects`] as a list, for a
    /// measurement (item TR1): the slots this cell would append to §3.6's
    /// lists this frame, in the order it appends them, with the same stamp
    /// and admission the draw takes. `(slot, on the clip list)`. The stamp
    /// is advanced exactly as the draw advances it, so a caller walking the
    /// frame's cell order sees the frame's list.
    pub fn debug_deferred_order(&self, cell: u32, stamp: &mut Stamp) -> Vec<(usize, bool)> {
        // Item RW2: the draw's own walk, so the measurement takes its four checks.
        self.land_cell_objects(cell, stamp)
            .deferred
            .into_iter()
            .map(|a| (self.deferred[a.draw].slot, self.deferred[a.draw].clip))
            .collect()
    }

    /// `DrawBuilding`'s shell pass (`CPhysicsPart::Draw(part, 0)`) for the
    /// building(s) registered in `cell` — after its rooms (§4.3 (i)).
    /// `window_open` is `material.md` §3.7(j)'s detail window at that moment:
    /// still open only when the building's portal pass drew no room, so its
    /// shell subsets draw inline ([`Window::Open`]) instead of deferring.
    /// Item CF2: the cell's shell PARTS, each at the level its word names.
    #[allow(clippy::too_many_arguments)]
    pub fn record_shells(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        ctx: &FrameCtx,
        cell: u32,
        rid: usize,
        stamp: &mut Stamp,
        alpha: &mut AlphaLists,
        window_open: bool,
    ) {
        let full = self.full();
        let Some(idx) = self.shell_parts_by_land.get(&cell) else {
            return;
        };
        // Item RW2: each shell part through [`Self::draw_gates`] once — NoDraw, the
        // stamp word, the level word, ONE `viewconeCheck` of the shell's sphere
        // (item PF5) — then its subsets: the inline ones now, the deferred ones to
        // the frame's alpha list.
        let mut now: Vec<&Draw> = Vec::new();
        let mut later: Vec<usize> = Vec::new();
        {
            let (views, models) = (&*ctx.views, &*ctx.models);
            for &pe in idx {
                let Some((opaque, deferred)) = self.draw_gates(
                    pe,
                    stamp,
                    views,
                    models,
                    |s| self.item_shell_sphere[s],
                    |_| true,
                ) else {
                    continue;
                };
                let n_later = later.len();
                later.extend(
                    deferred
                        .iter()
                        .copied()
                        .filter(|&i| !(window_open && self.deferred[i].window == Window::Closed)),
                );
                if opaque.is_empty() && later.len() == n_later {
                    continue;
                }
                self.stamp_part(pe, cell, stamp);
                now.extend(opaque.iter().map(|&i| &self.opaque[i]));
            }
        }
        if !now.is_empty() && full.2 > 0 && full.3 > 0 {
            self.scissor(pass, (full.0, full.1, full.2, full.3));
            self.window_open
                .store(window_open, std::sync::atomic::Ordering::Relaxed);
            self.mark_cell(cell);
            self.mark_site(SITE_SHELLS);
            // Item DOOR2: `DrawBuilding` draws the shell inside `LScape::draw`, under
            // `useSunlightSet(1)` — the sun and the ambient, nothing else (§3.6.1, §3.4.5(c)).
            self.record_list_lit(pass, now, ctx, PassLight::Land);
            self.window_open
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        for i in later {
            alpha.push(
                rid,
                self.alpha_ref(ctx, i, cell, SITE_SHELLS),
                self.deferred[i].clip,
            );
        }
    }

    /// Item MM6: the alpha entry for deferred draw `draw`, carrying its part's transform now
    /// ([`AlphaRef::of`]).
    fn alpha_ref(&self, ctx: &FrameCtx, draw: usize, cell: u32, site: u8) -> AlphaRef {
        AlphaRef::of(self, draw, cell, site, &ctx.models)
    }

    /// Whether a held subset sits on the CLIP list (`material.md` §3.6: the
    /// flush draws the clip list first, then the alpha list).
    pub fn is_clip(&self, a: &AlphaRef) -> bool {
        self.deferred.get(a.draw).is_some_and(|d| d.clip)
    }

    /// **`D3DPolyRender::FlushAlphaList`'s drain as ONE recording call** (`render/pipeline.md`
    /// §3.10.9 W18, `render/material.md` §3.6; item RR3): the held subsets in `order` (the
    /// clip list, then the alpha list, each in insertion order), each `(renderer, entry)` drawn
    /// with the matrix it carries (§3.10.9.1 (c): the entry's WORLD), through one
    /// [`Recording`] per renderer held open for the whole flush — its staged words land once,
    /// at the end, not once per entry. A renderer switch only forgets the switched-to
    /// renderer's local binds (the pass's shadow still skips what it holds).
    pub fn record_alpha_lists<'e>(
        pass: &mut wgpu::RenderPass<'_>,
        objs: &[Option<&StaticsRenderer>],
        ctxs: &[Option<FrameCtx>],
        order: impl Iterator<Item = &'e (usize, AlphaRef)>,
    ) {
        type Open<'c, 'g> = (
            std::cell::RefMut<'c, std::sync::MutexGuard<'g, FrameItems>>,
            Recording,
        );
        let mut open: Vec<Option<Open>> = Vec::with_capacity(objs.len());
        open.resize_with(objs.len(), || None);
        let mut last = usize::MAX;
        for (rid, a) in order {
            let (Some(s), Some(Some(ctx))) = (objs.get(*rid).copied().flatten(), ctxs.get(*rid))
            else {
                continue;
            };
            let Some(d) = s.deferred.get(a.draw) else {
                continue;
            };
            let full = s.full();
            if full.2 == 0 || full.3 == 0 {
                continue;
            }
            let slot = open[*rid].get_or_insert_with(|| {
                let mut frame = ctx.frame.borrow_mut();
                let rec = Recording::open(&mut frame);
                (frame, rec)
            });
            if last != *rid {
                slot.1.forget_binds();
                last = *rid;
            }
            s.scissor(pass, full);
            s.mark_cell(a.cell);
            s.mark_site(a.site);
            s.mark_deferred(true);
            // Item MM6: drawn with the transform the entry carries (S11.1). **Item DOOR5**
            // (`material.md` §3.6 *The light state at the flush*, A·R494): `FlushAlphaList` arms
            // no light, and at every world site — `DrawCells` +0x32, `DrawBuilding` +0x6B,
            // `DrawBlock` 0.75, `RenderNormalMode`'s drain, this body's only callers — the
            // slots hold the sun alone (`useSunlight` 1): every entry takes the LAND regime,
            // whichever pass appended it — a cell pass's subsets lose their point lights.
            let (frame, rec) = slot;
            s.record_draw(pass, ctx, frame, rec, d, Some(a.pose), PassLight::Land);
            s.mark_deferred(false);
        }
        for (rid, o) in open.into_iter().enumerate() {
            if let (Some((mut frame, rec)), Some(Some(s))) = (o, objs.get(rid)) {
                s.close_recording(&mut frame, rec);
            }
        }
    }

    /// `viewconeCheck` of a part's drawing sphere against one cell's views,
    /// where the part now stands, in the viewer's block space.
    ///
    /// [DERIVED — unreachable on retail DATs] A slot with NO sphere reaches this only as an OBJECT part whose GfxObj
    /// has a leaf-rooted drawing BSP — a record no retail DAT holds (A·R202: 0
    /// of 15,318). Retail would test the 16 uninitialised bytes at the leaf
    /// (`dat/gfxobj.md` §3.6.1) — an arbitrary accept or reject, by
    /// construction not predictable — so this arm accepts and draws the part
    /// whole, which is the object pass's shape (§3.11.3); it is never a
    /// cell-geometry test (SC2).
    fn accepts_views(
        &self,
        ctx: &FrameCtx,
        views: &[Vec<glam::Vec4>],
        slot: usize,
        viewer_cell: u32,
    ) -> bool {
        if self.objects_unregioned || views.is_empty() {
            return true;
        }
        let Some((lc, lr)) = self.item_cone[slot] else {
            return true;
        };
        // Item PF10 / RR1: the slot's live matrix, read in place from the walk's context.
        let m = ctx.models[slot];
        let centre = m.transform_point3(glam::Vec3::from(lc))
            + ac_types::position::get_block_offset(viewer_cell, self.item_block[slot]);
        let s = m
            .x_axis
            .truncate()
            .length()
            .max(m.y_axis.truncate().length())
            .max(m.z_axis.truncate().length());
        views
            .iter()
            .any(|planes| convert::view_accepts(planes, centre, lr * s))
    }

    /// Whether an OBJECT part draws in room `cell` under the frame's stamp:
    /// the player by its registration and the cell's views; anything else by
    /// the stamp, stamped on its first accepting view (§5.6.2 (c)–(e)).
    #[allow(clippy::too_many_arguments)]
    fn object_in_room(
        &self,
        ctx: &FrameCtx,
        slot: usize,
        cell: u32,
        views: &[Vec<glam::Vec4>],
        viewer_cell: u32,
        stamp: &mut Stamp,
    ) -> bool {
        let held = self.live_holds(slot, cell, &ctx.live, &ctx.children);
        if self.item_player[slot] {
            return held.unwrap_or(true) && self.accepts_views(ctx, views, slot, viewer_cell);
        }
        if held == Some(false) || self.item_dead[slot] {
            return false;
        }
        // Item RW2: the part's stamp word against the frame.
        let pe = self.item_pe[slot];
        match self.stamped_by(pe, stamp) {
            Some(c) => c == cell,
            None => {
                if self.objects_unregioned || self.accepts_views(ctx, views, slot, viewer_cell) {
                    if !self.objects_unregioned {
                        self.stamp_part(pe, cell, stamp);
                    }
                    true
                } else {
                    false
                }
            }
        }
    }

    /// **Item RW5** — the views a cell's object pass offers a part to: cell 0, the
    /// landscape group drawn from inside, takes the walk's OUTSIDE views and draws only
    /// while §4.3 (c)'s guard is open; a room takes the views the walk left it with.
    /// `None`: the walk did not reach the cell this frame.
    fn cell_views(clip: &CellClip, cell: u32) -> Option<&[Vec<glam::Vec4>]> {
        if cell == 0 {
            return clip
                .outside_stamp_rect()
                .map(|_| clip.outside_views.as_slice());
        }
        clip.order
            .contains(&cell)
            .then(|| clip.views.get(&cell).map(Vec::as_slice).unwrap_or(&[]))
    }

    /// **Item RW5 — `PView::DrawCells`' pass 2, `DrawEnvCell`, for ONE cell and this
    /// renderer** (`world/portals.md` §5.6.2(a), `world/objects.md` §3.8.2(e)): the cell's
    /// own mesh — the room, or cell 0's shells — drawn WHOLE now (item PV1); its deferred
    /// subsets appended to the frame's ONE clip / alpha list (`render/material.md` §3.6,
    /// `render/pipeline.md` §3.10.9 W18). The cell stamp (a cell reached twice draws its
    /// walls once) is the caller's walk. `indoor` marks the trace as `DrawInside`'s walk
    /// ([`SITE_CLIPPED_ROOM`]) rather than a building's ([`SITE_ROOMS_ROOM`]). `false` for
    /// a cell the walk did not reach.
    #[allow(clippy::too_many_arguments)]
    pub fn room_walls(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        ctx: &FrameCtx,
        clip: &CellClip,
        cell: u32,
        rid: usize,
        indoor: bool,
        alpha: &mut AlphaLists,
    ) -> bool {
        let full = ctx.full;
        if Self::cell_views(clip, cell).is_none() || full.2 == 0 || full.3 == 0 {
            return false;
        }
        let site = if indoor {
            SITE_CLIPPED_ROOM
        } else {
            SITE_ROOMS_ROOM
        };
        let Some(idx) = self.parts_by_cell.get(&cell) else {
            return true;
        };
        // SC2: the room's own mesh by what it is; every other slot is an object part
        // through the object pass (A·R202).
        let is_room = |pe: usize| self.is_room_slot(self.parts[pe].rep);
        self.scissor(pass, full);
        self.mark_cell(cell);
        self.mark_site(site);
        self.record_list(
            pass,
            idx.iter()
                .filter(|&&pe| is_room(pe))
                .flat_map(|&pe| self.drawn_at(pe, false))
                .map(|&i| &self.opaque[i]),
            ctx,
        );
        for &pe in idx.iter().filter(|&&pe| is_room(pe)) {
            for &i in self.drawn_at(pe, true) {
                alpha.push(
                    rid,
                    self.alpha_ref(ctx, i, cell, site),
                    self.deferred[i].clip,
                );
            }
        }
        true
    }

    /// **Item RW5 — `PView::DrawCells`' pass 3, `DrawObjCellForDummies`, for ONE cell and
    /// this renderer** (`world/portals.md` §5.6.2(a)–(e), `world/objects.md` §3.8.2(f)):
    /// the cell's object parts under the cell's views, each gated by its part's stamp WORD
    /// against the frame's stamp (W19; item RW2's word: a non-player part draws once per
    /// stamp, by the first — farthest — cell whose view accepts it; the player exempt).
    /// Handed back as this renderer's half of the cell's ONE shadow-part list
    /// ([`CellObjects`], sorted) for the caller to merge and draw; its deferred half goes
    /// on to the frame's ONE clip / alpha list. `false` for a cell the walk did not reach.
    pub fn room_objects(
        &self,
        ctx: &FrameCtx,
        clip: &CellClip,
        cell: u32,
        indoor: bool,
        stamp: &mut Stamp,
        out: &mut CellObjects,
    ) -> bool {
        let viewer = ctx.viewer;
        // Item BR1: the caller's reused lists (`RecordScratch`), cleared per cell.
        let Some(views) = self.room_begin(ctx, clip, cell, indoor, out) else {
            return false;
        };
        // Item CF2: the cell's PARTS, each at the level its word names.
        // **Item RORD2** — W13 over the cell's own list in its persistent order: the degrade
        // pass sorted a drawn EnvCell's list in place (`envcell.md` §3.13.2.1(j)/(k)), so the
        // walk reads it as it lies and sorts nothing afresh.
        for &pe in self.env_parts(cell) {
            self.room_part_into(ctx, views, clip.viewer_cell, pe, cell, stamp, out);
        }
        // The landscape group drawn from inside (cell 0) is no retail cell list (W19 draws
        // the outside through `LScape::draw`'s land cells): it keeps its sort per visit.
        if cell == 0 {
            self.sort_cell_parts(
                &mut out.opaque,
                |&i| self.opaque[i].slot,
                cell,
                viewer.as_ref(),
            );
            self.sort_cell_parts(
                &mut out.deferred,
                |a| self.deferred[a.draw].slot,
                cell,
                viewer.as_ref(),
            );
        }
        true
    }

    /// **Item RORD2** — whether `DrawObjCellForDummies` reaches `cell` for this renderer this
    /// walk ([`Self::room_objects`]'s preamble): the cell's views when it does, with `out`
    /// cleared and its site set for the cell's parts ([`Self::room_part_into`]).
    pub fn room_begin<'c>(
        &self,
        ctx: &FrameCtx,
        clip: &'c CellClip,
        cell: u32,
        indoor: bool,
        out: &mut CellObjects,
    ) -> Option<&'c [Vec<glam::Vec4>]> {
        let full = ctx.full;
        let views = Self::cell_views(clip, cell)?;
        if full.2 == 0 || full.3 == 0 {
            return None;
        }
        out.opaque.clear();
        out.deferred.clear();
        out.site = if indoor {
            SITE_CLIPPED_OBJECT
        } else {
            SITE_ROOMS_OBJECT
        };
        Some(views)
    }

    /// **Item RORD2** — W13's per-slot body in a room for ONE part of this renderer
    /// (`render/pipeline.md` §3.10.9 W13 / W14 / W19): a room slot is the walls pass's and
    /// is skipped; an object part's opaque draws, then its deferred ones, each through the
    /// part's stamp word and the cell's views ([`Self::object_in_room`]), appended to `out`
    /// (whose site [`Self::room_begin`] set). The walk over a room's ONE list across
    /// renderers (`renderer.rs` `draw_cells`) calls it part by part, in that list's order.
    #[allow(clippy::too_many_arguments)]
    pub fn room_part_into(
        &self,
        ctx: &FrameCtx,
        views: &[Vec<glam::Vec4>],
        viewer_cell: u32,
        pe: usize,
        cell: u32,
        stamp: &mut Stamp,
        out: &mut CellObjects,
    ) {
        if self.is_room_slot(self.parts[pe].rep) {
            return;
        }
        let (opaque, deferred) = (out.opaque.len(), out.deferred.len());
        for &i in self.drawn_at(pe, false) {
            let slot = self.opaque[i].slot;
            if self.object_in_room(ctx, slot, cell, views, viewer_cell, stamp) {
                out.opaque.push(i);
            }
        }
        let site = out.site;
        for &i in self.drawn_at(pe, true) {
            let slot = self.deferred[i].slot;
            if self.object_in_room(ctx, slot, cell, views, viewer_cell, stamp) {
                out.deferred.push(self.alpha_ref(ctx, i, cell, site));
            }
        }
        // Item PICK1 — §3.9.3: a part this cell admits under its views is tested once here,
        // on the view that admitted it (a non-player part is admitted by one cell a frame,
        // its stamp's).
        if out.opaque.len() > opaque || out.deferred.len() > deferred {
            self.select_part(ctx, pe);
        }
    }

    /// **Item RR1 — what one renderer's frame walk reads, taken ONCE per frame** (`render/
    /// pipeline.md` §3.10.9 W13: a cell's visit is its list's loop, no lock and no lookup): the
    /// player's live registration and family, the landscape views, the part matrices and
    /// rotations, the block deltas and the frame's per-draw words held for the whole walk, and
    /// the viewer. Every body the walk calls on this
    /// renderer reads them HERE and locks none of them again (item FX11: std's `Mutex` is not
    /// re-entrant) — the recording ([`Self::record_list`]), the alpha entries
    /// ([`Self::alpha_ref`]), the shells, the rooms and the flush all take this context. No
    /// copy is made (item PF10). A renderer takes at most ONE context at a time.
    pub fn frame_ctx(&self) -> FrameCtx<'_> {
        FrameCtx {
            full: self.full(),
            live: self.player_cells.lock().expect("player cells"),
            children: self.player_children.lock().expect("player children"),
            views: self.land_views.lock().expect("land views"),
            models: self.item_model.lock().expect("item models"),
            deltas: self.block_frame(),
            frame: std::cell::RefCell::new(self.frame.lock().expect("frame items")),
            viewer: *self.viewer.lock().expect("viewer"),
            selection: std::cell::RefCell::new(self.selection.lock().expect("selection")),
            uv: self.uv.lock().expect("uv deltas"),
        }
    }

    /// **Item PICK1 — `Render::set_selection_cursor` + `update_viewpoint`'s ray, and
    /// `set_selected_object_id`'s in-view id, for the NEXT world draw of this renderer**
    /// (`render/pipeline.md` §3.9.1/§3.9.2; `ui/panels.md` §6.21.5.1 item 7): `ray` raises
    /// `check_selection` (`None` leaves it down), both result records' found flags are
    /// cleared, and the in-view store starts at 0 for the draw. The mouse pick always arms the
    /// polygon pass (§3.9.1), so there is no flag for it.
    pub fn arm_selection(&self, ray: Option<SelectionRay>, in_view_id: u32) {
        let mut s = self.selection.lock().expect("selection");
        *s = Selection {
            ray,
            in_view_id,
            ..Selection::default()
        };
    }

    /// **Item PICK1 — `SmartBox::DrawNoBlit`'s read-back after the world draw** (§3.9.7): the
    /// two records (`GetMouseSelectionObjectID` / `PartIndex` read them through
    /// [`ac_world::pick::MouseSelect::answer`]) and whether a part of the in-view object was
    /// drawn inside the view cone; then `clear_selection_cursor()` unconditionally — no pick
    /// state survives the draw.
    pub fn take_selection(&self) -> (ac_world::pick::MouseSelect, bool) {
        let mut s = self.selection.lock().expect("selection");
        let out = (s.select, s.in_view);
        *s = Selection::default();
        out
    }

    /// **Item PICK1 — `RenderDeviceD3D::DrawMesh`'s pick test and `CPhysicsPart::Draw`'s
    /// in-view store, for ONE part the walk has just admitted** (`render/pipeline.md`
    /// §3.9.3–§3.9.6; `ui/panels.md` §6.21.5.1 item 7). The caller runs it right after the
    /// part's `viewconeCheck` answered not `OUTSIDE` and before its subsets go to the draw —
    /// the one place §3.9.3 puts the test. A part with no tag belongs to no object with an id
    /// (`check_curr_object` false, §3.9.4) and costs one load. The ray goes into the part's
    /// block (`get_block_offset`, `camera.md` §3.13.1 item 18), then into the part's own
    /// space the way §3.9.5 / §3.9.13 move it (item DRAGHOV1 — no general 4×4 inverse): both
    /// halves through the part's `draw_pos` rotation `m_fl2gv` (global→local, §3.1); the
    /// ORIGIN (`positionPushInternal`) then divided component-wise by `(sx, sy, sz)`, the
    /// DIRECTION (`GfxObjUnderSelectionRay`) by the one scalar `√(sx² + sy² + sz²)`. The
    /// scale is the one the part is drawn with — its matrix's column lengths, as
    /// [`Self::draw_frame`] reads it. [`ac_world::pick::MouseSelect::test`] then runs
    /// §3.9.5's two stages and §3.9.6's records. A zero scale component can be hit by nothing.
    ///
    /// **Item PICK2 — the mesh `DrawMesh` is drawing** (§3.9.3 / §3.9.5): part `pe` is tested
    /// at the level its `deg_level` word names ([`Self::level_in`], what [`Self::drawn_at`]
    /// draws) — that level's first slot carries the level's GfxObj tag
    /// (`acre::play::pick::tag_scene_picks`) and the transform its draw uses
    /// ([`Self::drawn_pose`]: `draw_pos`, the billboard frame where the level has one). A NULL
    /// level draws nothing and is tested by nothing.
    fn select_part(&self, ctx: &FrameCtx, pe: usize) {
        let Some(level) = self.level_in(pe, None) else {
            return;
        };
        let Some(slot) = self
            .level_subsets(pe, level, false)
            .first()
            .map(|&i| self.opaque[i].slot)
            .or_else(|| {
                self.level_subsets(pe, level, true)
                    .first()
                    .map(|&i| self.deferred[i].slot)
            })
        else {
            return;
        };
        let Some(Some(tag)) = self.item_pick.get(slot) else {
            return;
        };
        let mut sel = ctx.selection.borrow_mut();
        if sel.in_view_id != 0 && sel.in_view_id == tag.gid {
            sel.in_view = true;
        }
        let Some(ray) = sel.ray else {
            return;
        };
        let m = self.drawn_pose(slot, &ctx.models);
        // Column i is the part's local axis i (row i of `m_fl2gv`) times `gfxobj_scale[i]`.
        let axes = [
            m.x_axis.truncate(),
            m.y_axis.truncate(),
            m.z_axis.truncate(),
        ];
        let sq = axes.map(|a| a.length_squared());
        if !sq.iter().all(|&s| s > 0.0 && s.is_finite()) {
            return;
        }
        let s = sq.map(f32::sqrt);
        let len = (sq[0] + sq[1] + sq[2]).sqrt();
        let origin = ray.origin
            + ac_types::position::get_block_offset(self.item_block[slot], ray.viewer_cell);
        let rel = origin - m.w_axis.truncate();
        // `m_fl2gv · rel` is `axes[i]·rel / s[i]`; the un-scale divides by `s[i]` again.
        let o = Vec3::from_array(std::array::from_fn(|i| axes[i].dot(rel) / sq[i]));
        let d = Vec3::from_array(std::array::from_fn(|i| axes[i].dot(ray.dir) / (s[i] * len)));
        sel.select.test(
            &tag.geom,
            o.to_array(),
            d.to_array(),
            tag.gid,
            self.item_parts[slot] as u32,
            true,
        );
    }
}

impl StaticsRenderer {
    /// Item RR4: the frame's block deltas as the draws read them ([`BlockFrame`]).
    fn block_frame(&self) -> BlockFrame<'_> {
        BlockFrame {
            blocks: &self.blocks,
            free: &self.block_free,
            viewer: *self.frame_viewer.lock().expect("frame viewer"),
        }
    }
}

/// **Item RR4 — a draw's block delta, taken at the draw** (`render/pipeline.md` §3.10.9 W10:
/// `DrawBlock` pushes the block's frame for the block it draws; `camera.md` §3.13.2):
/// `get_block_offset(viewer_cell, blocks[row])`, a `vec4` with w = 0. Only a drawn row is ever
/// asked, so the frame holds no table over the resident blocks (`world/memory.md` S11.1 X8).
/// A freed row (item DC1), a row past the table and a renderer with no viewer yet give zero —
/// what MM6's table gave them.
struct BlockFrame<'a> {
    blocks: &'a [u32],
    free: &'a [bool],
    viewer: Option<u32>,
}

impl BlockFrame<'_> {
    fn delta(&self, row: u32) -> [f32; 4] {
        let r = row as usize;
        match (self.viewer, self.blocks.get(r)) {
            (Some(viewer), Some(&b)) if !self.free.get(r).copied().unwrap_or(false) => {
                let d = space::block_delta(viewer, b);
                space::check_render_coord(d);
                [d[0], d[1], d[2], 0.0]
            }
            _ => [0.0; 4],
        }
    }
}

/// **Item RR4** — one landblock's land cells in a renderer ([`StaticsRenderer::land_block`]).
#[derive(Clone, Copy, Default)]
pub struct LandBlock<'a> {
    objects: Option<&'a [u32; 64]>,
    shells: Option<&'a [u32; 64]>,
}

impl LandBlock<'_> {
    /// The slot of cell `k`'s (`low − 1`) object list, when it has one.
    pub fn list(&self, k: usize) -> Option<u32> {
        self.objects
            .and_then(|c| c.get(k).copied())
            .filter(|&i| i != NO_LIST)
    }

    /// Whether a building shell is registered in cell `k` (`low − 1`).
    pub fn shells(&self, k: usize) -> bool {
        self.shells
            .and_then(|c| c.get(k))
            .is_some_and(|&i| i != NO_LIST)
    }
}

/// One renderer's frame state for its walks ([`StaticsRenderer::frame_ctx`], item RR1).
pub struct FrameCtx<'a> {
    full: (u32, u32, u32, u32),
    live: std::sync::MutexGuard<'a, Option<(usize, Vec<u32>)>>,
    children: std::sync::MutexGuard<'a, Vec<usize>>,
    views: std::sync::MutexGuard<'a, (u32, Vec<Vec<glam::Vec4>>)>,
    models: std::sync::MutexGuard<'a, Vec<Mat4>>,
    deltas: BlockFrame<'a>,
    /// This frame's per-draw words, written by every record call of the walk.
    frame: std::cell::RefCell<std::sync::MutexGuard<'a, FrameItems>>,
    viewer: Option<Position>,
    /// Item PICK1: the draw's selection state, written by every admitted part.
    selection: std::cell::RefCell<std::sync::MutexGuard<'a, Selection>>,
    /// Item TEXV1: this frame's `m_vUVDelta` per registered GfxObj ([`StaticsRenderer::
    /// set_uv_deltas`]), read per subset by the draw.
    uv: std::sync::MutexGuard<'a, HashMap<DataId, [f32; 2]>>,
}

/// **Item LG4 (U61)** — one renderer's half of a cell's ONE shadow-part list
/// (`world/portals.md` §4.3.2(j): *"`DrawObjCell(cell)` calls
/// `DrawPartCell(cell->id, &cell->partcell, 0)` — the cell's own `CPartCell`
/// and nothing else"*): the admitted OPAQUE draws and DEFERRED entries, each in
/// this renderer's `insertion_sort` order. The caller merges every renderer's
/// halves by [`StaticsRenderer::opaque_key`] / [`StaticsRenderer::alpha_key`]
/// (`world/envcell.md` §3.13.2.1(j): descending `CYpt`, stable), draws the
/// opaque list in that order and appends the deferred one to §3.6's lists.
#[derive(Default)]
pub struct CellObjects {
    pub opaque: Vec<usize>,
    pub deferred: Vec<AlphaRef>,
    site: u8,
}

impl CellObjects {
    /// **Item DOOR2** — the regime of the pass that drew this list (`render/lighting.md`
    /// §3.6.1): a land cell's `DrawObjCell` is `LScape::draw`'s (the sun); a room's
    /// `DrawObjCellForDummies` is `DrawCells`' cell pass (`useSunlightSet(0)`), whether a
    /// building's walk or `DrawInside` reached it. Cell 0 — the landscape group drawn from
    /// inside on the batched arm — is `LScape::draw`'s objects.
    pub fn pass_light(&self, cell: u32) -> PassLight {
        match self.site {
            SITE_ROOMS_OBJECT | SITE_CLIPPED_OBJECT if cell != 0 => PassLight::Cell,
            SITE_LAND_OBJECTS | SITE_ROOMS_OBJECT | SITE_CLIPPED_OBJECT => PassLight::Land,
            _ => PassLight::Slot,
        }
    }
}

/// **Item RR1 — the land cells' object part lists, each in a SLOT** (`render/pipeline.md`
/// §3.10.9 W13: `DrawPartCell` loops the cell's embedded `CPartCell` with "a null slot only"
/// — no lookup). The filing (`world/cells.md` §3.8.3: written when an object moves, enters
/// or leaves) finds a cell's slot by its id; the frame's step list carries the slot
/// ([`StaticsRenderer::land_list`], `renderer::LandStep::Sort`), so the draw walk reads the
/// list by index ([`Self::at`]). A list keeps its slot while it holds a part; an emptied
/// one frees it.
///
/// [DERIVED — platform] retail's list is a member of the cell; ours are a renderer's,
/// keyed by cell id at the filing and reached by slot at the draw. No order, content or
/// draw differs from the per-cell map it replaces.
///
/// **Item RR4** — and per landblock, the 64 land cells' slots in cell order
/// ([`Self::block`]): the frame's step list (`render/pipeline.md` §3.10.9 W10, `DrawBlock`
/// walking its `draw_array` by pointer) reads a cell's slot by index, one lookup per BLOCK,
/// none per cell. Written beside `slot` at the filing, never per frame.
#[derive(Default)]
struct CellLists {
    slot: HashMap<u32, u32>,
    lists: Vec<Vec<usize>>,
    free: Vec<u32>,
    by_block: HashMap<u32, BlockSlots>,
    /// Item RORD1: per slot, the content word [`Self::gen`] reads.
    gens: Vec<u32>,
}

/// **Item RORD1 — `CShadowPart::insertion_sort`, the loop as `world/envcell.md` §3.13.2.1(j)
/// states it** (`render/pipeline.md` §3.10.9 W9): the cursor `i` from `n − 2` down to 0, the
/// element at `i` lifted and moved UP past every element whose key is STRICTLY greater, then
/// dropped. Descending (largest `CYpt`, the farthest, at index 0); stable, an equal key never
/// steps over another; a NaN key compares "not greater" both ways, so it never moves and stops
/// whatever reaches it. Run IN PLACE on a list that keeps its order between frames, a
/// nearly-sorted list costs ~n.
pub fn insertion_sort<T: Copy>(a: &mut [T], key: impl Fn(&T) -> f32) {
    let n = a.len();
    if n < 2 {
        return;
    }
    for i in (0..n - 1).rev() {
        let item = a[i];
        let k_item = key(&item);
        let mut k = i + 1;
        while k < n && key(&a[k]) > k_item {
            a[k - 1] = a[k];
            k += 1;
        }
        a[k - 1] = item;
    }
}

/// Item RR4: one landblock's land cells' list slots, `cells[low − 1]` ([`NO_LIST`] = none),
/// and how many are filled (the block's entry goes with its last).
struct BlockSlots {
    cells: [u32; 64],
    filled: u8,
}

/// Item RR4: a land cell with no list in [`BlockSlots`].
pub const NO_LIST: u32 = u32::MAX;

impl CellLists {
    /// Item RR4: `cell`'s place in [`Self::by_block`] — `(block word, index)`; `None` for a cell
    /// that is not a land cell (`low` outside `1..=0x40`).
    fn block_at(cell: u32) -> Option<(u32, usize)> {
        let low = cell & 0xFFFF;
        (1..=0x40)
            .contains(&low)
            .then(|| (cell >> 16, (low - 1) as usize))
    }

    /// Item RR4: `cell` given slot `i` in its block's slots.
    fn index_block(&mut self, cell: u32, i: u32) {
        if let Some((bw, k)) = Self::block_at(cell) {
            let b = self.by_block.entry(bw).or_insert_with(|| BlockSlots {
                cells: [NO_LIST; 64],
                filled: 0,
            });
            if b.cells[k] == NO_LIST {
                b.filled += 1;
            }
            b.cells[k] = i;
        }
    }

    /// Item RR4: `cell` out of its block's slots.
    fn unindex_block(by_block: &mut HashMap<u32, BlockSlots>, cell: u32) {
        if let Some((bw, k)) = Self::block_at(cell) {
            if let Some(b) = by_block.get_mut(&bw) {
                if b.cells[k] != NO_LIST {
                    b.cells[k] = NO_LIST;
                    b.filled -= 1;
                }
                if b.filled == 0 {
                    by_block.remove(&bw);
                }
            }
        }
    }

    /// **Item RR4** — the block's 64 land cells' list slots (`cells[low − 1]`, [`NO_LIST`] where
    /// the cell holds no part); `None` when no cell of the block holds one.
    fn block(&self, block_word: u32) -> Option<&[u32; 64]> {
        self.by_block.get(&block_word).map(|b| &b.cells)
    }

    /// The slot of `cell`'s list, when it holds a part.
    fn index(&self, cell: u32) -> Option<u32> {
        self.slot.get(&cell).copied()
    }

    /// The list in slot `i` (empty for a freed or unknown slot).
    fn at(&self, i: u32) -> &[usize] {
        self.lists.get(i as usize).map_or(&[], Vec::as_slice)
    }

    /// **Item RORD1** — slot `i`'s content word: bumped whenever a part enters or leaves the
    /// slot's list, or the slot is freed or re-given; never by an in-place re-order.
    fn gen(&self, i: u32) -> u32 {
        self.gens.get(i as usize).copied().unwrap_or(0)
    }

    /// Item RORD1: slot `i`'s content changed.
    fn bump(gens: &mut Vec<u32>, i: u32) {
        let i = i as usize;
        if gens.len() <= i {
            gens.resize(i + 1, 0);
        }
        gens[i] = gens[i].wrapping_add(1);
    }

    fn get(&self, cell: &u32) -> Option<&Vec<usize>> {
        self.slot.get(cell).map(|&i| &self.lists[i as usize])
    }

    fn get_mut(&mut self, cell: &u32) -> Option<&mut Vec<usize>> {
        self.slot.get(cell).map(|&i| &mut self.lists[i as usize])
    }

    fn contains_key(&self, cell: &u32) -> bool {
        self.slot.contains_key(cell)
    }

    /// `cell`'s list, given a slot when it has none.
    fn or_default(&mut self, cell: u32) -> &mut Vec<usize> {
        let i = match self.slot.get(&cell) {
            Some(&i) => i,
            None => {
                let i = match self.free.pop() {
                    Some(i) => {
                        self.lists[i as usize] = Vec::new();
                        i
                    }
                    None => {
                        self.lists.push(Vec::new());
                        (self.lists.len() - 1) as u32
                    }
                };
                self.slot.insert(cell, i);
                self.index_block(cell, i);
                i
            }
        };
        // Item RORD1: every caller appends.
        Self::bump(&mut self.gens, i);
        &mut self.lists[i as usize]
    }

    /// Keep only the parts of `cell`'s list that pass `keep`; an emptied list frees its slot.
    fn retain_in(&mut self, cell: u32, keep: impl FnMut(&usize) -> bool) {
        let Some(&i) = self.slot.get(&cell) else {
            return;
        };
        let v = &mut self.lists[i as usize];
        let n = v.len();
        v.retain(keep);
        if v.len() != n {
            Self::bump(&mut self.gens, i);
        }
        if v.is_empty() {
            self.slot.remove(&cell);
            self.free.push(i);
            Self::unindex_block(&mut self.by_block, cell);
        }
    }

    /// Every list through `f`; a list `f` refuses is emptied and frees its slot.
    fn retain(&mut self, mut f: impl FnMut(&u32, &mut Vec<usize>) -> bool) {
        let (slot, free, lists, by_block, gens) = (
            &mut self.slot,
            &mut self.free,
            &mut self.lists,
            &mut self.by_block,
            &mut self.gens,
        );
        slot.retain(|cell, i| {
            let v = &mut lists[*i as usize];
            let n = v.len();
            let keep = f(cell, v);
            // Item RORD1: `f` may edit the list it keeps.
            if !keep || v.len() != n {
                Self::bump(gens, *i);
            }
            if keep {
                true
            } else {
                v.clear();
                free.push(*i);
                Self::unindex_block(by_block, *cell);
                false
            }
        });
    }

    /// `(cell, list)` for every cell holding a part.
    fn iter(&self) -> impl Iterator<Item = (&u32, &Vec<usize>)> {
        self.slot.iter().map(|(c, &i)| (c, &self.lists[i as usize]))
    }

    /// The lists as a cell-keyed map, for a measurement's comparison.
    fn to_map(&self) -> HashMap<u32, Vec<usize>> {
        self.iter().map(|(c, v)| (*c, v.clone())).collect()
    }
}

/// This frame's block-delta table for a block list: `get_block_offset(
/// viewer_cell, blocks[i])` per row, as `vec4` rows (w = 0). Exactly `k·192`
/// per axis (`camera.md` §3.13.2 point 1), zero for the viewer's own block.
/// An empty list yields one zero row so the buffer is never empty.
pub fn block_deltas(blocks: &[u32], viewer_cell: u32) -> Vec<[f32; 4]> {
    if blocks.is_empty() {
        return vec![[0.0; 4]];
    }
    blocks
        .iter()
        .map(|&b| {
            let d = space::block_delta(viewer_cell, b);
            space::check_render_coord(d);
            [d[0], d[1], d[2], 0.0]
        })
        .collect()
}

/// `portals.md` §4.3 (c)+(d)'s guard for one frame, from the clip that frame
/// armed and the framebuffer rect its 3-D viewport occupies.
///
/// **No clip armed is `Open`, not `Closed`**, and that is the whole reason this
/// is a function rather than a field read: an outdoor frame has no portal
/// region because the landscape is the pass the portals are reached FROM
/// (§4.3 (f)), and a caller that read `outside_stamp_rect()` straight would draw
/// no terrain outdoors at all.
pub fn landscape_guard_of(
    clip: Option<&CellClip>,
    _base: (u32, u32, u32, u32),
) -> crate::renderer::LandscapeGuard {
    use crate::renderer::LandscapeGuard as G;
    match clip {
        None => G::Open,
        Some(c) => match c.outside_stamp_rect() {
            Some((x, y, w, h)) => G::Outside(x, y, w, h),
            None => G::Closed,
        },
    }
}

/// Item PF1: `write_buffer(buf, at, bytes)` unless `last` already holds exactly `bytes` — what
/// that range of the buffer holds, kept by its one per-frame writer — and `last` becomes
/// `bytes`. A skipped write leaves the buffer byte-identical, so nothing drawn changes.
pub(crate) fn write_if_changed(
    uploads: Option<&crate::upload::SharedUploads>,
    queue: &wgpu::Queue,
    buf: &wgpu::Buffer,
    at: u64,
    bytes: &[u8],
    last: &std::sync::Mutex<Vec<u8>>,
) {
    let mut last = last.lock().expect("last written");
    if last.as_slice() == bytes {
        return;
    }
    crate::upload::write(uploads, queue, buf, at, bytes);
    last.clear();
    last.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::material::MaterialKind;
    use ac_dat::setup::Frame;
    use ac_dat::surface as sb;
    use ac_world::block::{DrawablePart, StaticInstance, StaticKind, StaticPlacement};
    use ac_world::mesh::{MeshVertex, Subset, TriMesh};
    use glam::Vec4;
    use std::convert::Infallible;
    use std::sync::Arc;

    fn mat(type_bits: u32, translucency: f32) -> Material {
        Material {
            type_bits,
            kind: MaterialKind::Solid { color: 0x00FF_FFFF },
            translucency,
            luminosity: 0.0,
            diffuse: 1.0,
            record: None,
            surface: None,
        }
    }

    fn tri_mesh(surfaces: &[u32]) -> Arc<TriMesh> {
        Arc::new(TriMesh {
            surfaces: surfaces.iter().map(|&s| DataId::new(s)).collect(),
            vertices: vec![
                MeshVertex {
                    pos: [0.0, 0.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 0.0],
                },
                MeshVertex {
                    pos: [1.0, 0.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [1.0, 0.0],
                },
                MeshVertex {
                    pos: [0.0, 1.0, 0.0],
                    normal: [0.0, 0.0, 1.0],
                    uv: [0.0, 1.0],
                },
            ],
            indices: vec![0, 1, 2],
            subsets: vec![Subset {
                surface: 0,
                face_start: 0,
                face_count: 1,
                vertex_start: 0,
                vertex_count: 3,
                stippled: false,
            }],
            drawing_sphere: Some(([0.0, 0.0, 0.0], 1.0)),
        })
    }

    /// One block for every fixture; the origins are block-local to it.
    const CELL: u32 = 0xA9B4_0001;

    fn instance(gfx: u32, mesh: Arc<TriMesh>, origin: [f32; 3], scale: [f32; 3]) -> StaticInstance {
        let frame = Frame {
            origin,
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        StaticInstance {
            placement: StaticPlacement {
                did: DataId::new(gfx),
                kind: StaticKind::GfxObj,
                cell: CELL,
                frame,
            },
            parts: vec![DrawablePart {
                reg_frame: frame,
                gfx: DataId::new(gfx),
                cell: CELL,
                frame,
                scale,
                mesh,
                degrade: None,
                lods: vec![],
                sort_center: [0.0; 3],
                bbox: ([0.0; 3], [0.0; 3]),
                physics_radius: None,
                has_physics_bsp: false,
                physics_sphere: None,
                drawing_sphere: None,
                geom: None,
            }],
            lights: vec![],
            cylspheres: vec![],
            scale,
            land_cells: vec![],
            shadows: vec![],
        }
    }

    fn plain_load(type_bits: u32) -> impl FnMut(DataId) -> Result<Material, Infallible> {
        move |_| Ok(mat(type_bits, 0.0))
    }

    /// REGRESSION PIN (ADR 0009 §2), roadmap BB3 — `world/envcell.md` §3.11.1
    /// as built: a subset whose surface carries no image bits is skipped by a
    /// CELL's own geometry and by a BUILDING shell, and drawn by an ordinary
    /// object; a textured subset is drawn by all three. The test is the type
    /// word's image bits and nothing else — a solid surface at translucency 1.0
    /// is skipped for the same reason an opaque one is.
    #[test]
    fn a_cell_and_a_building_shell_never_draw_a_solid_colour_surface() {
        let m = tri_mesh(&[0x0800_0001]);
        let object = instance(0x0100_0001, m.clone(), [0.0; 3], [1.0; 3]);
        let mut shell = instance(0x0100_0002, m.clone(), [0.0; 3], [1.0; 3]);
        shell.placement.kind = StaticKind::Building;
        let room = instance(0x0100_0003, m, [0.0; 3], [1.0; 3]);
        let items = |g: StaticsScene| g.opaque.len() + g.clip.len() + g.alpha.len();
        for (bits, solid) in [
            (sb::TYPE_SOLID, true),
            (sb::TYPE_SOLID | sb::TYPE_TRANSLUCENT, true),
            (sb::TYPE_TEXTURED, false),
            (sb::TYPE_CLIPMAP, false),
        ] {
            let obj = build_statics_scene(
                std::slice::from_ref(&object),
                &SceneParams::default(),
                plain_load(bits),
            )
            .unwrap();
            assert_eq!(
                items(obj),
                1,
                "an object draws its subset whatever the surface ({bits:#x})"
            );
            let sh = build_statics_scene(
                std::slice::from_ref(&shell),
                &SceneParams::default(),
                plain_load(bits),
            )
            .unwrap();
            assert_eq!(
                items(sh),
                usize::from(!solid),
                "a building shell skips a solid-colour subset and draws a textured one ({bits:#x})"
            );
            let rm =
                build_indoor_scene(Some(&room), &[], &SceneParams::default(), plain_load(bits))
                    .unwrap();
            assert_eq!(
                items(rm),
                usize::from(!solid),
                "a cell skips a solid-colour subset and draws a textured one ({bits:#x})"
            );
        }
    }

    /// Two unlit instances of the same GfxObj share one MeshData; each still
    /// gets its own draw item with its own model matrix; materials load once
    /// per surface DID.
    #[test]
    fn meshes_dedupe_items_do_not() {
        let m = tri_mesh(&[0x0800_0001]);
        let statics = [
            instance(0x0100_0001, m.clone(), [10.0, 0.0, 0.0], [1.0; 3]),
            instance(0x0100_0001, m, [0.0, 20.0, 0.0], [2.0, 2.0, 2.0]),
        ];
        let g = build_statics_scene(
            &statics,
            &SceneParams::default(),
            plain_load(sb::TYPE_SOLID),
        )
        .unwrap();
        assert_eq!(g.meshes.len(), 1);
        assert_eq!(g.materials.len(), 1);
        assert_eq!(g.opaque.len(), 2);
        assert!(g.clip.is_empty() && g.alpha.is_empty());
        // Model matrices carry the placement translation and draw-time scale.
        let p0 = g.opaque[0].model * Vec4::new(1.0, 0.0, 0.0, 1.0);
        assert_eq!(p0.truncate().to_array(), [11.0, 0.0, 0.0]);
        let p1 = g.opaque[1].model * Vec4::new(1.0, 0.0, 0.0, 1.0);
        assert_eq!(p1.truncate().to_array(), [2.0, 20.0, 0.0]);
        // Never burned: §3.6.8's `copyVert` seed, opaque white (A·R91).
        assert_eq!(g.meshes[0].vertices[0].diffuse, [0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!(g.meshes[0].vertices[1].uv, [1.0, 0.0]);
    }

    /// §3.6 routing: an opaque subset draws inline; a clipmap subset defers
    /// to the clip list flagged forceAlpha; a translucent subset defers to
    /// the alpha list; insertion order is traversal order.
    #[test]
    fn defer_routing() {
        let m = tri_mesh(&[0x0800_0001]);
        let statics = [
            instance(0x0100_0001, m.clone(), [0.0; 3], [1.0; 3]),
            instance(0x0100_0002, m.clone(), [1.0; 3], [1.0; 3]),
            instance(0x0100_0003, m, [2.0; 3], [1.0; 3]),
        ];
        // Per-DID materials: the load closure keys off the call count via
        // instance order — every instance shares surface 0x08000001, so use
        // three scenes instead.
        let opaque = build_statics_scene(
            &statics[..1],
            &SceneParams::default(),
            plain_load(sb::TYPE_TEXTURED),
        );
        let clip = build_statics_scene(
            &statics[1..2],
            &SceneParams::default(),
            plain_load(sb::TYPE_CLIPMAP),
        );
        let alpha = build_statics_scene(&statics[2..], &SceneParams::default(), |_| {
            Ok::<_, Infallible>(mat(sb::TYPE_TEXTURED | sb::TYPE_TRANSLUCENT, 0.5))
        });
        let (o, c, a) = (opaque.unwrap(), clip.unwrap(), alpha.unwrap());
        assert_eq!((o.opaque.len(), o.clip.len(), o.alpha.len()), (1, 0, 0));
        assert_eq!((c.opaque.len(), c.clip.len(), c.alpha.len()), (0, 1, 0));
        // **Item TP2d** — this asserted the opposite until A·R216 read the
        // bytes: `render/material.md` §3.6 item 2 appends EVERY entry on the
        // ordinary deferral, clipmap included, with `overrideClipmapSetting =
        // FALSE`, and the flush draws each with `forceAlpha =
        // overrideClipmapSetting`. So a deferred clipmap runs §3.4's CLIPMAP
        // arm — alpha-tested and, by the write law, depth-WRITTEN.
        assert!(
            !c.clip[0].force_alpha,
            "a deferred clipmap is drawn with forceAlpha = FALSE (§3.6 item 2), so it alpha-tests and writes depth"
        );
        let bs = c.materials[c.clip[0].material].bind_state(c.clip[0].force_alpha);
        assert!(
            bs.alpha_test_ref.is_some() && bs.depth_write,
            "§3.4: a clip-list clipmap alpha-tests and writes depth"
        );
        assert_eq!((a.opaque.len(), a.clip.len(), a.alpha.len()), (0, 0, 1));
        assert!(!a.alpha[0].force_alpha);
    }

    /// **A GfxObj part is never burned (lighting.md §3.4, A·R81).**
    ///
    /// The burn-in's one call site is `DrawEnvCell`, on an indoor cell's own built
    /// mesh; `DrawMeshInternal` — which is what an object part reaches — never burns,
    /// and neither does the landscape. So two instances of the same GfxObj share one
    /// mesh **even when one of them sits inside a light's reach**, where this used to
    /// split them into a lit copy and an unlit one.
    ///
    /// The arithmetic itself is untouched and still CONFIRMED: `burn_static_lights`
    /// answers a real burn for the near instance, and nothing in this path asks it.
    /// That is the whole shape of the correction — the formula was right, the
    /// TRIGGER was wrong.
    #[test]
    fn a_gfxobj_part_is_never_burned() {
        let m = tri_mesh(&[0x0800_0001]);
        // One instance near a light, one far outside its reach.
        let statics = [
            instance(0x0100_0001, m.clone(), [0.0; 3], [1.0; 3]),
            instance(0x0100_0001, m, [500.0, 0.0, 0.0], [1.0; 3]),
        ];
        let lights = [BlockLight {
            light_type: 0,
            cell: CELL,
            frame: Frame {
                origin: [0.0, 0.0, 0.5],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            color: [1.0, 1.0, 1.0],
            intensity: 1.0,
            falloff: 10.0,
        }];
        let params = SceneParams {
            lights: &lights,
            ..Default::default()
        };
        let g = build_statics_scene(&statics, &params, plain_load(sb::TYPE_SOLID)).unwrap();
        assert_eq!(
            g.meshes.len(),
            1,
            "neither instance is burned, so both share one mesh"
        );
        assert_eq!(
            g.meshes[0].vertices[0].diffuse,
            [0xFF, 0xFF, 0xFF, 0xFF],
            "§3.6.8's copyVert seed: opaque white, so C_A = C_D = (1,1,1)"
        );
        assert_eq!(
            g.opaque[0].light_mode,
            LightMode::OutdoorObject,
            "and the draw item says which regime that white came from — the shader \
             cannot tell a copyVert seed from a burn by its bytes"
        );

        // …and the light really does reach the near instance, so the assertion above
        // is the trigger being right and not the fixture being unlit. A gate that
        // cannot tell those apart proves nothing.
        //
        // The comparison is against the BURN's own zero (black, alpha FF) and not
        // against `UNBURNED_DIFFUSE`: since A·R91 that constant is opaque white, so
        // "the burn differs from the unburned seed" would now be satisfied by a burn
        // that merely failed to saturate — the check would have quietly changed what
        // it asks.
        const BURN_ZERO: u32 = 0xFF00_0000;
        let v: Vec<([f32; 3], [f32; 3])> = statics[0].parts[0]
            .mesh
            .vertices
            .iter()
            .map(|v| (v.pos, v.normal))
            .collect();
        let would_burn =
            crate::lighting::burn_static_lights(&v, CELL, &statics[0].parts[0].frame, &lights, 1.3);
        assert!(
            would_burn.iter().any(|&d| d != BURN_ZERO),
            "the arithmetic still answers a real burn — it is simply not called here"
        );
    }

    /// The rotation matrix is rotation-only — translation and scale do not
    /// leak into the normal transform.
    #[test]
    fn rot_is_rotation_only() {
        let m = tri_mesh(&[0x0800_0001]);
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let frame = Frame {
            origin: [5.0, 6.0, 7.0],
            quat: [s, 0.0, 0.0, s],
        };
        let statics = [StaticInstance {
            placement: StaticPlacement {
                did: DataId::new(0x0100_0003),
                kind: StaticKind::GfxObj,
                cell: CELL,
                frame,
            },
            parts: vec![DrawablePart {
                reg_frame: frame,
                gfx: DataId::new(0x0100_0003),
                cell: CELL,
                frame,
                scale: [3.0, 3.0, 3.0],
                mesh: m,
                degrade: None,
                lods: vec![],
                sort_center: [0.0; 3],
                bbox: ([0.0; 3], [0.0; 3]),
                physics_radius: None,
                has_physics_bsp: false,
                physics_sphere: None,
                drawing_sphere: None,
                geom: None,
            }],
            lights: vec![],
            cylspheres: vec![],
            scale: [3.0, 3.0, 3.0],
            land_cells: vec![],
            shadows: vec![],
        }];
        let g = build_statics_scene(
            &statics,
            &SceneParams::default(),
            plain_load(sb::TYPE_SOLID),
        )
        .unwrap();
        let n = g.opaque[0].rot * Vec4::new(1.0, 0.0, 0.0, 0.0);
        assert!((n.truncate().length() - 1.0).abs() < 1e-6);
        assert!((n.y - 1.0).abs() < 1e-6 && n.x.abs() < 1e-6);
        assert_eq!(n.w, 0.0);
    }

    /// B.10: the dressed material cache is keyed by the override's CONTENT and
    /// by the INSTANCE, and both halves matter for a different reason.
    ///
    /// *Per instance* is correctness: §3.8 gives each part-array its own
    /// modified palette, so two creatures' part 0 must not share a material.
    /// The old key was the part index alone, which was sound only because the
    /// one caller drew one object.
    ///
    /// *Per content* is what makes a crowd affordable: §3.8 hands ONE palette to
    /// every part of a part-array, so parts whose override is the same object
    /// share one load — retail's `CopySurfaces` clone, as a cache key. A key of
    /// (instance, part) would decode this creature's shared surface once per
    /// part, and this test would see 6 materials where the right answer is 4.
    #[test]
    fn dressed_material_groups_are_per_instance_and_per_override() {
        let mesh = tri_mesh(&[0x0800_0001]);
        let three_parts = |gfx: u32| {
            let mut inst = instance(gfx, mesh.clone(), [0.0; 3], [1.0; 3]);
            let p = inst.parts[0].clone();
            inst.parts = vec![p.clone(), p.clone(), p];
            inst
        };
        let (a, b, plain) = (
            three_parts(0x0100_0001),
            three_parts(0x0100_0002),
            three_parts(0x0100_0003),
        );

        // Two creatures, each with its OWN shift palette (§3.8: one per
        // part-array), and one part of the first also carrying a texture swap.
        let pal_a = Arc::new((DataId::new(0x0400_0010), vec![0x1111_1111u32; 0x800], None));
        let pal_b = Arc::new((DataId::new(0x0400_0010), vec![0x2222_2222u32; 0x800], None));
        let dressed = |pal: &Arc<(DataId, Vec<u32>, Option<DataId>)>| PartAppearance {
            gfx: None,
            texture_swaps: HashMap::new(),
            shift_palette: Some(pal.clone()),
        };
        let mut swapped = dressed(&pal_a);
        swapped
            .texture_swaps
            .insert(0x0500_0001, DataId::new(0x0500_0002));

        let a_apps = vec![dressed(&pal_a), dressed(&pal_a), swapped];
        let b_apps = vec![dressed(&pal_b), dressed(&pal_b), dressed(&pal_b)];
        // A part with no override at all shares the plain group with every
        // other plain part in the scene, dressed neighbours or not.
        let plain_apps = vec![PartAppearance::default(); 3];

        let mut seen: Vec<(u32, bool, Option<usize>)> = Vec::new();
        let scene = build_dressed_objects_scene(
            &[
                (&a, a_apps.as_slice()),
                (&b, b_apps.as_slice()),
                (&plain, plain_apps.as_slice()),
            ],
            &SceneParams::default(),
            LightMode::OutdoorObject,
            |did, app| -> Result<Material, Infallible> {
                seen.push((
                    did.raw(),
                    !app.texture_swaps.is_empty(),
                    app.shift_palette
                        .as_ref()
                        .map(|p| Arc::as_ptr(p) as *const u8 as usize),
                ));
                Ok(mat(sb::TYPE_SOLID, 0.0))
            },
        )
        .unwrap();

        // A's palette-only parts, A's swapped part, B's palette, and plain.
        assert_eq!(
            scene.materials.len(),
            4,
            "expected 4 distinct overrides over 9 parts, got {seen:?}"
        );
        assert_eq!(seen.len(), 4, "one load per distinct override");
        assert!(
            seen.iter().any(|s| s.2.is_none() && !s.1),
            "the plain part must load with no override at all"
        );
        assert_eq!(
            seen.iter().filter(|s| s.1).count(),
            1,
            "exactly one load carries the texture swap"
        );
        // Nine parts still draw, whatever they share.
        assert_eq!(scene.opaque.len(), 9);
    }
}

/// **Item EM3 — an instrument (class D)**: one device object's draw state,
/// [`StaticsRenderer::em3_object_census`]'s answer; counts are slots.
#[derive(Debug, Clone, Copy, Default)]
pub struct Em3Census {
    pub slots: usize,
    /// The first slot's degrade mode (1 rigid, 2–5 billboard) and its part's level word (item CF2).
    pub mode: u32,
    pub level: u8,
    /// The first slot's object `CYpt` (`f32::MAX` = never written).
    pub obj_cypt: f32,
    /// The land cell that admitted the first slot this pass (0 = none).
    pub admit_cell: u32,
    pub filed: usize,
    pub admitted: usize,
    pub nodraw: usize,
    pub level_hidden: usize,
    pub billboard: usize,
    pub want_facing: usize,
    pub lw1_kept: usize,
    pub device_facing: usize,
    pub edge_on: usize,
    pub edge_on_drawn_says_facing: usize,
}

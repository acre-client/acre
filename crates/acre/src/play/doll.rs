//! The paperdoll viewport and the examination window's avatar — the mini-scene, its framing,
//! `RedressCreature`, and the appraisal binding the examination window draws from (moved out of
//! `acre.rs` at the 2026-09-10 split, see [`super`]).

use crate::appearance::obj_desc_from_wire;
use crate::panels::examine::{AppraiseEnv, ExamineView};
use crate::panels::launched::{self};
use crate::partlight::ObjLight;
use crate::play::app::App;
use crate::play::capture::capture_viewport;
use crate::play::viewfx::{update_viewport_degrades, ModelMade, ViewEffects};
use crate::scene::{dress_instance, Dats};
use ac_dat::animation::Animation;
use ac_dat::did::{divine_type, DB_TYPE_SETUP};
use ac_dat::didmapper::MAP_UIASSET;
use ac_dat::motion::AnimData;
use ac_proto::objects;
use ac_render::camera::FlyCamera;
use ac_render::convert;
use ac_render::headless::HEADLESS_FORMAT;
use ac_render::material::{load_material_routed, SurfaceOverride};
use ac_render::statics::{
    build_dressed_scene, SceneParams, SkyParams, StaticsRenderer, StaticsScene,
};
use ac_render::texture::PortalPool;
use ac_types::frame::quat_for_heading;
use ac_types::{DataId, ObjectId};
use ac_ui::panels;
use ac_world::block::{CellSource, StaticKind, StaticPlacement};
use ac_world::seq::{SeqNode, Sequence};
use glam::{Quat, Vec3};

/// `types/enums.md` §8.5.3/§9.6: the portal's race `EnumMapper` — the heritage
/// display names (`1 Aluvian`, …) `types/appraisal.md` §3.13.1's wield and
/// activation requirements print.
pub const HERITAGE_ENUM_MAPPER: u32 = 0x2200_000B;

/// `types/appraisal.md` §3.15.10's other display mapper — `PropertyInt 113
/// Gender` → `Male` / `Female`, which `types/character.md` §3.6's header line
/// joins with the heritage name.
pub const GENDER_ENUM_MAPPER: u32 = 0x2200_000A;

/// `types/appraisal.md` §3.15.10's third display mapper — CreatureType, 102
/// rows, behind `AppraisalSystem::InqCreatureDisplayName`. It feeds §3.13.1 row
/// 10's `<creature> slayer` clause and §3.15.9's kind-11 wield requirement.
pub const CREATURE_TYPE_ENUM_MAPPER: u32 = 0x2200_000E;

/// `messages-inbound.md` §3.12.2: a character title is a bare `u32` on the
/// wire and the whole vocabulary is in the DAT — EMAPPER row 0x10000006
/// (`CharacterTitle`) maps the id to a string KEY, and STRINGTABLE row
/// 0x10000007 (`CharacterTitle`, record 0x2300000E) maps that key's hash to
/// the display text. Both are two-level walks off the master map.
pub const EMAPPER_ROW_CHARACTER_TITLE: u32 = 0x1000_0006;

pub const STRINGTABLE_ROW_CHARACTER_TITLE: u32 = 0x1000_0007;

// -------------------------------------------------------------------------------------
// The paperdoll doll (widgets.md §4.7)
// -------------------------------------------------------------------------------------

/// The doll's fixed pose (`widgets.md` §4.7): the clone stands at the origin
/// with heading 191.3679°, lit by one distant light (intensity 2.0).
pub const DOLL_HEADING_DEG: f32 = 191.3679;

/// `ui/panels.md` §6.3.1 point 6: `gmPaperDollUI::PostInit`'s
/// `UIElement_Viewport::SetCamera(position (0.12, −2.4, 0.88), direction (0, 0, 0))`
/// — the camera of every heritage [`update_for_race`] does not override. The
/// zero direction is no rotation at all, as for the examine avatar.
pub const DOLL_EYE: [f32; 3] = [0.12, -2.4, 0.88];

/// `widgets.md` §4.7: `CreatureMode`'s constructor sets `m_fFOVRadians` = π/4
/// and `Render` applies it unless `UseSmartboxFOV` was called — whose one caller
/// is the game view. `UseSharpMode` is only the −1.4 LOD bias ([`Doll::aim`]),
/// so the paperdoll and the examine avatar share this projection.
pub const CREATURE_FOV_RAD: f32 = std::f32::consts::FRAC_PI_4;

/// §6.3.1 point 1 step 3: `set_sequence_animation(m_didAnimation, clear = 1,
/// low_frame = 1, framerate = 0.0)`. `high_frame` keeps `AnimData`'s default −1
/// (point 4); framerate 0 makes `update_internal`'s step `0 × quantum`, so
/// `frame_number` stays on `low_frame` for good.
pub const PAPERDOLL_LOW_FRAME: i32 = 1;

pub const PAPERDOLL_FRAMERATE: f32 = 0.0;

/// How a [`Doll`] poses its clone — the difference between the two drivers
/// that §6.3.1 point 3 is about: the SAME `AddObject → SetPlacementFrame(0, 1)`
/// call is live on one and dead on the other, because of what ran before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DollPose {
    /// `BasicCreatureExamineUI::Init`: no animation, so `curr_anim` stays null
    /// and `CSequence::get_curr_animframe` falls back to placement key 0.
    Placement,
    /// `gmPaperDollUI::RedressCreature`: the UIASSET animation named by this
    /// map-7 enum, installed frozen on [`PAPERDOLL_LOW_FRAME`] BEFORE `AddObject`,
    /// so key 0 is stored and never read.
    Frozen { uiasset: u32 },
}

/// What `gmPaperDollUI::UpdateForRace` leaves the doll with for one
/// `HeritageGroup` (§6.3.1 point 2's table).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RaceDoll {
    /// The UIASSET enum `m_didAnimation` is resolved from.
    pub uiasset: u32,
    /// The camera position; the direction is `(0, 0, 0)` in every arm.
    pub eye: [f32; 3],
}

/// §6.3.1 point 2's table, whole. Four heritages move the camera and the two
/// Olthoi heritages also swap the animation; the `default` arm jumps past the
/// shared `SetCamera` tail, so every unlisted heritage (1–5, 10, 11, and 0)
/// keeps PostInit's camera and the ctor's `PaperDollAnimation`.
pub fn update_for_race(heritage: u32) -> RaceDoll {
    use ac_dat::didmapper::{
        UIASSET_CHARGEN_OLTHOI_ACID_ANIMATION as OLTHOI_ACID,
        UIASSET_CHARGEN_OLTHOI_ANIMATION as OLTHOI, UIASSET_PAPERDOLL_ANIMATION as PAPERDOLL,
    };
    let (uiasset, eye) = match heritage {
        6 | 7 => (PAPERDOLL, [0.12, -3.0, 0.88]),
        8 => (PAPERDOLL, [0.12, -3.4, 1.0]),
        9 => (PAPERDOLL, [0.12, -3.4, 0.88]),
        12 => (OLTHOI, [0.12, -3.4, 0.88]),
        13 => (OLTHOI_ACID, [0.12, -3.4, 0.88]),
        _ => (PAPERDOLL, DOLL_EYE),
    };
    RaceDoll { uiasset, eye }
}

/// The paperdoll's `CSequence` after `set_sequence_animation` (§6.3.1 points 3
/// and 4): `clear` empties it, `append_animation` adds ONE node — §3.5's clamp
/// of `(low 1, high −1)` over the record's frame count — and seeds
/// `frame_number` from `get_starting_frame`, which is `low_frame` for a
/// framerate ≥ 0. `None` for a record with no frames.
pub fn paperdoll_sequence(anim: &Animation) -> Option<Sequence> {
    let data = AnimData {
        anim_id: anim.did,
        low_frame: PAPERDOLL_LOW_FRAME,
        high_frame: -1,
        framerate: PAPERDOLL_FRAMERATE,
    };
    if anim.num_frames() == 0 {
        return None;
    }
    let (low, high) = data.clamped(anim.num_frames());
    Sequence::new(
        vec![SeqNode {
            anim: data.anim_id,
            low,
            high,
            framerate: data.framerate,
        }],
        0,
    )
}

/// `DBObj::GetDIDByEnum(uiasset, 7)` and the `ANIM` record it names.
pub fn uiasset_animation(dats: &mut Dats, uiasset: u32) -> Result<Animation, String> {
    let did = ac_dat::didmapper::did_by_enum(&mut dats.portal(), MAP_UIASSET, uiasset)
        .ok_or_else(|| format!("UIASSET enum {uiasset:#010x} does not resolve"))?;
    let bytes = dats
        .portal()
        .record(DataId::new(did))
        .map_err(|e| format!("animation {did:#010x}: {e}"))?
        .ok_or_else(|| format!("animation {did:#010x} is not in the portal"))?;
    Animation::parse(&bytes).map_err(|e| format!("animation {did:#010x}: {e}"))
}

/// `SetLight(DISTANT_LIGHT, 2.0, v)`'s `v` for the paperdoll, the examine avatar and the
/// creator's 3-D view — "the same three words at the same body offsets" (`types/appraisal.md`
/// §3.16.3, `ui/frontend.md` §6.17.2). Portal space passes it with `v.y` negated
/// ([`crate::portalspace::TUNNEL_LIGHT_DIR`]).
pub const VIEWPORT_LIGHT_DIR: [f32; 3] = [0.3, 1.9, 0.65];

/// That light's intensity.
pub const VIEWPORT_LIGHT_INTENSITY: f32 = 2.0;

/// `CreatureMode`'s constructor ambient (`widgets.md` §4.7), `(0.3, 0.3, 0.3)`.
pub const CREATURE_AMBIENT: f32 = 0.3;

/// A `CreatureMode` scene's light (`ui/widgets.md` §4.7.1, A·R346): the scene's one DISTANT
/// light and `D3DRS_AMBIENT`, and nothing else.
///
/// - **Direction.** `SetLightDirection(0, v)` → `LIGHTINFO::SetDirection`:
///   `u = v · (1 / |v|)`, `Frame::set_vector_heading(u)`. `config_hardware_light`'s DISTANT
///   arm hands D3D `(u.x, u.z, u.y)` with NO negation, the way the light TRAVELS, so a vertex
///   takes `max(0, −N·u)`. In AC space, toward the light is `−u`. The `(x, z, y)` swap is the
///   device's axes, and the dot product is the same in either.
/// - **Diffuse** = colour · intensity = white × 2.0 (`lighting.md` §3.3 / §3.6.7).
/// - **Ambient** = `quantise8(0.3 · ambientBoostFactor)` = `0x4C` (76/255).
/// - **The regime.** `CreatureMode::Render` draws under `useSunlight == 0` and zeroes both
///   light lists first, so this light takes slot 0 of every mesh and the world sun, the
///   viewer light and every world light never reach the scene, the pre-world creator
///   included. The statics shader's per-vertex `saturate(C_A · AMBIENT + C_D · Diffuse ·
///   max(0, N·L̂))` with `C_A = C_D = 1` (§3.6.8) is the fixed-function term.
pub fn creature_mode_light(v: [f32; 3], intensity: f32) -> SkyParams {
    let u = Vec3::from_array(v) * (1.0 / Vec3::from_array(v).length());
    let amb = f32::from(ac_render::lighting::quantise8(
        CREATURE_AMBIENT * ac_render::lighting::AMBIENT_BOOST_DEFAULT,
    )) / 255.0;
    SkyParams {
        dir_to_sun: (-u).to_array(),
        sun_color: [intensity; 3],
        ambient: [amb; 3],
        // Item DOOR2: a `CreatureMode` scene runs no land pass; its draws take `sun_color`.
        land_sun: [intensity; 3],
    }
}

/// The paperdoll's, the examine avatar's and the creator view's light (§4.7.1): `u = (0.1478,
/// 0.9358, 0.3201)`, travelling away from the camera and upward, so the figure's front is lit
/// from below-left and its crown and back take the ambient alone.
pub fn viewport_light() -> SkyParams {
    creature_mode_light(VIEWPORT_LIGHT_DIR, VIEWPORT_LIGHT_INTENSITY)
}

/// The clone's frame in the scene's cell: the origin, heading [`DOLL_HEADING_DEG`].
pub fn doll_frame() -> ac_dat::setup::Frame {
    let q = quat_for_heading(DOLL_HEADING_DEG);
    ac_dat::setup::Frame {
        origin: [0.0; 3],
        quat: [q.w, q.x, q.y, q.z],
    }
}

/// How a mini-scene is framed. The Viewport widget has exactly two drivers
/// (`widgets.md` §4.7) and the camera is one of the six ways they differ.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DollCamera {
    /// `gmPaperDollUI`: `PostInit`'s fixed position, or `UpdateForRace`'s
    /// override of it ([`update_for_race`]); the projection is
    /// [`CREATURE_FOV_RAD`].
    Fixed { eye: [f32; 3] },
    /// `BasicCreatureExamineUI::Init` step 9 (`types/appraisal.md` §3.16.3):
    /// computed from the clone's bounding box and the element's RUNTIME rect,
    /// which is what makes the framing follow a resized window.
    FitBounds,
}

/// §3.16.3 step 9's constant: `1 / (2·tan(π/8))`, the distance at which `fit`
/// exactly fills a 45° vertical field of view. It is not a magic number — the
/// scene's `m_fFOVRadians` is π/4 and the examine viewport calls neither
/// `UseSharpMode` nor `UseSmartboxFOV`, so it renders at that default.
/// How tall retail draws the examine avatar, as a percentage of the viewport
/// element's runtime rect — **measured off retail's own crop**, which is the
/// whole point of the number (board defect 80).
///
/// Source: `screenshots/side-by-side/appraisal-npc/…162318.png`, the retail
/// client at 2560x1440, the reference character examining `Pathwarden Thorolf`. The same
/// window on the same shard reports a runtime rect of **300 x 695** (the probe
/// prints it), and in that crop the figure runs from the top of the hair to the
/// bottom of the boots in **~545 px**: 545 / 695 = 78 %.
///
/// The tolerance is deliberately loose. The reference is one measurement of one
/// humanoid with an edge that antialiases into a dark panel, so it is worth
/// about ±3 points on its own; ±7 covers that and the spread between two
/// differently equipped human characters, and still fails everything this
/// client has ever drawn here (86 %, 94 %, 95 % on three live subjects).
pub const RETAIL_AVATAR_HEIGHT_PCT: f64 = 78.0;

pub const RETAIL_AVATAR_HEIGHT_TOL: f64 = 7.0;

pub const EXAMINE_FIT_K: f32 = 1.2071068;

pub const EXAMINE_FOV_RAD: f32 = CREATURE_FOV_RAD;

/// A mini-scene for the Viewport widget (`widgets.md` §4.7): a clone whose scene is drawn
/// straight into the frame at the element's box every frame it is shown (a
/// `UIViewportObject`: no surface, no raster, no upload — [`Doll::record`], item DV1), or,
/// for a capture, offscreen and read back ([`Doll::capture`]). The clone is made at the
/// dress and re-made only when the model, its appearance or the driver changes (§4.7.2) —
/// never on a fog change, never on a resize.
///
/// Two drivers share this (§3.16.3's table of six differences): the paperdoll's
/// dressed clone of the PLAYER, and the examination window's clone of the
/// EXAMINED object. They differ in subject, lifetime, re-dress, animation and
/// camera — none of which is this type's business — and they share the widget,
/// the backdrop law, the heading and the light, which are. Each driver owns its
/// own instance so their caches cannot thrash against each other.
pub struct Doll {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The texture preferences (`pipeline.md` §3.7.1: the samplers, and the
    /// `CreatureMode::Render` bias — −1.4 while drawing the character preview
    /// whenever `Render.TextureFiltering < 2`).
    pub prefs: ac_render::sampling::TexturePrefs,
    pub key: Option<DollKey>,
    /// The last [`DollCamera::FitBounds`] framing this instance computed, for
    /// the gate to read (board defect 80). The scale of the examine avatar is
    /// four numbers and a branch; a coverage percentage with nothing to compare
    /// it against is what let the figure ship at the wrong size, so the row
    /// prints the inputs rather than only the outcome.
    pub framing: Option<Framing>,
    /// The device's fog states the next render draws with
    /// (`render/lighting.md` §3.8.4: `CreatureMode::Render` is a fixed-function
    /// draw like any other and nothing turns fog off for it; `ui/widgets.md` §4.7.1 (4):
    /// [`ac_render::fog::FogDevice::ui_scene_state`]). The owner writes
    /// it before [`Doll::ensure`].
    pub fog: ac_render::fog::FogState,
    /// The fog the renderer holds — a change is one uniform write, never a rebuild (§4.7.1:
    /// the scene inherits the device's fog; item DV1).
    drawn_fog: ac_render::fog::FogState,
    /// Each part's private material (`render/lighting.md` §3.6.10), `(luminosity, diffuse)`,
    /// as the renderer holds it — what the clone's ONE part-light state (the owner's
    /// [`ObjLight`], handed to [`Doll::prepare`]) last put on the device. A change alone
    /// re-captures the kept renderer; it does not rebuild the clone.
    drawn_lights: Vec<Option<(f32, f32)>>,
    /// Item CLONE2 — each part's `(luminosity, diffuse)` as the clone's own hook types 3–6
    /// last handed them to its light state ([`crate::partlight::forward_hook_lighting`]).
    hook_lit: Vec<(f32, f32)>,
    /// **Item SCALE1** — the clone's `m_scale` the last build composed its parts at: the
    /// source's copy (`MorphToExistingObject`, `ui/widgets.md` §4.7.2 step 2), or what a
    /// `ScaleHook` of its own scripts last wrote ([`ViewEffects::model_scale`]).
    dressed_scale: f32,
    /// Item CLONE1 (U81) — the clone's part terms `(translucency, NoDraw)` the renderer
    /// holds: what `MorphToExistingObject`'s push (and any later translucency hook of the
    /// clone's own scripts) last handed it ([`push_clone_terms`]).
    drawn_terms: Vec<(f32, bool)>,
    /// The last build's renderer, kept for a light-only re-capture.
    renderer: Option<StaticsRenderer>,
    /// How many parts the last build's clone has — the part array `SetPartLighting`
    /// indexes.
    pub part_count: usize,
    /// `Timer::cur_time` for the next render — the owner writes it before [`Doll::ensure`],
    /// like the fog (`CreatureMode::Render`'s `update_position`, `ui/widgets.md` §4.7.2).
    pub now: f64,
    /// The clone's Setup emitters (item DE1, [`crate::play::viewfx`]), and which clone they
    /// belong to: the paperdoll's by its Setup alone (`RedressCreature` builds the clone once
    /// and re-dresses it), the examine avatar's by Setup and appearance (`Init` makes a new
    /// clone per subject).
    fx: Option<ViewEffects>,
    fx_for: Option<(u32, Option<objects::ObjDesc>)>,
    /// When [`Doll::reinit`] deleted the clone: the `Timer::cur_time` its replacement is made
    /// at (`makeObject` inside `Init`, `types/appraisal.md` §3.16.3 step 5; item AV1).
    made_at: Option<f64>,
    /// The last build's part frames and camera frame — what the per-draw particle update and
    /// the billboard aim read.
    frames: Vec<ac_dat::setup::Frame>,
    eye: ac_dat::setup::Frame,
    /// The last build's camera: the eye, the FOV and the far plane (`SetViewport`
    /// recomputes only the aspect from the element's rect at each `Render`).
    lens: (Vec3, f32, f32),
    /// The `(box, drawn part)` the projection was last aimed at ([`Doll::aim`]).
    aimed: Option<(DollRect, DollRect)>,
}

/// A screen rectangle in pixels, `(x, y, w, h)`.
pub type DollRect = (i32, i32, i32, i32);

/// Where a [`Doll`]'s renderer draws (item DV1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DollTarget {
    /// `UIViewportObject::Render` (`ui/widgets.md` §4.7): straight into the frame's target —
    /// this format — at the element's box, among the UI's quads.
    Frame(wgpu::TextureFormat),
    /// A capture's offscreen target, read back for the CPU composite (`--hud-shot`).
    Capture,
}

/// Hand each part's held material to the doll's one object (index 0) — only the parts
/// whose material changed (`render/lighting.md` §3.6.10).
fn apply_part_lights(
    r: &mut StaticsRenderer,
    queue: &wgpu::Queue,
    want: &[Option<(f32, f32)>],
    have: &[Option<(f32, f32)>],
) {
    for i in 0..want.len().max(have.len()) {
        let (w, h) = (
            want.get(i).copied().flatten(),
            have.get(i).copied().flatten(),
        );
        if w != h {
            r.set_part_material(queue, 0, i, w);
        }
    }
}

/// Item CLONE2 — the clone's hook types 3–6 (`physics/animation.md` §3.4.4: `SetLuminosity` /
/// `SetDiffusion` per part) into its one part-light state `light` — the same
/// `curLuminosity` / `curDiffuse` the paperdoll's selection flash writes
/// (`render/lighting.md` §3.6.10), through the world's own forwarding body.
fn forward_clone_lighting(
    fx: &mut ViewEffects,
    parts: usize,
    hook_lit: &mut Vec<(f32, f32)>,
    light: &mut ObjLight,
) {
    if let Some(lit) = fx.model_part_lighting(parts) {
        crate::partlight::forward_hook_lighting(hook_lit, &lit, light);
    }
}

/// Item CLONE1 (U81) — the clone's part terms onto the doll's one object (index 0), through
/// the same device write the world's dynamics take (`CPhysicsPart::SetTranslucency`:
/// `StaticsRenderer::set_part_translucency` + the NoDraw bit, as `push_part_terms` does) —
/// only the parts whose terms changed since the renderer last took them.
fn push_clone_terms(
    r: &mut StaticsRenderer,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    want: &[(f32, bool)],
    have: &mut Vec<(f32, bool)>,
) {
    for (i, &(t, no_draw)) in want.iter().enumerate() {
        if have.get(i) != Some(&(t, no_draw)) {
            r.set_part_translucency(device, queue, 0, i, t);
            r.set_part_nodraw(0, i, no_draw);
        }
    }
    *have = want.to_vec();
}

/// §3.16.3 step 9's inputs and its answer, recorded so a gate can read them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Framing {
    /// The element's runtime rect, step 8.
    pub rect: (u32, u32),
    /// The clone's bounding-box extents, step 7.
    pub d: [f32; 3],
    /// `true` when the `dz/dx < H/W` arm ran — the object is relatively wider
    /// than the viewport, so `fit` is the height a width-filling object needs.
    pub width_branch: bool,
    pub fit: f32,
    pub dist: f32,
    /// Pixels per world unit at the bbox centre: `1.2071068 · H / dist`. This is
    /// the number a retail crop can be measured against — a rigid feature's
    /// on-screen size divided by its size in the model.
    pub px_per_unit: f32,
}

/// The two rules a Viewport driver brings (§3.16.3's table of differences):
/// how the camera is placed and how the clone is posed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DollDriver {
    pub cam: DollCamera,
    pub pose: DollPose,
}

/// What a [`Doll`]'s clone was made from: setup, scale bits, the dress's revision (the
/// paperdoll's — [`crate::KnownObject::desc_rev`], item INVUI1: a number, never a copy of the
/// descriptor; `None` for the examine avatar, whose appearance is never re-applied, §3.16.3),
/// the driver, and the target.
pub type DollKey = (u32, u32, Option<u64>, DollDriver, DollTarget);

impl Doll {
    /// **Item UT1** — the model's fired sound hooks, the scene camera's frame (the listener
    /// `CreatureMode::Render` swaps in) and the model's own frame (the source).
    pub fn take_sounds(&mut self) -> crate::play::sound::ViewSounds {
        let sounds = self.fx.as_mut().map_or_else(Vec::new, |f| f.take_sounds());
        // Item UT2: the clone's Setup — its `default_stable_id` is its sound table.
        let setup = self.fx_for.as_ref().map(|(s, _)| *s);
        (sounds, self.eye, doll_frame(), setup)
    }

    /// Item TEXV1: the clone's hook 23 / 24 registrations since the last drain.
    pub fn take_tex_velocities(&mut self) -> Vec<(DataId, f32, f32)> {
        self.fx
            .as_mut()
            .map_or_else(Vec::new, |f| f.take_tex_velocities())
    }

    /// Item TEXV1: this frame's registry totals to the clone's renderer
    /// (`StaticsRenderer::set_uv_deltas`).
    pub fn set_uv_deltas(&self, uv: &[(DataId, [f32; 2])]) {
        if let Some(r) = &self.renderer {
            r.set_uv_deltas(uv);
        }
    }

    /// Item TEXV1: `GetIfUsing` on the clone's renderer (`StaticsRenderer::holds_gfx`).
    pub fn holds_gfx(&self, id: DataId) -> bool {
        self.renderer.as_ref().is_some_and(|r| r.holds_gfx(id))
    }

    pub fn new(
        device: wgpu::Device,
        queue: wgpu::Queue,
        prefs: ac_render::sampling::TexturePrefs,
    ) -> Doll {
        Doll {
            device,
            queue,
            prefs,
            key: None,
            framing: None,
            fog: ac_render::fog::FogState::OFF,
            drawn_fog: ac_render::fog::FogState::OFF,
            drawn_lights: Vec::new(),
            hook_lit: Vec::new(),
            dressed_scale: 1.0,
            drawn_terms: Vec::new(),
            renderer: None,
            part_count: 0,
            now: 0.0,
            fx: None,
            fx_for: None,
            made_at: None,
            frames: Vec::new(),
            eye: ac_dat::setup::Frame {
                origin: [0.0; 3],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            lens: (Vec3::ZERO, CREATURE_FOV_RAD, 50.0),
            aimed: None,
        }
    }

    /// The kept renderer, for a harness readback.
    pub fn debug_renderer(&self) -> Option<&StaticsRenderer> {
        self.renderer.as_ref()
    }

    /// The clone's live emitters, `(id, part_index, origin, live motes)` — what a check prints
    /// (item DE1).
    pub fn debug_emitters(&self) -> Vec<(u32, i32, [f32; 3], u32)> {
        self.fx
            .as_ref()
            .map_or_else(Vec::new, ViewEffects::emitters)
    }

    /// The last build's part frames (the clone as drawn), for a check.
    pub fn debug_frames(&self) -> &[ac_dat::setup::Frame] {
        &self.frames
    }

    /// Drop the cached clone, so the next [`Doll::ensure`] rebuilds it (A·R101).
    ///
    /// The subscription end of `messages-inbound.md` §3.7.9's
    /// `RecvNotice_PlayerObjDescChanged`: retail's paperdoll answers the notice
    /// with `gmPaperDollUI::RedressCreature`, which re-applies the player's
    /// visual desc to its own inventory object. Here the rebuild IS the redress,
    /// and it is driven by the notice rather than by the cache key noticing a
    /// different descriptor — a cache key cannot be subscribed to, and §3.7.9's
    /// other two consumers (the barber, the chargen appearance page) will want
    /// the same event.
    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// `BasicCreatureExamineUI::Init` (`types/appraisal.md` §3.16.3; item AV1), run by every
    /// appraisal answer: steps 2–3 remove the scene's object and delete the clone, and step 5
    /// makes a new one at `now` — its default script played anew (`ui/widgets.md` §4.7.2) —
    /// so the next [`Doll::ensure`] re-dresses, re-fits the camera (steps 7–9) and starts a
    /// fresh [`ViewEffects`] stamped `now`. The paperdoll never calls this (§4.7).
    pub fn reinit(&mut self, now: f64) {
        self.key = None;
        self.fx = None;
        self.fx_for = None;
        self.made_at = Some(now);
    }

    /// **`CreatureMode::Render`'s per-frame half, and the clone it draws** (`ui/widgets.md`
    /// §4.7 / §4.7.2; item DV1). The clone is made when there is none, or when the subject's
    /// key changed — the paperdoll's dress (`RedressCreature` on `PlayerObjDescChanged`,
    /// `panels.md` §6.26 / §6.3.1), a new examine subject (`Init` on an accepted `0x00C9`,
    /// [`Doll::reinit`]), the driver or the target. Otherwise this is the frame's work on the
    /// same clone: its parts' held materials (the selection flash), its particles'
    /// `update_position` tick when it has a live script or emitter, and the device's fog
    /// (§4.7.1: inherited — a uniform write, never a rebuild). `desc_rev` is `desc`'s
    /// revision ([`crate::KnownObject::desc_rev`]): the dress is keyed on it (item INVUI1).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        dats: &mut Dats,
        setup: u32,
        scale: f32,
        desc: Option<&objects::ObjDesc>,
        desc_rev: u64,
        src_floor: f32,
        light: &mut ObjLight,
        (w, h): (u32, u32),
        driver: DollDriver,
        target: DollTarget,
    ) -> Result<(), String> {
        let DollDriver { cam, pose: how } = driver;
        let dress = match cam {
            DollCamera::Fixed { .. } => desc.map(|_| desc_rev),
            DollCamera::FitBounds => None,
        };
        let key = (setup, scale.to_bits(), dress, driver, target);
        if self.key.as_ref() == Some(&key) {
            if let Some(r) = self.renderer.as_mut() {
                // Item SCALE1: the clone's `m_scale` its own `ScaleHook` wrote on this tick,
                // when it differs from the scale its parts are composed at.
                let mut rescale: Option<f32> = None;
                // Item DE1: a clone with a live script or emitter changes every drawn frame
                // (`CreatureMode::Render` ticks it).
                if let Some(fx) = self.fx.as_mut().filter(|fx| fx.is_live()) {
                    fx.update(
                        dats,
                        &self.device,
                        &self.queue,
                        r,
                        self.now,
                        doll_frame(),
                        &self.frames,
                    );
                    // Item CLONE1: a translucency hook of the clone's own scripts writes
                    // its record on the tick; the changed parts go to the device.
                    if let Some(terms) = fx.model_part_terms(self.part_count) {
                        push_clone_terms(
                            r,
                            &self.device,
                            &self.queue,
                            &terms,
                            &mut self.drawn_terms,
                        );
                    }
                    // Item CLONE2: a luminosity / diffuse hook of the clone's own scripts
                    // writes its part-light state on the same tick.
                    forward_clone_lighting(fx, self.part_count, &mut self.hook_lit, light);
                    update_viewport_degrades(r, &self.queue, self.eye);
                    // Item SCALE1: a `ScaleHook` of the clone's own scripts (`SetScaleStatic`,
                    // `physics/animation.md` §3.4.4 type 0) — `UpdateParts` at it, below.
                    rescale = fx.model_scale().filter(|s| *s != self.dressed_scale);
                }
                if rescale.is_none() {
                    let want = light.materials();
                    if self.drawn_lights != want {
                        apply_part_lights(r, &self.queue, &want, &self.drawn_lights);
                        self.drawn_lights = want;
                    }
                    if self.drawn_fog != self.fog {
                        r.set_fog(
                            &self.queue,
                            &ac_render::fog::FogFrame {
                                state: self.fog,
                                eye: self.lens.0.to_array(),
                            },
                        );
                        self.drawn_fog = self.fog;
                    }
                    return Ok(());
                }
            }
        }
        // `ui/widgets.md` §4.7.2: both drivers make the avatar with
        // `makeObject(const CPhysicsObj*)` — the Setup's default script played twice, and the
        // clone an examination object. Nothing comes from the source's children or effects.
        let fx_for = match cam {
            DollCamera::Fixed { .. } => (setup, None),
            DollCamera::FitBounds => (setup, desc.cloned()),
        };
        // Item SCALE1 — the clone's `m_scale` the parts compose at: the source's copy
        // (`MorphToExistingObject`, §4.7.2 step 2), or — the clone kept — what its own
        // `ScaleHook` last wrote (`SetScaleStatic`, `physics/animation.md` §3.4.4 type 0).
        let kept = self.fx_for.as_ref() == Some(&fx_for);
        let mut at = self
            .fx
            .as_ref()
            .filter(|_| kept)
            .and_then(|f| f.model_scale())
            .unwrap_or(scale);
        // At most two passes. A NEW clone's default script fires its hooks on its first
        // `update_position` tick, inside the build — a `ScaleHook` there is `SetScaleStatic`
        // before the clone's first draw, so its parts are composed again at it (the clone and
        // its record kept; the renderer re-made — this client's `UpdateParts` for a viewport).
        // The second pass runs no tick (the same `Timer::cur_time`), so its scale stands.
        for _ in 0..2 {
            self.build(
                dats,
                setup,
                at,
                scale,
                desc,
                how,
                src_floor,
                light,
                (w, h),
                cam,
                target,
                &fx_for,
            )?;
            match self.fx.as_ref().and_then(|f| f.model_scale()) {
                Some(s) if s != at => at = s,
                _ => break,
            }
        }
        self.key = Some(key);
        Ok(())
    }

    /// The clone made (or re-dressed) and drawn into a new renderer at `scale` — its
    /// `m_scale` — with `src_scale` the source's (`MorphToExistingObject`'s copy, for a NEW
    /// clone's record). [`Doll::prepare`]'s build half; it keeps the clone's effects when
    /// `fx_for` is the one they were made for.
    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        dats: &mut Dats,
        setup: u32,
        scale: f32,
        src_scale: f32,
        desc: Option<&objects::ObjDesc>,
        how: DollPose,
        src_floor: f32,
        light: &mut ObjLight,
        (w, h): (u32, u32),
        cam: DollCamera,
        target: DollTarget,
        fx_for: &(u32, Option<objects::ObjDesc>),
    ) -> Result<(), String> {
        let DressedDoll {
            scene,
            box_parts,
            frames,
        } = dress_doll(dats, setup, scale, desc, how)?;
        self.part_count = frames.len();
        let mut renderer = match target {
            // The in-frame draw lands on the panel's composited pixels with the device's own
            // blend, exactly as the world's objects land on the frame.
            DollTarget::Frame(format) => {
                StaticsRenderer::new_with(&self.device, &self.queue, format, &scene, self.prefs)
            }
            DollTarget::Capture => StaticsRenderer::new_viewport(
                &self.device,
                &self.queue,
                HEADLESS_FORMAT,
                &scene,
                self.prefs,
            ),
        };
        // §3.16.3's camera is COMPUTED (at `Init`, from the element's runtime rect then) and
        // the paperdoll's is authored; both then look along the frame's default axis with no
        // rotation at all (`SetCameraDirection` is handed the zero vector).
        // The far plane is not specced for either driver. The paperdoll keeps
        // the 50 m it has always used; the examine avatar gets more room
        // because its distance scales with the subject and a large creature
        // can stand much further back than a player ever does.
        self.lens = match cam {
            DollCamera::Fixed { eye } => (Vec3::from_array(eye), CREATURE_FOV_RAD, 50.0),
            DollCamera::FitBounds => {
                let (eye, fov, framing) = fit_bounds_camera(dats, &box_parts, w, h);
                self.framing = framing;
                (eye, fov, 200.0)
            }
        };
        self.aimed = None;
        renderer.set_fog(
            &self.queue,
            &ac_render::fog::FogFrame {
                state: self.fog,
                eye: self.lens.0.to_array(),
            },
        );
        self.drawn_fog = self.fog;
        self.frames = frames;
        self.eye = self.camera().frame();
        let mut fx = match self.fx.take() {
            Some(mut fx) if self.fx_for.as_ref() == Some(fx_for) => {
                fx.rebind(dats, &self.device, &self.queue, &mut renderer, doll_frame());
                fx
            }
            _ => {
                let mut fx = ViewEffects::new(
                    dats,
                    setup,
                    ModelMade::Copy,
                    self.made_at.take().unwrap_or(self.now),
                );
                // Item CLONE1 (U81): `makeObject(src)` morphs the copy it has just made —
                // `render/camera.md` §3.7.1 item 2 (e): both words from the source's
                // FLOOR, then `!= 0.0 → max → push`. Item SCALE1: and the source's scale
                // (`ui/widgets.md` §4.7.2 step 2) — a `ScaleHook`'s ramp on the copy starts
                // from it.
                fx.morph_to_existing_object(src_floor, src_scale, self.part_count);
                // Item CLONE2: a new clone's parts are new `CPhysicsPart`s — every light
                // field at its default (`render/lighting.md` §3.6.10: 0.0 / 1.0 / 0.0, no
                // material), and nothing yet handed on by its hooks.
                *light = ObjLight::default();
                self.hook_lit.clear();
                fx
            }
        };
        self.fx_for = Some(fx_for.clone());
        fx.update(
            dats,
            &self.device,
            &self.queue,
            &mut renderer,
            self.now,
            doll_frame(),
            &self.frames,
        );
        // Item CLONE1: the new renderer's parts are at their surfaces' own terms; the
        // clone's record (the morph's push, or a kept model's current terms) goes onto them.
        self.drawn_terms = vec![(0.0, false); self.part_count];
        if let Some(terms) = fx.model_part_terms(self.part_count) {
            push_clone_terms(
                &mut renderer,
                &self.device,
                &self.queue,
                &terms,
                &mut self.drawn_terms,
            );
        }
        // Item CLONE2: the clone's hook lighting (the first tick's, or a kept model's
        // current state) into its light state, then every held material onto the new
        // renderer.
        forward_clone_lighting(&mut fx, self.part_count, &mut self.hook_lit, light);
        let want = light.materials();
        apply_part_lights(&mut renderer, &self.queue, &want, &[]);
        update_viewport_degrades(&mut renderer, &self.queue, self.eye);
        self.fx = Some(fx);
        self.drawn_lights = want;
        self.renderer = Some(renderer);
        self.dressed_scale = scale;
        Ok(())
    }

    /// Cell 0: `CreatureMode::Render`'s private `CEnvCell` — the ONE caller of
    /// `update_viewpoint(Frame&)` and its `objcell_id = 0` (`camera.md` §3.13.2/§3.13.7
    /// point 5). The doll's placement is cell 0 too, so the delta is zero and nothing here
    /// is world space.
    fn camera(&self) -> FlyCamera {
        FlyCamera {
            cell: 0,
            pos: self.lens.0,
            yaw: 0.0,
            pitch: 0.0,
            speed: 0.0,
        }
    }

    /// `SetViewport(m_nVirtualX/Y/Width/Height, 1)` — the element's screen box `full`, the
    /// aspect recomputed from it (§4.7) — drawn through `part`, the piece of that box inside
    /// the target. [DERIVED — platform] a wgpu viewport cannot leave its target, so a box
    /// that runs past the edge is drawn through the inside part with the projection re-mapped
    /// onto it: every pixel lands where the whole box would put it (map DV1). Written only
    /// when either changes.
    pub fn aim(&mut self, full: DollRect, part: DollRect) {
        if self.aimed == Some((full, part)) {
            return;
        }
        let Some(r) = self.renderer.as_ref() else {
            return;
        };
        let (_, fov_rad, zfar) = self.lens;
        let cam = self.camera();
        let vp = box_view_proj(full, part, fov_rad, zfar, &cam);
        r.set_view_proj(&self.queue, vp, &viewport_light(), cam.cell);
        // `pipeline.md` §3.7.1: `CreatureMode::Render` forces the −1.4 bias on
        // all sixteen samplers for the character preview when the filtering
        // preference is below Sharp (Bilinear or Trilinear), restoring the
        // registry value afterwards — this renderer draws nothing else. `ui/widgets.md` §4.7
        // (A·R70): that is SHARP MODE, set by `UseSharpMode`, whose callers are the paperdoll,
        // the barber and the creator; the examine avatar calls neither it nor `UseSmartboxFOV`
        // and draws with the default bias (item DV1).
        let sharp = self
            .key
            .as_ref()
            .is_some_and(|k| matches!(k.3.cam, DollCamera::Fixed { .. }));
        if sharp && (self.prefs.filtering as u32) < 2 {
            r.set_lod_bias(&self.queue, ac_render::sampling::SHARP_LOD_BIAS);
        }
        self.aimed = Some((full, part));
    }

    /// `CreatureMode::Render`'s draw, into a pass the caller opened on the frame with a
    /// depth-only clear and the device viewport at the element's box (§4.7) — the scene's
    /// objects, then its deferred alpha (`render/pipeline.md` §3.6).
    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(r) = self.renderer.as_ref() {
            // Item MM6: the last frame's per-draw words go; this frame's are made below. Item
            // UIFRAME1: into the chunks the renderer already holds (`widgets.md` §4.7.3).
            r.end_frame_reusing();
            r.record(pass);
            r.flush_alpha(pass);
        }
    }

    /// A capture's picture of the clone (`w × h` RGBA8, rows top-down): the scene over a
    /// transparent clear, read back straight-alpha for the CPU composite. Off the frame —
    /// the `--hud-shot` capture's own readback.
    pub fn capture(&mut self, (w, h): (u32, u32)) -> Result<Vec<u8>, String> {
        let full = (0, 0, w as i32, h as i32);
        self.aim(full, full);
        let r = self.renderer.as_ref().ok_or("doll: no clone")?;
        capture_viewport(&self.device, &self.queue, r, w, h)
            .map_err(|e| format!("doll capture: {e}"))
    }

    /// [`Doll::prepare`] for a capture, then [`Doll::capture`].
    #[allow(clippy::too_many_arguments)]
    pub fn ensure(
        &mut self,
        dats: &mut Dats,
        setup: u32,
        scale: f32,
        desc: Option<&objects::ObjDesc>,
        desc_rev: u64,
        src_floor: f32,
        light: &mut ObjLight,
        size: (u32, u32),
        driver: DollDriver,
    ) -> Result<Vec<u8>, String> {
        self.prepare(
            dats,
            setup,
            scale,
            desc,
            desc_rev,
            src_floor,
            light,
            size,
            driver,
            DollTarget::Capture,
        )?;
        self.capture(size)
    }
}

/// `SetViewport(m_nVirtualX/Y/Width/Height, 1)`'s projection for a scene camera (§4.7): the
/// aspect from the element's whole screen box `full`, drawn through `part`, the piece of it
/// inside the target, with NDC re-mapped so every pixel lands where the whole box would put it
/// (the identity when the part is the box). The paperdoll's, the examine avatar's and the
/// creator view's one projection ([`Doll::aim`], [`crate::play::cgview::CgView::aim`]).
pub fn box_view_proj(
    full: DollRect,
    part: DollRect,
    fov_rad: f32,
    zfar: f32,
    cam: &FlyCamera,
) -> glam::Mat4 {
    let (fw, fh) = (full.2.max(1) as f32, full.3.max(1) as f32);
    let (pw, ph) = (part.2.max(1) as f32, part.3.max(1) as f32);
    let (dx, dy) = ((full.0 - part.0) as f32, (full.1 - part.1) as f32);
    // NDC of the whole box → NDC of the drawn part: x' = x·fw/pw + (2dx + fw)/pw − 1,
    // y' = y·fh/ph + 1 − (2dy + fh)/ph.
    let remap = glam::Mat4::from_cols(
        glam::Vec4::new(fw / pw, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, fh / ph, 0.0, 0.0),
        glam::Vec4::new(0.0, 0.0, 1.0, 0.0),
        glam::Vec4::new(
            (2.0 * dx + fw) / pw - 1.0,
            1.0 - (2.0 * dy + fh) / ph,
            0.0,
            1.0,
        ),
    );
    remap * convert::view_to_clip(fov_rad, fw / fh, zfar) * convert::view_from_world(&cam.frame())
}

/// A `UIViewportObject`'s scene as the frame's composite draws it (`ui/widgets.md` §4.7,
/// §3.1.5 `RenderObjects`; items DV1 / DV2): the paperdoll's and the examine avatar's
/// [`Doll`], and the creator's [`crate::play::cgview::CgView`].
pub trait ViewportScene {
    /// A scene made for the frame's target — §4.7: no object → no render and no clear.
    fn on_frame(&self) -> bool;
    /// `CreatureMode::Render`'s draw into the hole's pass (depth-only clear, the device
    /// viewport at the element's box).
    fn record(&self, pass: &mut wgpu::RenderPass<'_>);
}

impl ViewportScene for Doll {
    fn on_frame(&self) -> bool {
        self.key
            .as_ref()
            .is_some_and(|k| matches!(k.4, DollTarget::Frame(_)))
    }
    fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        Doll::record(self, pass)
    }
}

/// One part as `CPhysicsObj::GetBoundingBox` sees it (`world/objects.md` §3.9):
/// the GfxObj it draws, its `gfxobj_scale`, and the frame it is posed at.
#[derive(Debug, Clone, Copy)]
pub struct BoxPart {
    pub gfx: DataId,
    /// `gfxobj_scale` — the setup's per-part `default_scale` multiplied by the
    /// part array's own scale. It scales the GEOMETRY; the part array's scale
    /// also scales the placement origins, which is a different application of
    /// the same number (§3.9).
    pub scale: [f32; 3],
    /// The part's `pos.frame` at the MEASUREMENT pose — placement key 0x65 with
    /// retail's fallback to 0 (§3.9.1), with the §3.16.3 step-6 heading already
    /// combined in.
    pub world: ac_dat::setup::Frame,
}

/// `CPhysicsObj::GetBoundingBox` (`world/objects.md` §3.9) — the box
/// `types/appraisal.md` §3.16.3 step 7 frames the examine avatar from.
///
/// ```text
/// out = the ZERO box                                  (the caller's seed)
/// for each part:
///     b = part.gfxobj.gfx_bound_box                   (over EVERY vertex)
///     b.min *= gfxobj_scale ; b.max *= gfxobj_scale   (component-wise)
///     b = ConvertToGlobal(b, part.pos.frame)          (7 corners, re-fit AABB)
///     out = union(out, b)
/// ```
///
/// Four things here are load-bearing and this client got all four wrong before
/// A57, because it measured its own drawn triangles instead:
///
/// 1. **`gfx_bound_box` is over every vertex in the record**, drawn or not
///    ([`ac_dat::GfxObj::bound_box`]) — 279 of 15,318 retail meshes differ from
///    their drawn-vertex box, by a median 1.008x and a max **106x**;
/// 2. **it is an AABB of rotated AABBs, not a hull.** Each part's box is scaled,
///    transformed as a BOX and re-fitted before it is unioned in, and
///    box-then-transform inflates under rotation. For the humanoid family that
///    is the whole difference from a hull: median 1.056x, p90 1.171x on `dist`;
/// 3. **the seed is ZERO, not ±infinity**, so the result always contains the
///    object's own origin. `BuildBoundingBox` is a pure union and nothing on the
///    path calls `InitForAdjustment`;
/// 4. the parts are posed at placement key **0x65** here and at key **0** when
///    they are drawn (§3.9.1) — see [`BoxPart::world`].
///
/// It has exactly one caller image-wide, so this is not a general "how big is
/// it" helper: §3.9.2 tabulates the three other size questions retail asks and
/// they read three unrelated DAT spheres.
pub fn object_bounding_box(dats: &mut Dats, parts: &[BoxPart]) -> Option<(Vec3, Vec3)> {
    // Law 4: the caller hands in a box filled from the zero vector, so an object
    // with no parts yields the degenerate zero box rather than an inverted one.
    let (mut lo, mut hi) = (Vec3::ZERO, Vec3::ZERO);
    for p in parts {
        let Ok(Some(e)) = dats.portal().lookup(p.gfx) else {
            continue;
        };
        let Ok(bytes) = dats.portal().read(&e) else {
            continue;
        };
        let Ok(g) = ac_dat::GfxObj::parse(&bytes) else {
            continue;
        };
        // Law 1, then the component-wise scale.
        let (bl, bh) = g.bound_box();
        let s = Vec3::from_array(p.scale);
        let (bl, bh) = (Vec3::from_array(bl) * s, Vec3::from_array(bh) * s);
        // Laws 2 and 3.
        let (cl, ch) = convert_to_global(bl, bh, &p.world);
        lo = lo.min(cl);
        hi = hi.max(ch);
    }
    Some((lo, hi))
}

/// `BBox::ConvertToGlobal` — transform a box by a frame and re-fit an AABB
/// around the result (`world/objects.md` §3.9 law 3).
///
/// **It transforms SEVEN of the eight corners.** It seeds from
/// `(min.x, min.y, min.z)` and adjusts on `(+,+,-)`, `(+,-,+)`, `(-,+,+)`,
/// `(-,+,-)`, `(+,-,-)` and `(-,-,+)`; **`(max, max, max)` is never
/// transformed.** Under an axis-aligned transform the remaining seven still span
/// every axis and the omission is invisible; under a general rotation it can
/// make the box smaller than the true fit. **This is a retail defect and
/// reproducing it is the parity requirement** — a client that "corrects" it to
/// eight corners will not match, which is why the seven are written out rather
/// than generated from a 0..8 bit loop.
pub fn convert_to_global(lo: Vec3, hi: Vec3, frame: &ac_dat::setup::Frame) -> (Vec3, Vec3) {
    let q = Quat::from_xyzw(frame.quat[1], frame.quat[2], frame.quat[3], frame.quat[0]);
    let o = Vec3::from_array(frame.origin);
    let at = |c: Vec3| o + q * c;
    let seed = at(Vec3::new(lo.x, lo.y, lo.z));
    let (mut l, mut h) = (seed, seed);
    for c in [
        Vec3::new(hi.x, hi.y, lo.z),
        Vec3::new(hi.x, lo.y, hi.z),
        Vec3::new(lo.x, hi.y, hi.z),
        Vec3::new(lo.x, hi.y, lo.z),
        Vec3::new(hi.x, lo.y, lo.z),
        Vec3::new(lo.x, lo.y, hi.z),
    ] {
        let p = at(c);
        l = l.min(p);
        h = h.max(p);
    }
    (l, h)
}

/// `types/appraisal.md` §3.16.3 step 9 — the examine avatar's camera, computed
/// from the clone's bounding box and the element's RUNTIME rect:
///
/// ```text
/// fit  = (dz / dx >= H / W) ? dz : dx * (H / W)
/// dist = fit * 1.2071068 + dy * 0.5
/// pos  = bbox.GetCenter();  pos.y -= dist
/// ```
///
/// `fit` is the usual aspect test — use the object's height, unless the object
/// is relatively wider than the viewport, in which case use the height a
/// width-filling object would have — and `1.2071068` is the distance at which
/// that height exactly fills a 45° vertical FOV. The `+ dy·0.5` measures from
/// the box's NEAR face rather than its centre, so the figure sits slightly
/// inside the frame instead of touching top and bottom.
///
/// The direction argument is the zero vector and `SetCameraDirection` resets to
/// identity before rotating by it, so there is **no rotation at all** — the
/// camera looks straight down the frame's default axis, which is this client's
/// yaw 0 / pitch 0.
pub fn fit_bounds_camera(
    dats: &mut Dats,
    parts: &[BoxPart],
    w: u32,
    h: u32,
) -> (Vec3, f32, Option<Framing>) {
    let Some((min, max)) = object_bounding_box(dats, parts) else {
        return (Vec3::ZERO, EXAMINE_FOV_RAD, None);
    };
    let (eye, fov) = examine_camera(min, max, w, h);
    (eye, fov, Some(examine_framing(min, max, w, h)))
}

/// §3.16.3 step 9's arithmetic alone, over a box and a rect — split out from
/// [`fit_bounds_camera`] so the four lines that must match the spec can be
/// tested without a GPU or a DAT.
pub fn examine_camera(min: Vec3, max: Vec3, w: u32, h: u32) -> (Vec3, f32) {
    let c = (min + max) * 0.5;
    let dist = examine_framing(min, max, w, h).dist;
    (Vec3::new(c.x, c.y - dist, c.z), EXAMINE_FOV_RAD)
}

/// Step 9's four lines, and the ONE place they are written. [`examine_camera`]
/// turns the answer into an eye position and the gate prints the inputs; a
/// second copy of the arithmetic for the gate to read would be a second source
/// of truth for the thing the gate exists to check.
pub fn examine_framing(min: Vec3, max: Vec3, w: u32, h: u32) -> Framing {
    let d = max - min;
    let hw = h.max(1) as f32 / w.max(1) as f32;
    // A degenerate width would make the ratio test meaningless; the height
    // branch is the one that still frames something.
    let width_branch = d.x > f32::EPSILON && d.z / d.x < hw;
    let fit = if width_branch { d.x * hw } else { d.z };
    let dist = fit * EXAMINE_FIT_K + d.y * 0.5;
    Framing {
        rect: (w, h),
        d: d.to_array(),
        width_branch,
        fit,
        dist,
        px_per_unit: EXAMINE_FIT_K * h as f32 / dist.max(f32::EPSILON),
    }
}

/// What [`dress_doll`] built: the draw lists, the §3.9 box operands, and the
/// per-part frames the scene was drawn at (the pose, heading included).
pub struct DressedDoll {
    pub scene: StaticsScene,
    pub box_parts: Vec<BoxPart>,
    pub frames: Vec<ac_dat::setup::Frame>,
}

/// §4.7 `RedressCreature` / §3.16.3's `Init`: the base setup instantiated at
/// the origin with heading 191.3679°, posed as `how` says (`ui/panels.md`
/// §6.3.1 — the paperdoll's frozen animation frame, or the examine avatar's
/// placement key 0), then the visual desc applied to the clone — parts, then
/// textures, then palettes (clothing.md §3.7) — through the appearance layer,
/// so worn items appear because the desc already contains them.
pub fn dress_doll(
    dats: &mut Dats,
    setup: u32,
    scale: f32,
    desc: Option<&objects::ObjDesc>,
    how: DollPose,
) -> Result<DressedDoll, String> {
    let world = doll_frame();
    let kind = if divine_type(DataId::new(setup)) == DB_TYPE_SETUP {
        StaticKind::Setup
    } else {
        StaticKind::GfxObj
    };
    let placement = StaticPlacement {
        did: DataId::new(setup),
        kind,
        // The creature preview's private cell (`camera.md` §3.13.7 point 5).
        cell: 0,
        frame: world,
    };
    let mut inst = {
        let d = dats.parts_mut();
        d.mesh_cache.instantiate(d.portal, &placement)
    }
    .map_err(|e| format!("doll model 0x{setup:08X}: {e}"))?;
    // `ui/panels.md` §6.3.1 points 1, 3 and 4: the paperdoll's clone gets
    // `set_sequence_animation(…, low_frame 1, framerate 0)` after the heading
    // and before `AddObject`, so `get_curr_animframe` answers from the
    // animation and `AddObject`'s key 0 is never read. The instance above is
    // posed at key 0 — the placement frame the object carried — which is the
    // seed §3.10's `min(parts)` loop leaves any part past the record's count at.
    // The frame is `get_starting_frame` = `low_frame`, and at framerate 0 it is
    // the frame for good: the doll is posed once and never re-posed.
    if let DollPose::Frozen { uiasset } = how {
        let anim = uiasset_animation(dats, uiasset)?;
        let seq = paperdoll_sequence(&anim)
            .ok_or_else(|| format!("doll animation {:#010x} has no frames", anim.did.raw()))?;
        let mut frames: Vec<ac_dat::setup::Frame> = inst.parts.iter().map(|p| p.frame).collect();
        let posed =
            ac_world::animpose::pose(&world, &anim, seq.frame_number(), [1.0; 3], &mut frames);
        if posed == ac_world::animpose::Posed::Kept {
            return Err(format!(
                "doll animation {:#010x} has no frame {}",
                anim.did.raw(),
                seq.frame_number()
            ));
        }
        for (p, f) in inst.parts.iter_mut().zip(frames) {
            p.frame = f;
        }
    }
    // `world/objects.md` §3.9.1: the box is measured at placement key 0x65 and
    // the figure is DRAWN at key 0. The two poses differ on 2,295 of the 5,935
    // retail setups, so this is a second assembly rather than the same one read
    // twice — and it is the frames alone that come from it. The GfxObj and the
    // scale come from the dressed instance below, because §3.16.3 step 5's clone
    // inherits the world object's already-worn parts.
    let measure_frames: Vec<ac_dat::setup::Frame> = {
        let d = dats.parts_mut();
        d.mesh_cache
            .instantiate_at(d.portal, &placement, ac_world::assembly::PLACEMENT_MEASURE)
    }
    .map(|m| m.parts.iter().map(|p| p.frame).collect())
    .unwrap_or_default();
    if scale != 1.0 {
        for p in &mut inst.parts {
            p.scale = [p.scale[0] * scale, p.scale[1] * scale, p.scale[2] * scale];
        }
    }
    // §3.7 through `scene::dress_instance` — the ONE dressing path in this
    // client (B.10). It used to be written out here and the world body had no
    // dressing at all; a second copy is how the doll and the body came to
    // disagree about what a character is wearing.
    let apps = match desc {
        Some(d) => dress_instance(dats, &mut inst, &obj_desc_from_wire(d))
            .map_err(|e| format!("doll {e}"))?,
        None => Vec::new(),
    };
    // §3.9's operands, taken AFTER the dressing above: the clone inherits the
    // world object's worn parts, so a swapped part's box is the swapped GfxObj's.
    let box_parts: Vec<BoxPart> = inst
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| BoxPart {
            gfx: p.gfx,
            scale: p.scale,
            world: measure_frames.get(i).copied().unwrap_or(p.frame),
        })
        .collect();
    let frames: Vec<ac_dat::setup::Frame> = inst.parts.iter().map(|p| p.frame).collect();
    let level = dats.surface_level();
    let scene = build_dressed_scene(&inst, &apps, &SceneParams::default(), |did, app| {
        load_material_routed(
            &mut {
                // Item HH12a: two DAT handles at once — `parts_mut` is the one
                // way to hold them (HH12b's list).
                let d = dats.parts_mut();
                PortalPool {
                    portal: d.portal,
                    highres: d.highres,
                }
            },
            level,
            did,
            SurfaceOverride {
                texture_swaps: Some(&app.texture_swaps),
                palette: app
                    .shift_palette
                    .as_ref()
                    .map(|p| (p.0, p.1.as_slice(), p.2)),
            },
        )
    })
    .map_err(|e| format!("doll material: {e}"))?;
    Ok(DressedDoll {
        scene,
        box_parts,
        frames,
    })
}

/// **`RenderUI::RenderObjects` with its viewport objects** (`ui/widgets.md` §3.1.5, §4.7; item
/// DV1): this frame's UI composite into `view`, in walk order, and at each hole
/// `UIViewportObject::Render`: the device viewport at the element's box, a DEPTH-only clear
/// (flag 4: the colour argument is dead), the scene drawn over the panel's own
/// already-composited pixels, then the saved viewport back. A hole with no clone draws nothing
/// and clears nothing. `first` is the pass's colour load.
///
/// **Item UIFRAME1 — ONE pass** (`widgets.md` §4.7.3: the composite is not split into extra
/// passes around the hole). With a hole to draw, the pass carries the depth target (cleared
/// at its start) and the quads draw through the depth-compatible pipeline, which neither tests
/// nor writes depth. [DERIVED — platform: wgpu has no `Clear` inside a pass; a later hole's
/// depth-only clear is a quad over its viewport writing the clear depth, so the depth the
/// scene tests is cleared under the hole as `Clear(4)` leaves it. Nothing outside a hole reads
/// depth.]
pub fn record_ui_frame<'d>(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    ui: &crate::play::uiquads::UiQuads,
    target: (u32, u32),
    first: wgpu::LoadOp<wgpu::Color>,
    doll_for: &dyn Fn(u32) -> Option<&'d dyn ViewportScene>,
) {
    use crate::play::uiquads::UiSegment;
    let segments = ui.segments();
    // Each hole that draws: its scene and the part of its box inside the target.
    let drawn = |element: u32, rect: ac_ui::draw::Rect| {
        let doll = doll_for(element).filter(|d| d.on_frame())?;
        let part = hole_part((rect.x, rect.y, rect.w, rect.h), target)?;
        Some((doll, part))
    };
    let any_hole = segments.iter().any(|seg| match seg {
        UiSegment::Hole { element, rect } => drawn(*element, *rect).is_some(),
        UiSegment::Quads(_) => false,
    });
    let mut pass = ui_pass(encoder, view, any_hole.then_some(depth), first);
    let mut cleared = true;
    for seg in segments {
        match seg {
            UiSegment::Quads(range) => ui.draw_range_in(&mut pass, range, any_hole),
            UiSegment::Hole { element, rect } => {
                // Only a clone made for the frame's target (a capture's is offscreen).
                let Some((doll, part)) = drawn(element, rect) else {
                    continue;
                };
                pass.set_viewport(
                    part.0 as f32,
                    part.1 as f32,
                    part.2 as f32,
                    part.3 as f32,
                    0.0,
                    1.0,
                );
                if !cleared {
                    ui.clear_depth(&mut pass);
                }
                doll.record(&mut pass);
                cleared = false;
                // `RestoreMatrices` / the saved viewport: the whole target again — and the
                // whole-target scissor, which the scene's record arms may have narrowed.
                pass.set_viewport(0.0, 0.0, target.0 as f32, target.1 as f32, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, target.0, target.1);
            }
        }
    }
}

/// The composite's one pass on the frame's target; with `depth`, the depth target cleared at
/// its start (the first hole's depth-only clear).
fn ui_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    depth: Option<&wgpu::TextureView>,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(if depth.is_some() {
            "ui-viewport"
        } else {
            "hud"
        }),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: depth.map(|view| wgpu::RenderPassDepthStencilAttachment {
            view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(ac_render::renderer::DEPTH_CLEAR),
                store: wgpu::StoreOp::Discard,
            }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
    })
}

/// The part of a viewport's screen box `full` inside a `target`-sized frame, `None` when
/// nothing of it is (the device viewport cannot leave its target — [`Doll::aim`]).
pub fn hole_part(full: DollRect, target: (u32, u32)) -> Option<DollRect> {
    let x0 = full.0.max(0);
    let y0 = full.1.max(0);
    let x1 = (full.0 + full.2).min(target.0 as i32);
    let y1 = (full.1 + full.3).min(target.1 as i32);
    (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
}

impl App {
    /// The paperdoll's Viewport is drawn while the inventory view shows it (§4.7).
    pub fn doll_shown(&self) -> bool {
        self.ui.shown_tab_id() == Some(crate::play::hud::TAB_INVENTORY)
    }

    /// The examination window's Viewport (§3.16.3) — the SECOND driver of the same widget —
    /// is drawn while that window shows (a creature or character body; see
    /// [`App::prepare_examine_avatar`]).
    pub fn examine_avatar_shown(&self) -> bool {
        self.ui
            .window(panels::examination::WINDOW_ID)
            .is_some_and(|w| self.ui.gameplay.is_shown(w))
    }

    /// The clone a Viewport element draws (the paperdoll's, the examine avatar's).
    pub fn viewport_doll(&self, element: u32) -> Option<&dyn ViewportScene> {
        match element {
            panels::paperdoll::DOLL_VIEWPORT => self.doll.as_ref().map(|d| d as _),
            panels::examination::CREATURE_VIEWPORT => self.avatar.as_ref().map(|d| d as _),
            // Item BARBER1 — the barber's `gmCG3DView` (`ui/barber.md` §3).
            crate::play::barber::VIEWPORT if self.barber_shown() => Some(&self.barber.view as _),
            _ => None,
        }
    }

    /// This frame's live Viewport holes (item DV1): each shown Viewport's clone made or
    /// kept, ticked, and aimed at its element's screen box for the in-frame draw
    /// ([`record_ui_frame`]). Answers the elements whose scene the frame draws.
    pub fn prepare_viewport_holes(&mut self) -> Vec<u32> {
        let Some((format, target)) = self.gfx.as_ref().map(|g| {
            (
                crate::play::app::Overlay::target_format(g.config.format),
                (g.config.width, g.config.height),
            )
        }) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for element in [
            panels::paperdoll::DOLL_VIEWPORT,
            panels::examination::CREATURE_VIEWPORT,
        ] {
            // Item LK1 — `widgets.md` §4.7.2: the scene ticks once per DRAWN frame of the
            // viewport, never while it is hidden — the Viewport element's own shown bit (the
            // inventory tab's Slots view hides the paperdoll's while the tab stays up).
            let viewport_shown = self
                .ui
                .gameplay
                .get_element(element)
                .is_some_and(|i| self.ui.gameplay.is_shown(i));
            if !viewport_shown {
                continue;
            }
            let ready = if element == panels::paperdoll::DOLL_VIEWPORT {
                self.doll_shown() && self.prepare_doll(DollTarget::Frame(format)).is_some()
            } else {
                self.examine_avatar_shown()
                    && self
                        .prepare_examine_avatar(DollTarget::Frame(format))
                        .is_some()
            };
            if !ready {
                continue;
            }
            // Item UT1 — the model's sound hooks of this tick, under the scene-camera listener.
            self.play_viewport_sounds(element);
            self.sync_viewport_texture_velocity(element);
            let Some(i) = self.ui.gameplay.get_element(element) else {
                continue;
            };
            let r = self.ui.gameplay.abs_rect(i);
            let full = (r.x, r.y, r.w.max(1), r.h.max(1));
            let Some(part) = hole_part(full, target) else {
                continue;
            };
            let doll = if element == panels::paperdoll::DOLL_VIEWPORT {
                self.doll.as_mut()
            } else {
                self.avatar.as_mut()
            };
            if let Some(d) = doll {
                d.aim(full, part);
                out.push(element);
            }
        }
        // Item BARBER1 — the barber's preview (`ui/barber.md` §3), while the panel shows.
        if self.barber_shown() && self.barber_prepare_view(format, target) {
            out.push(crate::play::barber::VIEWPORT);
        }
        // Item PP3 — the portal Viewport `0x10000436` while portal space shows it: its object
        // is a `UIViewportObject`, which makes no `UISurface` (`ui/panels.md` §5.3.11's child
        // table), so it is a hole in the walk order and never a surface quad. Its scene, the
        // tunnel, is drawn by the world pass at the element's rect ([`App::prepare_tunnel`]),
        // so the hole itself draws nothing here.
        if self
            .ui
            .portal_viewport
            .is_some_and(|i| self.ui.gameplay.is_shown(i))
        {
            out.push(crate::portalspace::PORTAL_SPACE_VIEWPORT);
        }
        out
    }

    /// The doll pixels for the paperdoll viewport's rect, for a capture (`--hud-shot`'s own
    /// readback, off the frame — item DV1). `None` when there is no doll.
    pub fn render_doll(&mut self) -> Option<Vec<u8>> {
        let size = self.prepare_doll(DollTarget::Capture)?;
        match self.doll.as_mut()?.capture(size) {
            Ok(px) => Some(px),
            Err(e) => {
                println!("doll: {e}");
                None
            }
        }
    }

    /// The paperdoll's clone made (or kept) and ticked for this frame's draw into `target`:
    /// the player's own body (setup + scale) dressed in its create's ObjDesc. Answers the
    /// viewport's size; `None` when there is no device, no player model yet, or the build
    /// failed — then nothing is drawn and the panel's own pixels show, exactly retail's
    /// no-doll case (§4.7: no object 0 → no clear, no render).
    /// **Item TEXV1** — a viewport clone's hook 23 / 24 into the one registry
    /// (`physics/animation.md` §3.4.5: the registry is process-wide, so a clone's GfxObj
    /// scrolls wherever it is drawn), and this frame's totals to the clone's renderer
    /// before its draw (`render/sky.md` §3.6.2).
    fn sync_viewport_texture_velocity(&mut self, element: u32) {
        let doll = if element == panels::paperdoll::DOLL_VIEWPORT {
            self.doll.as_mut()
        } else {
            self.avatar.as_mut()
        };
        let Some(doll) = doll else {
            return;
        };
        for (g, u, v) in doll.take_tex_velocities() {
            self.atmos.gfx_velocities.add(g, u, v);
        }
        doll.set_uv_deltas(&self.atmos.uv_deltas());
    }

    pub fn prepare_doll(&mut self, target: DollTarget) -> Option<(u32, u32)> {
        let (w, h) = {
            let i = self
                .ui
                .gameplay
                .get_element(panels::paperdoll::DOLL_VIEWPORT)?;
            let r = self.ui.gameplay.elements[i].rect;
            (r.w.max(1) as u32, r.h.max(1) as u32)
        };
        let me = self.session.player_id()?.0;
        // §6.3.1 point 2: `UpdateForRace` is driven by `InqInt(0xBC
        // HeritageGroup)` off the player's own qualities (the login blob).
        let heritage = self
            .session
            .player_properties()
            .and_then(|p| {
                p.ints
                    .get(&crate::panels::prop_ints::HERITAGE_GROUP)
                    .copied()
            })
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        let race = update_for_race(heritage);
        let fog = self.atmos.fog.ui_scene_state();
        let now = self.now();
        // Item INVUI1: the player's object by its id (a keyed read), its descriptor borrowed —
        // the dress is keyed on its revision, never copied per frame.
        let o = self.session.object(me)?;
        let setup = o.setup_id?;
        let scale = o.scale.unwrap_or(1.0);
        // Item CLONE1: the source's floor (`+0xB8`) — the morph reads it, never the record.
        let src_floor = self.session.owner_terms(me).translucency_original;
        let doll = self.doll.as_mut()?;
        doll.fog = fog;
        doll.now = now;
        // Item CLONE2: the doll's ONE part-light state — the selection flash's and the
        // clone's own hooks' (`render/lighting.md` §3.6.10).
        match doll.prepare(
            &mut self.dats,
            setup,
            scale,
            o.obj_desc.as_ref(),
            o.desc_rev,
            src_floor,
            &mut self.doll_light,
            (w, h),
            DollDriver {
                cam: DollCamera::Fixed { eye: race.eye },
                pose: DollPose::Frozen {
                    uiasset: race.uiasset,
                },
            },
            target,
        ) {
            Ok(()) => Some((w, h)),
            Err(e) => {
                println!("doll: {e}");
                None
            }
        }
    }

    /// `gmPaperDollUI::RecvNotice_SetSelectedItem` → `BeginPartSelectionLighting(new)`
    /// (`panels.md` §6.28.5): `GetSelectionMaskFromObject` over the player's worn
    /// layers, and the flash armed — ticking only when the doll object exists.
    pub fn begin_doll_flash(&mut self, id: u32) {
        let Some(player) = self.session.player_id().map(|p| p.0) else {
            return;
        };
        let model = self.session.inventory();
        let mask = crate::partlight::selection_mask_from_object(id, player, |m| {
            ac_inventory::place::upper_inv_obj(model, m)
        });
        let built = self
            .doll
            .as_ref()
            .filter(|d| d.key.is_some())
            .map(|d| d.part_count);
        if let Some(n) = built {
            self.doll_light.resize(n);
        }
        let now = self.now();
        self.doll_flash
            .begin(mask, now, built.map(|_| &mut self.doll_light));
    }

    /// Global message 3 for the doll: one `UpdatePartSelectionLighting` per frame.
    pub fn tick_doll_flash(&mut self) {
        let now = self.now();
        self.doll_flash.update(now, &mut self.doll_light);
    }

    /// The examination window's 3D avatar — `types/appraisal.md` §3.16.3, the
    /// Viewport `0x10000148` inside the creature/character body.
    ///
    /// `BasicCreatureExamineUI::Init` is `ExamineSubUI` vtable slot **+0** and
    /// runs on EVERY appraisal response (the 0.75 s re-assess poll included),
    /// so the figure is torn down and rebuilt each time: [`App::set_appraise_info`]
    /// calls [`Doll::reinit`] and this draw makes the new clone, its camera and its
    /// script (item AV1).
    ///
    /// The five things that make this NOT the paperdoll (§3.16.3's table):
    ///
    /// * the subject is the **examined object**, not the player;
    /// * the appearance is whatever `makeObject` copied and is **never
    ///   re-applied** — worn gear shows because the world object wears it, so
    ///   this reads the create's own ObjDesc and does not redress;
    /// * there is **no idle animation** — placement frame 0 is the pose;
    /// * the camera is computed ([`DollCamera::FitBounds`]);
    /// * it does not call `UseSharpMode`.
    ///
    /// Step 4: when the object is not in the client's object-maintenance table
    /// there is no avatar at all — the scene is left empty and §4.7's "no
    /// object → no render and no clear" takes over, which for us is `None` and
    /// the panel's own pixels showing through.
    ///
    /// This is the capture's picture (off the frame); the window draws the clone in place
    /// through [`App::prepare_examine_avatar`] (item DV1).
    pub fn render_examine_avatar(&mut self) -> Option<Vec<u8>> {
        let size = self.prepare_examine_avatar(DollTarget::Capture)?;
        match self.avatar.as_mut()?.capture(size) {
            Ok(px) => Some(px),
            Err(e) => {
                println!("examine avatar: {e}");
                None
            }
        }
    }

    /// The examine avatar's clone made (or kept) and ticked for this frame's draw into
    /// `target` (see [`App::render_examine_avatar`]). Answers the viewport's size.
    pub fn prepare_examine_avatar(&mut self, target: DollTarget) -> Option<(u32, u32)> {
        use ac_object::ExaminePanel as P;
        use panels::examination as ex;
        let view = self.examine_shown.as_ref()?;
        if !matches!(view.panel(), P::Creature | P::Character) {
            return None;
        }
        let object = view.object;
        // §3.16.3 step 8: the element's RUNTIME rect, not the authored one.
        let (w, h) = {
            let i = self.ui.gameplay.get_element(ex::CREATURE_VIEWPORT)?;
            let r = self.ui.gameplay.elements[i].rect;
            (r.w.max(1) as u32, r.h.max(1) as u32)
        };
        let fog = self.atmos.fog.ui_scene_state();
        let now = self.now();
        // Item INVUI1: the subject by its id (a keyed read), its descriptor borrowed.
        let o = self.session.object(object)?;
        let setup = o.setup_id?;
        let scale = o.scale.unwrap_or(1.0);
        // Item CLONE1: the examined object's floor (`+0xB8`), never its record.
        let src_floor = self.session.owner_terms(object).translucency_original;
        let avatar = self.avatar.as_mut()?;
        avatar.fog = fog;
        avatar.now = now;
        // `world/envcell.md` §3.13.4: `CreatureMode::Render` sets
        // `degrades_disabled` for the duration of the examine-avatar viewport,
        // and `SmartBox::SetNormalMode` restores a **saved** value afterwards.
        //
        // **That restore is why, on retail, map mode does NOT show the
        // spawn-point marker while the examine panel is open** (witnessed
        // 2026-09-10) — map mode's 1 is clobbered every frame the viewport
        // draws, because it was never written into the saved slot. Reproduced
        // literally; it is retail behaviour, not a bug to fix. `--reveal-
        // degrades` is deliberately immune to it (`ac_render::cameraset::Degrades`).
        self.cam_set.degrades.enter_viewport();
        let rendered = avatar.prepare(
            &mut self.dats,
            setup,
            scale,
            o.obj_desc.as_ref(),
            o.desc_rev,
            src_floor,
            &mut self.avatar_light,
            (w, h),
            DollDriver {
                cam: DollCamera::FitBounds,
                pose: DollPose::Placement,
            },
            target,
        );
        self.cam_set.degrades.set_normal_mode();
        match rendered {
            Ok(()) => Some((w, h)),
            Err(e) => {
                println!("examine avatar: {e}");
                None
            }
        }
    }

    /// `gmExaminationUI::RecvNotice_SelectionChanged` @0xAB3D0 — `panels.md`
    /// §6.25.2, whole. A·R25 replaced what board defect 22 shipped as an
    /// [OBSERVED] behaviour with the real handler, and the second arm is board
    /// defect 36: **an open examination window closes itself when the selection
    /// goes away.**
    ///
    /// `gmFloatyExaminationUI` — the window the classic HUD draws, and ours —
    /// inherits the handler rather than overriding it, so the docked panel and
    /// the floaty window behave identically here (§6.25.1).
    ///
    /// Two gates, then two arms:
    ///
    /// 1. the panel's own `UIElement::IsVisible()`, *the real ancestor walk to the
    ///    root*, which is what [`UiManager::is_shown`] is. A closed window ignores
    ///    the notice entirely — it does **not** pop open on a selection;
    /// 2. `m_examineNewlySelectedItem` (§6.25.3): a **re-entrancy guard, not a user
    ///    preference**. It is initialised true and cleared only around the spell
    ///    panel's own `SetSelectedObject` call, so the panel does not bounce into
    ///    examining the component row it just selected;
    /// 3. a live selection ⇒ `ClientUISystem::ExamineObject(selectedID)` — the
    ///    ordinary §3.2.1 path, so no new wire message and the outstanding-request
    ///    pairing still gates it;
    /// 4. a **cleared** selection ⇒ `SetVisible(false)` on the panel root. §6.21.5
    ///    retires a selection when the object is destroyed or leaves radar range,
    ///    and both broadcast `SelectionChanged` — so killing or walking away from
    ///    the thing you were examining closes the window.
    ///
    /// The notice reaches the panel over `framework.md` §3.18's bus, one of the six
    /// ids §6.25.1 tables. This client has no bus: the events the six ids carry are
    /// direct calls here, so what is implemented is the *handler*, not the wiring.
    pub fn examination_selection_changed(&mut self, now: Option<u32>) {
        use crate::panels::examine::{selection_changed_arm, SelChange};
        match selection_changed_arm(
            self.examine_window_open(),
            self.examine_newly_selected_item,
            now.unwrap_or(0),
        ) {
            SelChange::Nothing => {}
            SelChange::Examine(id) => self.examine_object(id),
            SelChange::Close => {
                if let Some(w) = self.ui.window(panels::examination::WINDOW_ID) {
                    self.set_window_visible(w, false);
                    self.log("the selection cleared — the examination window closes (§6.25.2)");
                }
            }
        }
    }

    /// Is the floaty examination window (§5.3.1 window 7) currently shown?
    pub fn examine_window_open(&self) -> bool {
        self.ui
            .window(panels::examination::WINDOW_ID)
            .is_some_and(|w| self.ui.gameplay.is_shown(w))
    }

    /// `ClientUISystem::OnAction`'s `SelectionExamine` arm (`ui/panels.md` §6.25.4)
    /// — the examine KEY, and the only examine trigger that can close the window.
    /// It asks about the window FIRST: element `0x100005F7` present with its own
    /// visible bit set → `SetVisible(false)` and nothing else; absent or hidden →
    /// `ExamineObject(selectedID)`, which with nothing selected enters examine
    /// target mode. No object is compared anywhere — the key closes the window
    /// whatever it shows, even with nothing selected. Both arms consume the key.
    pub fn selection_examine(&mut self) {
        use crate::panels::examine::{key_arm, KeyArm};
        let host = self.ui.gameplay.get_element(panels::examination::HOST);
        let own_bit = host.map(|i| self.ui.gameplay.elements[i].visible);
        match (key_arm(own_bit), host) {
            (KeyArm::Close, Some(w)) => {
                self.set_window_visible(w, false);
                self.log("SelectionExamine: the examination window is visible — hidden (§6.25.4)");
            }
            _ => self.examine_selected(),
        }
    }

    /// `ClientUISystem::ExamineObject(selectedID)` — the open half alone, which
    /// every trigger but the key is (§6.25.6).
    pub fn examine_selected(&mut self) {
        let selected = self.selected.as_ref().map_or(0, |(g, _)| *g);
        self.examine_object(selected);
    }

    // ---- the floaty examination window (panels.md §5.3.1 window 7) ---------------

    /// `ClientUISystem::ExamineObject(object)` @0x164A10 (`ui/panels.md` §6.25.5) —
    /// a forwarder that touches no window: non-zero → the panel's
    /// `RecvNotice_ExamineObject`, zero → `SetTargetMode(TARGET_MODE_EXAMINE)`.
    /// Every examine trigger reaches it — the key's open arm, the toolbar's
    /// magnifying glass, a right click, the item lists, the paperdoll, the
    /// target-mode completion and §6.25.2's selection handler — and none of them
    /// but the key can close the window (§6.25.6).
    pub fn examine_object(&mut self, object: u32) {
        use crate::panels::examine::{examine_object_arm, ExamineObjectArm};
        match examine_object_arm(object) {
            ExamineObjectArm::TargetMode => {
                self.set_target_mode(ac_inventory::place::TargetMode::Examine, 0);
                self.log("nothing selected — examine target mode (§6.25.4)");
            }
            ExamineObjectArm::Notice(id) => self.recv_notice_examine_object(id),
        }
    }

    /// `ClientUISystem::ExamineSpell(spell)` — the `ExamineObject` byte-twin (`framework.md`
    /// §3.17) the `UIElement_ItemList` base calls on a right press (8) on a spellbook
    /// or spell-bar row (`panels.md` §6.4.1 / §6.4.2), forwarding to
    /// `CM_Examine::SendNotice_ExamineSpell` → `gmExaminationUI::ExamineSpell`
    /// (`types/appraisal.md` §3.2.3 / §3.17; §6.25.1 notice 3): the awaited and displayed
    /// object cleared, the busy count dropped if a request was awaited, `0x00C8` with
    /// `object == 0` sent — *stop appraising* — only when one was awaited or displayed.
    /// Then (§3.17.1 steps 2–4) the spell body filled ([`App::spell_examine_fill`]), the
    /// window switched to it, and **shown unconditionally** — a spell examine opens a closed
    /// window on the press, unlike an object examine. A row's spell is never 0, so the
    /// twin's zero arm is not reached here.
    pub fn examine_spell(&mut self, spell: u32) {
        if spell == 0 {
            return;
        }
        let cancel = self.examine_req.examine_spell();
        if cancel.awaited {
            self.session.decrement_busy_count();
        }
        if cancel.send {
            let step = self.session.assess(ObjectId(0));
            let _ = self.emit(&step);
        }
        self.spell_examine_fill(spell);
        crate::panels::examine::show_spell_body(&mut self.ui.gameplay);
        if let Some(w) = self.ui.window(panels::examination::WINDOW_ID) {
            self.set_window_visible(w, true);
        }
        self.log(&format!(
            "-> ExamineSpell {}{} (the spell body, shown)",
            self.spell_name(spell),
            if cancel.send { " (0x00C8 {0})" } else { "" }
        ));
    }

    /// `gmExaminationUI::RecvNotice_ExamineObject(id)` (§6.25.5): the busy count
    /// rises only if nothing was outstanding, `awaiting = id`, a FRESH `0x00C8` —
    /// a repeat on the same object is re-sent, not swallowed — and `current` is
    /// cleared. The window keeps its pixels until the `0x00C9`, and this shows
    /// nothing: the answer does (§6.25.5's second half).
    fn recv_notice_examine_object(&mut self, id: u32) {
        let send = self.examine_req.examine(id);
        if send.raise_busy {
            self.session.increment_busy_count();
        }
        let step = self.session.assess(ObjectId(send.object));
        let _ = self.emit(&step);
        self.log(&format!("-> Examine {}", self.object_name(send.object)));
    }

    /// Item EXT2: the `0x00C8` request alone — no `awaiting`, no busy count, no window. The
    /// answer is stored in the registry as every `0x00C9` is (`types/appraisal.md` §3.11:
    /// `SetAppraiseInfo` ignores a response matching neither `awaiting` nor `current`), which
    /// is all a host reading the registry needs.
    pub fn appraise_quietly(&mut self, object: u32) {
        let step = self.session.assess(ObjectId(object));
        let _ = self.emit(&step);
        self.log(&format!(
            "-> Examine {} (quiet, EXT2)",
            self.object_name(object)
        ));
    }

    /// `gmExaminationUI::UseTime` (`types/appraisal.md` §3.2.2, item AS1): with the
    /// window visible, `next_update` passed, a combat stance and the creature or
    /// character panel active, re-send `0x00C8` for the displayed object and set
    /// `next_update = cur_time + 0.75`. The busy count and `awaiting` are not touched,
    /// so the answer refills the panel through §3.11's `current` arm.
    pub fn examine_use_time(&mut self) {
        use crate::panels::examine::{poll, PollInputs, POLL_INTERVAL};
        let now = self.now();
        let due = poll(PollInputs {
            window: self.examine_window_open(),
            now,
            next_update: self.examine_next_update,
            noncombat: self.session.combat().combat_mode() == ac_combat::CombatMode::NonCombat,
            panel: self.examine_shown.as_ref().map(ExamineView::panel),
            current: self.examine_req.current,
        });
        let Some(object) = due else {
            return;
        };
        let step = self.session.assess(ObjectId(object));
        let _ = self.emit(&step);
        self.examine_next_update = now + POLL_INTERVAL;
        self.log(&format!(
            "-> Examine {} (0.75 s poll)",
            self.object_name(object)
        ));
    }

    /// `gmExaminationUI::SetAppraiseInfo(object, profile)` (`types/appraisal.md`
    /// §3.11, `ui/panels.md` §6.25.5). It **drops the request first**: a response
    /// matching neither `awaiting` nor `current` is ignored outright. The one
    /// answering `awaiting` clears it, drops the busy count and — alone — makes
    /// the window visible; one matching only `current` refills and never shows.
    /// Then the profile chooses the panel and the title comes off
    /// `PropertyString 52` (else the object's own name).
    pub fn set_appraise_info(&mut self, object: u32, profile: &ac_object::AppraisalProfile) {
        use crate::panels::examine::AnswerArm;
        use panels::examination as ex;
        let arm = self.examine_req.answer(object);
        if arm == AnswerArm::Dropped {
            return;
        }
        if arm == AnswerArm::RefillAndShow {
            self.session.decrement_busy_count();
        }
        let known = self.object_name(object);
        // §3.13: the two predicates are about the RESOLVED LAYOUT, not the
        // profile — the value/burden builders run iff the panel has no
        // dedicated Text for them. The constructor looks each up with
        // `GetChildRecursive` on the item body (§3.13.3): only the docked
        // 0x2100001C authors them; the floaty window drawn here has neither, so
        // `Value:` / `Burden:` are the display Text's first two lines.
        let item_body = self
            .ui
            .window(ex::WINDOW_ID)
            .and_then(|w| self.ui.gameplay.find_in_subtree(w, ex::ITEM_BODY));
        let in_body =
            |id: u32| item_body.is_some_and(|b| self.ui.gameplay.find_in_subtree(b, id).is_some());
        let has_value = in_body(ex::ITEM_VALUE);
        let has_burden = in_body(ex::ITEM_BURDEN);
        // §3.16.5 line 2's two-hop title lookup — the same walk the character
        // sheet's identity line uses (`messages-inbound.md` §3.12.2), on a
        // different id. It is a closure because both hops are DAT handles the
        // panel crate does not hold.
        // §3.15.11's cooldown pair item 2: `OnCooldown(Int 280 + 0x8000)` is asked only
        // inside `Float 167`'s arm, when `Int 280` is present — and it removes an expired
        // entry, so it runs here, before the env borrows the session.
        let cooldown = match (
            profile.props.floats.get(&167),
            profile.props.ints.get(&280).copied(),
        ) {
            (Some(_), Some(id)) => {
                let now = self.now();
                self.session.on_cooldown(id, now).map(|left| (id, left))
            }
            _ => None,
        };
        let title_fn = |id: u32| self.ui.title_name(id);
        let mut env = self.appraise_env(object, &title_fn);
        env.cooldown = cooldown;
        // The carryover — §3.16.5 line 2's profession (retail's single
        // `CharExamineUI` never clears `0x10000151`) and §3.16.6's level Text and
        // nine rows (never written when the profile has no creature block): a
        // profile that does not write them leaves the PREVIOUS examination's
        // values on screen. The state lives here rather than in the view because
        // it belongs to the window, which outlives any one of them.
        let carried = self
            .examine_shown
            .as_ref()
            .map(ExamineView::carried)
            .unwrap_or_default();
        let view = ExamineView::new(
            object,
            known,
            Box::new(profile.clone()),
            &env,
            has_value,
            has_burden,
            carried,
        );
        let panel = view.panel();
        self.log(&format!(
            "<- 0x00C9 {object:#010x} {:?} success {} -> the {panel:?} panel",
            view.title(),
            profile.success
        ));
        // `gmExaminationUI::SetAppraiseInfo` (`panels.md` §6.25.10 item 4): the answered id
        // against the id the CHOSEN sub-panel last showed (`ExamineSubUI+0x04`), compared
        // before its `Init` stores the new one. Only the item sub-panel acts on it.
        let new_item_object =
            panel == ac_object::ExaminePanel::Item && self.examine_item_last != Some(object);
        if panel == ac_object::ExaminePanel::Item {
            self.examine_item_last = Some(object);
        }
        // §3.16.3: `SetAppraiseInfo`'s slot +0 `Init` — the creature sub-UIs' body deletes
        // the clone and makes a new one on EVERY answer; the item and spell sub-UIs' `Init`
        // is a stub (item AV1).
        if matches!(
            panel,
            ac_object::ExaminePanel::Creature | ac_object::ExaminePanel::Character
        ) {
            let now = self.now();
            if let Some(a) = self.avatar.as_mut() {
                a.reinit(now);
            }
        }
        self.examine_shown = Some(view);
        self.examine_write();
        self.show_examine_body(panel);
        // `ItemExamineUI::SetAppraiseInfo` writes the inscription (`panels.md` §6.25.9
        // item 1) — the item sub-UI only.
        if panel == ac_object::ExaminePanel::Item {
            self.set_inscription(object, profile);
        }
        // `ItemExamineUI::SetAppraiseInfo`'s last step (§6.25.10 item 4) — the ONLY scroll
        // write in the examination family: `ScrollToPosition(0)` on the Text when the item
        // sub-panel is shown a DIFFERENT object than it last showed. The same item again
        // (a repeat click, §3.2.2's poll, or a re-examine after a creature in between)
        // keeps its offset; the creature / character / spell panels write none.
        if new_item_object {
            if let (Some(wp), Some(ti)) = (
                self.ui.wprops,
                self.ui.gameplay.get_element(panels::examination::ITEM_TEXT),
            ) {
                self.ui.gameplay.scroll_to_top(&wp, ti);
            }
        }
        // §6.25.5: the local flag set on the `awaiting` arm alone gates the one
        // `SetVisible(true)` — the window is shown by the answer, never the click.
        if arm == AnswerArm::RefillAndShow {
            if let Some(w) = self.ui.window(panels::examination::WINDOW_ID) {
                self.set_window_visible(w, true);
            }
        }
    }

    /// What §3.13's builders read that is not in the profile: the DAT skill and
    /// spell tables, the portal's heritage `EnumMapper`, the UI string table,
    /// and the weenie/player facts §3.13.1 names (the "valid locations" mask
    /// §3.13 says `SetAppraiseInfo` resolves before running them, the coverage
    /// mask behind the `Covers …` line, the container capacities, and whether
    /// the item is the player's own).
    pub fn appraise_env<'a>(
        &'a self,
        object: u32,
        title_fn: &'a dyn Fn(u32) -> Option<String>,
    ) -> AppraiseEnv<'a> {
        let weenie = self
            .session
            .inventory()
            .get(object)
            .map(|n| n.weenie)
            .unwrap_or_default();
        // §3.13: the mask is the HOOKED item's when there is one, else the
        // weenie's own. This client resolves the weenie's; a hooked item's mask
        // rides in the hook profile and the caller below prefers it.
        let capacity = |v: u8| (v > 0).then_some(i32::from(v));
        AppraiseEnv {
            material_names: &self.ui.material_names,
            tables: &self.tables,
            spells: &self.spell_table,
            heritage: self.ui.heritage.as_ref(),
            gender: self.ui.gender.as_ref(),
            creature_types: self.ui.creature_types.as_ref(),
            character_title: title_fn,
            // §3.16.5 line 3 asks the EXAMINED object's own weenie. The
            // inventory model above only knows items the player owns, so a
            // stranger's bitfield comes from the object store — reading the
            // inventory here would answer 0 for every NPC and print
            // `Non-Player Killer` by accident rather than by evidence.
            examined_bitfield: self
                .session
                .objects()
                .find(|o| o.gid.0 == object)
                .map(|o| self.session.object_bitfield(o.gid.0)),
            strings: launched::Strings {
                tables: &self.ui.strings,
                fmt: &self.ui.number_format,
            },
            shield_skill: self.player_shield_skill(),
            valid_locations: weenie.valid_locations,
            clothing_priority: weenie.priority,
            capacities: (
                capacity(weenie.items_capacity),
                capacity(weenie.containers_capacity),
            ),
            own: self.session.inventory().get(object).is_some(),
            ammo_type: Some(u32::from(weenie.ammo_type)),
            cooldown: None,
        }
    }

    /// §3.13.2's shield line takes the player's **buffed** Shield skill and
    /// whether it is Specialized. It is UNCONDITIONAL (A·R80 — there is no "has
    /// the skill" test), so an untrained player answers with a real level and
    /// `false`, and the builder halves it.
    ///
    /// §3.13.2 names the skill *"id 48"*; this finds it by the name `SKILL_TABLE`
    /// spells instead, because `types/enums.md` §8.4 records three id sets that
    /// disagree and the DAT is the one that cannot be wrong about its own table.
    ///
    /// The level is `InqSkill(id, raw 0)` — the buffed one, `EnchantSkill` and
    /// all (`types/character.md` §3.8.1 / §3.8.2, A·R153 / A·R160). A record-less
    /// skill is `InqSkill`'s ordinary Untrained answer, not 0. [DERIVED — item STATS1:
    /// what §3.13.2's line shows when `InqSkill` FAILS is not stated; the installed
    /// table carries Shield and its formula, so that arm is not reached — `0` stands in.]
    pub fn player_shield_skill(&self) -> (i32, bool) {
        let default = ac_object::PropertyStore::default();
        let q = crate::inq::Qualities {
            sheet: self.session.sheet(),
            tables: &self.tables,
            props: self.session.player_properties().unwrap_or(&default),
            reg: self.session.enchantments(),
        };
        // `InqSkill` answers for a skill the character holds no record of (§3.8.2:
        // `_sac` defaults to Untrained), so the id comes from the DAT table, not
        // from the character's records.
        self.tables
            .skills
            .skills
            .iter()
            .find(|(_, b)| b.name_lossy() == "Shield")
            .map(|(id, _)| {
                (
                    q.inq_skill(*id, false).unwrap_or(0),
                    self.session.sheet().skills.get(id).is_some_and(|sk| {
                        matches!(sk.training, ac_object::SkillAdvancementClass::Specialized)
                    }),
                )
            })
            .unwrap_or((0, false))
    }

    /// §3.12's panel switch — one body, [`crate::panels::examine::show_examine_body`],
    /// which the `examine-rows` gate drives over the real tree.
    pub fn show_examine_body(&mut self, panel: ac_object::ExaminePanel) {
        crate::panels::examine::show_examine_body(&mut self.ui.gameplay, panel);
    }
}

impl App {
    /// The examination window's displayed values, written when an appraisal installs its
    /// view (`types/appraisal.md` §3.11–§3.16; item DD1 stage 2): the title, value / burden,
    /// the level Text, the creature / character header lines, the item body's coloured
    /// runs, and one clone per row of the two creature lists (label, coloured value).
    pub fn examine_write(&mut self) {
        use crate::panels::held::{self, Held};
        use ac_ui::binding::{Bindings, Scope};
        use ac_ui::panels::examination as ex;
        let Some(entry) = self.ui.text_props().map(|tp| tp.entry) else {
            return;
        };
        let Some(view) = self.examine_shown.as_ref() else {
            return;
        };
        let (stats, misc) = (view.stat_rows.len(), view.misc_rows.len());
        self.ui.sync_list(ex::CREATURE_LIST, stats);
        self.ui.sync_list(ex::CREATURE_LIST2, misc);
        let b = crate::panels::examine::ExamineBindings {
            view: self.examine_shown.as_ref(),
        };
        let Some(root) = self.ui.window(ex::WINDOW_ID) else {
            return;
        };
        let g = &self.ui.gameplay;
        let mut w = Vec::new();
        for id in [
            ex::TITLE,
            ex::ITEM_VALUE,
            ex::ITEM_BURDEN,
            ex::CREATURE_VALUES,
            ex::CREATURE_NAME,
            ex::CHARACTER_LINE1,
            ex::CHARACTER_LINE2,
            ex::CHARACTER_LINE3,
            ex::CREATURE_FOOTER,
        ] {
            held::each(g, root, id, Held::Text(b.text(id)), &mut w);
        }
        held::each(
            g,
            root,
            ex::ITEM_TEXT,
            Held::Spans(b.text_indexed(ex::ITEM_TEXT)),
            &mut w,
        );
        for list_id in [ex::CREATURE_LIST, ex::CREATURE_LIST2] {
            let Some(list) = g.find_in_subtree(root, list_id) else {
                continue;
            };
            for (index, &r) in g.list_items(list).iter().enumerate() {
                let sc = Scope {
                    host: list_id,
                    index,
                    outer: 0,
                };
                held::each(
                    g,
                    r,
                    ex::ROW_LABEL,
                    Held::Text(b.text_in(sc, ex::ROW_LABEL)),
                    &mut w,
                );
                held::each(
                    g,
                    r,
                    ex::ROW_VALUE,
                    Held::Spans(b.text_indexed_in(sc, ex::ROW_VALUE)),
                    &mut w,
                );
            }
        }
        held::apply(&mut self.ui.gameplay, entry, w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `types/appraisal.md` §3.16.3 step 9, worked by hand.
    ///
    /// A figure 0.6 wide, 0.4 deep and 1.8 tall in a 296×269 viewport:
    /// `H/W` is 269/296 ≈ 0.9088, `dz/dx` is 1.8/0.6 = 3.0, which is NOT less
    /// than it — so `fit` is the height, 1.8. Then
    /// `dist = 1.8·1.2071068 + 0.4·0.5 = 2.3728`, and the camera sits at the
    /// box centre pushed back along −y by that.
    #[test]
    fn the_examine_camera_is_the_bounding_box_fit_of_3_16_3() {
        let (min, max) = (Vec3::new(-0.3, -0.2, 0.0), Vec3::new(0.3, 0.2, 1.8));
        let (eye, fov) = examine_camera(min, max, 296, 269);
        assert!((fov - std::f32::consts::FRAC_PI_4).abs() < 1e-6, "45° FOV");
        let dist = 1.8 * EXAMINE_FIT_K + 0.4 * 0.5;
        assert!((eye.x - 0.0).abs() < 1e-5, "{eye:?}");
        assert!((eye.y - (0.0 - dist)).abs() < 1e-5, "{eye:?}");
        assert!((eye.z - 0.9).abs() < 1e-5, "centre of the box's z, {eye:?}");
    }

    /// The other arm of the `fit` selector: an object relatively WIDER than
    /// the viewport frames on the height a width-filling object would have,
    /// `dx · (H/W)`, not on its own height.
    #[test]
    fn a_wide_object_frames_on_the_width_arm() {
        // 4.0 wide, 0.5 tall: `dz/dx` = 0.125 < 269/296, so `fit` = 4.0·H/W.
        let (min, max) = (Vec3::new(-2.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.5));
        let (eye, _) = examine_camera(min, max, 296, 269);
        let hw = 269.0 / 296.0_f32;
        let want = 4.0 * hw * EXAMINE_FIT_K;
        assert!((eye.y + want).abs() < 1e-4, "{eye:?} vs {want}");
        // The same box in a viewport wider than it is tall takes the height
        // arm instead, which is a SHORTER distance — the framing follows the
        // element's runtime rect, which is §3.16.3 step 8's whole point.
        let (tall, _) = examine_camera(min, max, 296, 40);
        assert!(tall.y > eye.y, "{tall:?} vs {eye:?}");
    }

    /// `1 / (2·tan(π/8))` — the constant is the distance at which `fit`
    /// exactly fills the scene's π/4 FOV, not a magic number.
    #[test]
    fn the_fit_constant_is_the_half_fov_cotangent() {
        let k = 1.0 / (2.0 * (std::f32::consts::FRAC_PI_8).tan());
        assert!((k - EXAMINE_FIT_K).abs() < 1e-6, "{k} vs {EXAMINE_FIT_K}");
    }

    /// A degenerate box must not divide by zero into a NaN camera.
    #[test]
    fn a_degenerate_box_still_answers_a_finite_camera() {
        let (eye, _) = examine_camera(Vec3::ZERO, Vec3::ZERO, 296, 269);
        assert!(eye.is_finite(), "{eye:?}");
    }

    /// `world/objects.md` §3.9 law 3, and the one every reader will "fix":
    /// `ConvertToGlobal` transforms **seven** of the eight corners and never
    /// touches `(max, max, max)`.
    ///
    /// The omission is invisible under an axis-aligned transform, so the test
    /// uses a rotation where the missing corner is the UNIQUE maximiser on an
    /// axis — `Rx(45°)·Rz(45°)`, whose third row is all-positive. The correct
    /// eight-corner box is strictly bigger there, and matching retail means
    /// being the smaller one.
    #[test]
    fn convert_to_global_never_transforms_the_max_corner() {
        use std::f32::consts::FRAC_PI_4;
        let q = Quat::from_rotation_x(FRAC_PI_4) * Quat::from_rotation_z(FRAC_PI_4);
        let frame = ac_dat::setup::Frame {
            origin: [0.0; 3],
            quat: [q.w, q.x, q.y, q.z],
        };
        let (lo, hi) = (Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0, 2.0, 3.0));
        let (ours_lo, ours_hi) = convert_to_global(lo, hi, &frame);
        // All EIGHT corners, for comparison only.
        let mut eight_hi = Vec3::splat(f32::NEG_INFINITY);
        let mut eight_lo = Vec3::splat(f32::INFINITY);
        for i in 0..8 {
            let c = Vec3::new(
                if i & 1 == 0 { lo.x } else { hi.x },
                if i & 2 == 0 { lo.y } else { hi.y },
                if i & 4 == 0 { lo.z } else { hi.z },
            );
            let p = q * c;
            eight_hi = eight_hi.max(p);
            eight_lo = eight_lo.min(p);
        }
        assert!(
            ours_hi.z < eight_hi.z - 1e-4,
            "the max corner is the unique z-maximiser here: {ours_hi:?} vs {eight_hi:?}"
        );
        // …and nothing else moved: the seven still span both other axes.
        assert!((ours_hi.x - eight_hi.x).abs() < 1e-5);
        assert!((ours_hi.y - eight_hi.y).abs() < 1e-5);
        assert!((ours_lo - eight_lo).length() < 1e-5);
    }

    /// The same call under an axis-aligned frame, where the omission must NOT
    /// show — this is why it survived in retail and why a client cannot find it
    /// by testing the easy case.
    #[test]
    fn the_omitted_corner_is_invisible_when_the_frame_is_axis_aligned() {
        let frame = ac_dat::setup::Frame {
            origin: [10.0, -1.0, 2.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let (lo, hi) = (Vec3::new(-1.0, -2.0, -3.0), Vec3::new(1.0, 2.0, 3.0));
        let (l, h) = convert_to_global(lo, hi, &frame);
        assert!(
            (l - (lo + Vec3::new(10.0, -1.0, 2.0))).length() < 1e-5,
            "{l:?}"
        );
        assert!(
            (h - (hi + Vec3::new(10.0, -1.0, 2.0))).length() < 1e-5,
            "{h:?}"
        );
    }

    /// §3.9 law 4: the one caller seeds the box from the ZERO vector and nothing
    /// on the path initialises it, so the result always contains the object's own
    /// origin. A client that seeded ±infinity would frame a floating part on its
    /// own and get a camera nowhere near the creature.
    #[test]
    fn the_box_seed_is_zero_so_the_origin_is_always_inside() {
        // A part sitting entirely above the origin: the union must reach down.
        let frame = ac_dat::setup::Frame {
            origin: [0.0, 0.0, 5.0],
            quat: [1.0, 0.0, 0.0, 0.0],
        };
        let (l, h) = convert_to_global(Vec3::new(-1.0, -1.0, -1.0), Vec3::ONE, &frame);
        let (lo, hi) = (Vec3::ZERO.min(l), Vec3::ZERO.max(h));
        assert_eq!(lo.z, 0.0, "the seed pulls the floor to the origin");
        assert!((hi.z - 6.0).abs() < 1e-5, "{hi:?}");
    }

    /// `ui/panels.md` §6.3.1 point 2's table, row by row: the four camera
    /// overrides, the two Olthoi animation swaps, and the `default` arm that
    /// keeps PostInit's camera and the ctor's animation.
    #[test]
    fn update_for_race_is_the_section_6_3_1_table() {
        use ac_dat::didmapper::{
            UIASSET_CHARGEN_OLTHOI_ACID_ANIMATION, UIASSET_CHARGEN_OLTHOI_ANIMATION,
            UIASSET_PAPERDOLL_ANIMATION,
        };
        let row = |h| {
            let r = update_for_race(h);
            (r.uiasset, r.eye)
        };
        for h in [0, 1, 2, 3, 4, 5, 10, 11] {
            assert_eq!(
                row(h),
                (UIASSET_PAPERDOLL_ANIMATION, [0.12, -2.4, 0.88]),
                "heritage {h}"
            );
        }
        assert_eq!(row(6), (UIASSET_PAPERDOLL_ANIMATION, [0.12, -3.0, 0.88]));
        assert_eq!(row(7), (UIASSET_PAPERDOLL_ANIMATION, [0.12, -3.0, 0.88]));
        assert_eq!(row(8), (UIASSET_PAPERDOLL_ANIMATION, [0.12, -3.4, 1.0]));
        assert_eq!(row(9), (UIASSET_PAPERDOLL_ANIMATION, [0.12, -3.4, 0.88]));
        assert_eq!(
            row(12),
            (UIASSET_CHARGEN_OLTHOI_ANIMATION, [0.12, -3.4, 0.88])
        );
        assert_eq!(
            row(13),
            (UIASSET_CHARGEN_OLTHOI_ACID_ANIMATION, [0.12, -3.4, 0.88])
        );
        assert_eq!(UIASSET_PAPERDOLL_ANIMATION, 0x1000_0005);
        assert_eq!(UIASSET_CHARGEN_OLTHOI_ANIMATION, 0x1000_0011);
        assert_eq!(UIASSET_CHARGEN_OLTHOI_ACID_ANIMATION, 0x1000_0013);
    }

    /// §6.3.1 points 3 and 4 on a 29-frame record: one node clamped to
    /// `[1, 28]`, `frame_number` seeded at `low_frame` 1.0, and framerate 0
    /// holds it there bit for bit whatever quantum the clock is handed.
    #[test]
    fn the_paperdoll_sequence_is_frozen_on_frame_one() {
        use ac_dat::animation::AnimFrame;
        let anim = Animation {
            did: DataId::new(0x0300_03C0),
            flags: 1,
            num_parts: 1,
            pos_frames: None,
            part_frames: (0..29)
                .map(|i| AnimFrame {
                    frames: vec![ac_dat::setup::Frame {
                        origin: [i as f32, 0.0, 0.0],
                        quat: [1.0, 0.0, 0.0, 0.0],
                    }],
                    hooks: Vec::new(),
                })
                .collect(),
        };
        let mut seq = paperdoll_sequence(&anim).expect("a sequence");
        assert_eq!(seq.nodes().len(), 1);
        assert_eq!((seq.nodes()[0].low, seq.nodes()[0].high), (1, 28));
        assert_eq!(seq.frame_number().to_bits(), 1.0f32.to_bits());
        for q in [1.0 / 60.0, 0.25, 1.0, 3600.0] {
            for _ in 0..100 {
                seq.update(q);
            }
            assert_eq!(
                seq.frame_number().to_bits(),
                1.0f32.to_bits(),
                "quantum {q}"
            );
            assert_eq!(seq.current(), Some((anim.did, 1)));
        }
    }
}

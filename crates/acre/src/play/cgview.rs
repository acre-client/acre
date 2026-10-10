//! The creator's 3-D preview — `gmCG3DView`, `ui/frontend.md` §6.17 (A·R337), item CG3.
//!
//! One view type drives both creator Viewports (Appearance `0x100003BB`, Summary `0x10000406`)
//! through the paper doll's viewport path (`widgets.md` §4.7 — [`crate::play::doll`]'s light,
//! lens and sharp mode; a `UIViewportObject` drawn straight into the frame at its element's
//! box with a depth-only clear, item DV2): a model built FROM the creator state (§6.17.2's
//! Setup rule and eight-step ObjDesc), the heritage's backdrop Setup beside it, and an animation
//! that plays (`CharGenAnimation`, 30 fps, looping) or holds (frame 0 of the rest animation).
//! The pages call it; nothing in it runs on its own except the sequence clock
//! (`CreatureMode::Render` advances every object's sequence each frame).
//!
//! §6.17.4's quirk is reproduced, not fixed: `Initialize` builds a model without writing
//! `m_SetupID` (`HUMAN_SETUP_ID`), and `Update` remakes the model — with NO sequence — whenever
//! the state's Setup differs from `m_SetupID`. So the Summary's one `StartAnimation` survives
//! only while every Summary `Update` found a human male.

use ac_character::chargen::{CharGenState, CharGenTables, ClothingRecords, HUMAN_SETUP_ID};
use ac_dat::animation::Animation;
use ac_dat::clothing::ObjDesc;
use ac_dat::motion::AnimData;
use ac_render::camera::FlyCamera;
use ac_render::material::{load_material_routed, SurfaceOverride};
use ac_render::statics::{build_dressed_objects_scene, LightMode, SceneParams, StaticsRenderer};
use ac_render::texture::PortalPool;
use ac_types::frame::quat_for_heading;
use ac_types::DataId;
use ac_world::block::{CellSource, StaticKind, StaticPlacement};
use ac_world::seq::{SeqNode, Sequence};
use glam::Vec3;

use crate::play::doll::{
    box_view_proj, uiasset_animation, viewport_light, DollRect, ViewportScene, CREATURE_FOV_RAD,
};
use crate::play::viewfx::{update_viewport_degrades, ModelMade, ViewEffects};
use crate::scene::{dress_instance, Dats};

/// The two creator Viewports that host a view (§6.17).
pub const VIEWPORT_APPEARANCE: u32 = 0x1000_03BB;
pub const VIEWPORT_SUMMARY: u32 = 0x1000_0406;
/// §6.17.3's four Appearance Buttons.
pub const ROTATE_UP: u32 = 0x1000_0323;
pub const ROTATE_DOWN: u32 = 0x1000_0324;
pub const ZOOM_IN: u32 = 0x1000_0325;
pub const ZOOM_OUT: u32 = 0x1000_0326;
/// §6.17.3: the zoom is a 0.6 s linear move; the rotation one full turn per 3 s.
pub const ZOOM_SECONDS: f64 = 0.6;
pub const ROTATE_PERIOD: f64 = 3.0;
/// §6.17.3: both views face the model at 180°.
pub const PREVIEW_HEADING: f32 = 180.0;
/// §6.17.1: `StartAnimation`'s framerate.
pub const PLAY_FRAMERATE: f32 = 30.0;
/// §6.17.1: UIASSET enum `0x10000006` → `CharGenAnimation` `0x03000001` (the played animation
/// of every heritage but the two Olthoi).
pub const UIASSET_CHARGEN_ANIMATION: u32 = 0x1000_0006;

/// §6.17.1's table: `(m_didAnimation, m_didAnimationRest)` as UIASSET enums, by heritage.
pub fn animation_enums(heritage: u32) -> (u32, u32) {
    use ac_dat::didmapper::{
        UIASSET_CHARGEN_OLTHOI_ACID_ANIMATION as ACID, UIASSET_CHARGEN_OLTHOI_ANIMATION as OLTHOI,
        UIASSET_PAPERDOLL_ANIMATION as PAPERDOLL,
    };
    match heritage {
        12 => (OLTHOI, OLTHOI),
        13 => (ACID, ACID),
        _ => (UIASSET_CHARGEN_ANIMATION, PAPERDOLL),
    }
}

/// §6.17.3's face column — the Appearance page zoomed in.
pub fn face_camera(heritage: u32) -> [f32; 3] {
    match heritage {
        12 => [0.0, -1.85, 1.85],
        13 => [0.0, -3.05, 2.75],
        7 => [0.0, -0.85, 1.65],
        _ => [0.0, -0.55, 1.65],
    }
}

/// §6.17.3's body column — the Appearance page zoomed out, and the Summary.
pub fn body_camera(heritage: u32) -> [f32; 3] {
    match heritage {
        12 => [0.0, -3.8, 1.15],
        13 => [0.0, -5.7, 1.65],
        _ => [0.0, -2.5, 0.95],
    }
}

/// The model's `CSequence` after `set_sequence_animation(did, clear 1, low_frame 0, framerate)`:
/// one node over `(0, −1)` clamped to the record, which is the cyclic node, so it loops
/// (`physics/animation.md` §3.3 / §3.5).
fn one_node_sequence(anim: &Animation, framerate: f32) -> Option<Sequence> {
    if anim.num_frames() == 0 {
        return None;
    }
    let data = AnimData {
        anim_id: anim.did,
        low_frame: 0,
        high_frame: -1,
        framerate,
    };
    let (low, high) = data.clamped(anim.num_frames());
    Sequence::new(
        vec![SeqNode {
            anim: data.anim_id,
            low,
            high,
            framerate,
        }],
        0,
    )
}

/// A PalSet from the portal (`PalSet::GetPaletteID`'s record).
pub fn load_palset(dats: &mut Dats, did: DataId) -> Option<ac_dat::texture::PalSet> {
    let bytes = dats.portal().record(did).ok()??;
    ac_dat::texture::PalSet::parse(&bytes).ok()
}

/// What the view's scene was built from — a change re-makes it (§4.7.2: the model made at the
/// dress, re-made on an appearance change — the Setup, the backdrop, the ObjDesc — and on the
/// frame's target format). Never the rect (§4.7: `SetViewport` recomputes only the aspect)
/// and never the fog (§4.7.1: inherited, a uniform write).
#[derive(Debug, Clone, PartialEq)]
struct SceneKey {
    model: Option<u32>,
    backdrop: Option<u32>,
    desc: Option<ObjDesc>,
    format: wgpu::TextureFormat,
}

struct ViewRender {
    key: SceneKey,
    renderer: StaticsRenderer,
    /// The model's object index in the renderer (after the backdrop), and its part scales.
    model_object: Option<usize>,
    part_scales: Vec<[f32; 3]>,
    /// The `(heading, animation frame)` the model was last posed at — an unchanged pose is not
    /// re-written.
    posed: Option<(u32, Option<(u32, i64)>)>,
    /// The `(camera, fog)` the renderer's fog and degrades were last written for.
    seen: Option<([u32; 3], ac_render::fog::FogState)>,
    /// The `(box, drawn part, camera)` the projection was last aimed at ([`CgView::aim`]).
    aimed: Option<(DollRect, DollRect, [u32; 3])>,
}

/// `gmCG3DView` (§6.17.1): its state, plus the kept scene.
pub struct CgView {
    /// `m_SetupID` (+0x44): `HUMAN_SETUP_ID` from the constructor; written only by `Update`.
    pub setup_id: u32,
    /// The Setup `m_pPlayerObject` was made from — `None` before `Initialize`.
    pub model: Option<u32>,
    /// The model's sequence animation — `None` for a model `Update` remade (§6.17.4): it then
    /// draws its Setup's placement frame 0.
    pub seq: Option<(Animation, Sequence)>,
    /// `m_didAnimation` / `m_didAnimationRest`, as their UIASSET enums (§6.17.1).
    pub anim: u32,
    pub rest: u32,
    /// `m_fHeading` (+0x40), degrees.
    pub heading: f32,
    /// `m_vectPosition` (+0x48); the direction is always (0, 0, 0).
    pub camera: [f32; 3],
    /// `m_bgSetupID` (+0x38).
    pub bg_setup: u32,
    /// `m_alternateSetupID` (+0x3C): `INVALID_DID` (0) from the constructor; written only by
    /// `gmBarberUI` (§6.17.1, `ui/barber.md` §3 / §5.1, item BARBER1) — the creator never does.
    pub alternate_setup: u32,
    /// What the scene holds: the backdrop (when valid) then the model, with its ObjDesc.
    /// `None` until the first `Update` adds the model (`Initialize` adds nothing).
    pub scene: Option<(Option<u32>, ObjDesc)>,
    render: Option<ViewRender>,
    /// Which `makeObject(s, 0, 1)` the model is — bumped by `Initialize` and by `Update`'s
    /// remake (step 1).
    model_gen: u64,
    /// The model's Setup emitters (item DE1, `ui/widgets.md` §4.7.2) and the model they
    /// belong to. The backdrop's are not here: it never takes `m_bExaminationObject`, so
    /// `recalc_cross_cells` gives an emitter of its no shadow in the id-less cell and it is
    /// never drawn.
    fx: Option<(u64, ViewEffects)>,
    /// **Item UT1** — the sound hooks the scene fired, with the camera frame (the swapped-in
    /// listener) and the model frame (the source); drained by the front end.
    pub sounds: Vec<(
        Vec<crate::particles::HookSound>,
        ac_dat::setup::Frame,
        ac_dat::setup::Frame,
    )>,
}

impl Default for CgView {
    fn default() -> Self {
        let (anim, rest) = animation_enums(0);
        CgView {
            setup_id: HUMAN_SETUP_ID,
            model: None,
            seq: None,
            anim,
            rest,
            heading: 0.0,
            camera: [0.0; 3],
            bg_setup: 0,
            alternate_setup: 0,
            scene: None,
            render: None,
            model_gen: 0,
            fx: None,
            sounds: Vec::new(),
        }
    }
}

impl CgView {
    /// `Initialize(viewport)` (§6.17.1): the model made from `GetSetupID()` (`HUMAN_SETUP_ID`
    /// if that is invalid) with no sequence, the animation DIDs by heritage. It adds nothing to
    /// the scene and does NOT write `m_SetupID`. (Sharp mode is the renderer's −1.4 bias.)
    pub fn initialize(&mut self, state: &CharGenState, tables: &CharGenTables) {
        let s = state.get_setup_id(tables);
        self.model = Some(if s == 0 { HUMAN_SETUP_ID } else { s });
        self.model_gen += 1;
        self.seq = None;
        (self.anim, self.rest) = animation_enums(state.heritage_group);
    }

    /// `SetCamera(position, (0, 0, 0))`.
    pub fn set_camera(&mut self, position: [f32; 3]) {
        self.camera = position;
    }

    /// `SetPlayerHeading(h)`.
    pub fn set_player_heading(&mut self, h: f32) {
        self.heading = h;
    }

    /// `StartAnimation` (§6.17.1): `m_didAnimation` from frame 0 at 30 fps, one looping node.
    pub fn start_animation(&mut self, dats: &mut Dats) {
        self.set_sequence(dats, self.anim, PLAY_FRAMERATE);
    }

    /// `StopAnimation` (§6.17.1): frame 0 of `m_didAnimationRest`, framerate 0 — held.
    pub fn stop_animation(&mut self, dats: &mut Dats) {
        self.set_sequence(dats, self.rest, 0.0);
    }

    fn set_sequence(&mut self, dats: &mut Dats, uiasset: u32, framerate: f32) {
        if self.model.is_none() {
            return;
        }
        match uiasset_animation(dats, uiasset) {
            Ok(anim) => {
                self.seq = one_node_sequence(&anim, framerate).map(|s| (anim, s));
            }
            Err(e) => println!("chargen view: {e}"),
        }
    }

    /// `gmCG3DView::Update` (§6.17.2): nothing without a heritage and a gender; else the Setup
    /// rule (a different Setup remakes the model with no sequence), the animation DIDs, the
    /// scene emptied, the backdrop (`environmentSetupID`, re-made every call), the ObjDesc, and
    /// the model added after the backdrop. The light, the heading and the camera are the
    /// render's (they are pushed on every draw).
    pub fn update(
        &mut self,
        state: &CharGenState,
        tables: &CharGenTables,
        records: &ClothingRecords,
        dats: &mut Dats,
    ) {
        if state.heritage_group == 0 || state.gender == 0 {
            return;
        }
        // 1. the Setup — `m_alternateSetupID` when valid (the barber's), else `GetSetupID`.
        let mut s = if self.alternate_setup != 0 {
            self.alternate_setup
        } else {
            state.get_setup_id(tables)
        };
        if s == 0 {
            s = HUMAN_SETUP_ID;
        }
        if s != self.setup_id {
            self.setup_id = s;
            self.model = Some(s);
            self.model_gen += 1;
            self.seq = None;
        }
        // 2. the animation DIDs.
        (self.anim, self.rest) = animation_enums(state.heritage_group);
        // 6. the backdrop.
        self.bg_setup = state
            .heritage(tables)
            .map_or(0, |h| h.environment_setup_id.0);
        // 7. the ObjDesc, through `BuildObjDesc(m_SetupID, …)`.
        let desc = state
            .preview_obj_desc(tables, self.setup_id, records, |d| load_palset(dats, d))
            .unwrap_or_default();
        // 3 + 8: the scene emptied, then the backdrop (when valid) and the model.
        let bg = (self.bg_setup != 0).then_some(self.bg_setup);
        self.scene = Some((bg, desc));
    }

    /// Advance the model's sequence by `dt` seconds — `CreatureMode::Render`'s per-frame
    /// update.
    /// [DERIVED — §6.17.1: each of the three animations carries one `SoundTableHook`, and whether
    /// it sounds in the preview is UNKNOWN; the model is made from a Setup alone (no sound
    /// table), so the plain reading is silence — the clock runs and no hook is executed]
    pub fn advance(&mut self, dt: f32) {
        if let Some((_, seq)) = self.seq.as_mut() {
            if dt > 0.0 {
                seq.update(dt);
            }
        }
    }

    /// **`CreatureMode::Render`'s per-frame half** (`ui/widgets.md` §4.7 / §4.7.2; item DV2): the
    /// scene made when there is none or its key changed (§4.7.2's appearance writers — the
    /// pages' `Update`), else kept; the model posed at `m_fHeading` and its sequence's frame;
    /// its particles' `update_position` tick; the device's fog (§4.7.1 (4), inherited — a
    /// uniform write). Draws nothing itself: the frame's composite records the scene into the
    /// Viewport's hole ([`crate::play::doll::record_ui_frame`]). `false` while the scene is
    /// empty — §4.7: no object → no render and no clear, the panel shows.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        dats: &mut Dats,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        prefs: ac_render::sampling::TexturePrefs,
        format: wgpu::TextureFormat,
        fog: ac_render::fog::FogState,
        now: f64,
    ) -> bool {
        let Some((bg, desc)) = self.scene.clone() else {
            return false;
        };
        let key = SceneKey {
            model: self.model,
            backdrop: bg,
            desc: Some(desc.clone()),
            format,
        };
        // [DERIVED — `ui/frontend.md` §6.17.2 step 6 (item DV2; CG3's reading): the scene is re-made
        // only when its key changed, where step 6 re-makes the backdrop on every `Update`.]
        if self.render.as_ref().map(|r| &r.key) != Some(&key) {
            match build_view(dats, device, queue, prefs, format, bg, self.model, &desc) {
                Ok((mut renderer, model_object, part_scales)) => {
                    // §4.7.2: the model's emitters — `InitDefaults`' one play at its make and the
                    // examination flag of `Update` step 5 — kept while it is the same model.
                    if let Some(setup) = self.model {
                        let frame = model_frame(self.heading);
                        self.fx = Some(match self.fx.take() {
                            Some((g, mut fx)) if g == self.model_gen => {
                                fx.rebind(dats, device, queue, &mut renderer, frame);
                                (g, fx)
                            }
                            _ => (
                                self.model_gen,
                                ViewEffects::new(dats, setup, ModelMade::Setup, now),
                            ),
                        });
                    }
                    self.render = Some(ViewRender {
                        key,
                        renderer,
                        model_object,
                        part_scales,
                        posed: None,
                        seen: None,
                        aimed: None,
                    });
                }
                Err(e) => {
                    println!("chargen view: {e}");
                    self.render = None;
                    return false;
                }
            }
        }
        let frame = self
            .seq
            .as_ref()
            .and_then(|(_, s)| s.current().map(|(d, f)| (d.0, f)));
        let pose = (self.heading.to_bits(), frame);
        let camera = self.camera.map(f32::to_bits);
        let Some(r) = self.render.as_mut() else {
            return false;
        };
        let live = self.fx.as_ref().is_some_and(|(_, fx)| fx.is_live());
        // [DERIVED — `ui/widgets.md` §4.7.2 (item DV2): the pose is re-written only on a changed heading
        // or sequence frame, the degrades only on a changed pose, camera or live emitter.]
        let moved = r.posed != Some(pose);
        // The model's pose: its Setup placed at the origin, heading `m_fHeading`, then — when it
        // has a sequence — the current frame of its animation (`get_curr_animframe`; with no
        // sequence it answers the placement frame 0).
        let world = model_frame(self.heading);
        let mut model_parts: Vec<ac_dat::setup::Frame> = Vec::new();
        if moved || live {
            if let (Some(obj), Some(setup)) = (r.model_object, self.model) {
                let placement = setup_placement(setup, world);
                let inst = {
                    let d = dats.parts_mut();
                    d.mesh_cache.instantiate(d.portal, &placement)
                };
                if let Ok(inst) = inst {
                    let mut frames: Vec<ac_dat::setup::Frame> =
                        inst.parts.iter().map(|p| p.frame).collect();
                    if let Some((anim, seq)) = self.seq.as_ref() {
                        let _ = ac_world::animpose::pose(
                            &world,
                            anim,
                            seq.frame_number(),
                            [1.0; 3],
                            &mut frames,
                        );
                    }
                    if moved {
                        let poses =
                            crate::playerpose::drawn_transforms(&frames, &r.part_scales, 1.0);
                        r.renderer.set_object_part_transforms(queue, obj, &poses);
                        r.renderer.flush_draw_frames(queue);
                    }
                    model_parts = frames;
                }
            }
            r.posed = Some(pose);
        }
        // `CreatureMode::Render`'s `update_position` on the model (§4.7.2).
        if live {
            if let Some((_, fx)) = self.fx.as_mut() {
                fx.update(
                    dats,
                    device,
                    queue,
                    &mut r.renderer,
                    now,
                    world,
                    &model_parts,
                );
            }
        }
        // The creature preview's private cell 0 (`camera.md` §3.13.7 point 5).
        let cam = view_camera(self.camera);
        // Item UT1 — the model's sound hooks of this tick, with the camera and the model frames
        // the App / front end play them at (`widgets.md` §4.7.2).
        if let Some((_, fx)) = self.fx.as_mut() {
            let hooks = fx.take_sounds();
            if !hooks.is_empty() {
                self.sounds.push((hooks, cam.frame(), world));
            }
        }
        if r.seen != Some((camera, fog)) {
            // `ui/widgets.md` §4.7.1: the world's fog as the host panel's bind leaves it.
            r.renderer.set_fog(
                queue,
                &ac_render::fog::FogFrame {
                    state: fog,
                    eye: cam.pos.to_array(),
                },
            );
        }
        if moved || live || r.seen.map(|s| s.0) != Some(camera) {
            update_viewport_degrades(&mut r.renderer, queue, cam.frame());
        }
        r.seen = Some((camera, fog));
        true
    }

    /// `SetViewport(m_nVirtualX/Y/Width/Height, 1)` (§4.7): the projection for the element's
    /// screen box `full`, drawn through `part` (the piece inside the target), with the scene's
    /// own DISTANT light (§4.7.1 — no sun). Written when the box or the camera changed. The
    /// camera looks along the frame's default axis with no rotation (direction (0, 0, 0)).
    pub fn aim(&mut self, queue: &wgpu::Queue, full: DollRect, part: DollRect) {
        let camera = self.camera.map(f32::to_bits);
        let Some(r) = self.render.as_mut() else {
            return;
        };
        if r.aimed == Some((full, part, camera)) {
            return;
        }
        let cam = view_camera(self.camera);
        let vp = box_view_proj(full, part, CREATURE_FOV_RAD, 50.0, &cam);
        r.renderer
            .set_view_proj(queue, vp, &viewport_light(), cam.cell);
        r.aimed = Some((full, part, camera));
    }
}

impl CgView {
    /// Item TEXV1: the preview model's hook 23 / 24 registrations since the last drain.
    pub fn take_tex_velocities(&mut self) -> Vec<(DataId, f32, f32)> {
        self.fx
            .as_mut()
            .map_or_else(Vec::new, |(_, f)| f.take_tex_velocities())
    }

    /// Item TEXV1: this frame's registry totals to the scene's renderer
    /// (`StaticsRenderer::set_uv_deltas`).
    pub fn set_uv_deltas(&self, uv: &[(DataId, [f32; 2])]) {
        if let Some(r) = &self.render {
            r.renderer.set_uv_deltas(uv);
        }
    }

    /// Item TEXV1: `GetIfUsing` on the scene's renderer (`StaticsRenderer::holds_gfx`).
    pub fn holds_gfx(&self, id: DataId) -> bool {
        self.render
            .as_ref()
            .is_some_and(|r| r.renderer.holds_gfx(id))
    }
}

impl ViewportScene for CgView {
    fn on_frame(&self) -> bool {
        self.render.is_some()
    }
    /// The scene's objects, then its deferred alpha (`render/pipeline.md` §3.6).
    fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(r) = self.render.as_ref() {
            r.renderer.record(pass);
            r.renderer.flush_alpha(pass);
        }
    }
}

/// The view's scene camera: `m_vectPosition` in cell 0, no rotation.
fn view_camera(position: [f32; 3]) -> FlyCamera {
    FlyCamera {
        cell: 0,
        pos: Vec3::from_array(position),
        yaw: 0.0,
        pitch: 0.0,
        speed: 0.0,
    }
}

/// The model's frame: the origin, heading `m_fHeading`.
fn model_frame(heading: f32) -> ac_dat::setup::Frame {
    let q = quat_for_heading(heading);
    ac_dat::setup::Frame {
        origin: [0.0; 3],
        quat: [q.w, q.x, q.y, q.z],
    }
}

fn setup_placement(did: u32, frame: ac_dat::setup::Frame) -> StaticPlacement {
    StaticPlacement {
        did: DataId::new(did),
        kind: StaticKind::Setup,
        cell: 0,
        frame,
    }
}

type Built = (StaticsRenderer, Option<usize>, Vec<[f32; 3]>);

/// The scene: the backdrop at the origin with no heading and no animation (placement frame 0),
/// then the model dressed in `desc` (`DoObjDescChangesFromDefault`, `render/camera.md` (d),
/// through the one dressing path). The model's pose is written per draw.
#[allow(clippy::too_many_arguments)]
fn build_view(
    dats: &mut Dats,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    prefs: ac_render::sampling::TexturePrefs,
    format: wgpu::TextureFormat,
    backdrop: Option<u32>,
    model: Option<u32>,
    desc: &ObjDesc,
) -> Result<Built, String> {
    let identity = ac_dat::setup::Frame {
        origin: [0.0; 3],
        quat: [1.0, 0.0, 0.0, 0.0],
    };
    let mut instances = Vec::new();
    let mut apps = Vec::new();
    if let Some(bg) = backdrop {
        let inst = {
            let d = dats.parts_mut();
            d.mesh_cache
                .instantiate(d.portal, &setup_placement(bg, identity))
        }
        .map_err(|e| format!("backdrop 0x{bg:08X}: {e}"))?;
        instances.push(inst);
        apps.push(Vec::new());
    }
    let mut model_object = None;
    let mut part_scales = Vec::new();
    if let Some(m) = model {
        let mut inst = {
            let d = dats.parts_mut();
            d.mesh_cache
                .instantiate(d.portal, &setup_placement(m, identity))
        }
        .map_err(|e| format!("model 0x{m:08X}: {e}"))?;
        let a = dress_instance(dats, &mut inst, desc).map_err(|e| format!("model {e}"))?;
        part_scales = inst.parts.iter().map(|p| p.scale).collect();
        model_object = Some(instances.len());
        instances.push(inst);
        apps.push(a);
    }
    let objects: Vec<(&ac_world::block::StaticInstance, &[_])> = instances
        .iter()
        .zip(&apps)
        .map(|(i, a)| (i, a.as_slice()))
        .collect();
    let level = dats.surface_level();
    let scene = build_dressed_objects_scene(
        &objects,
        &SceneParams::default(),
        LightMode::OutdoorObject,
        |did, app| {
            load_material_routed(
                &mut {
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
        },
    )
    .map_err(|e| format!("material: {e}"))?;
    // The in-frame draw lands on the panel's composited pixels with the device's own blend, as
    // the paperdoll's does (item DV1).
    let renderer = StaticsRenderer::new_with(device, queue, format, &scene, prefs);
    // `pipeline.md` §3.7.1 / §6.17's sharp mode: the −1.4 bias while the preview draws, when
    // the filtering preference is below Sharp.
    if (prefs.filtering as u32) < 2 {
        renderer.set_lod_bias(queue, ac_render::sampling::SHARP_LOD_BIAS);
    }
    Ok((renderer, model_object, part_scales))
}

//! Item OP3 — `Render::UpdateFromPreferences`, the once-a-frame preference diff
//! (`render/pipeline.md` §3.10.5.1, A·R309).
//!
//! A Config row's edit writes the preference store at once (`App::config_apply`,
//! `ui/widgets.md` §4.11.4); nothing is applied there (`ui/prefs.md` §3.1's CONTRADICTION
//! note: the registry callback applies nothing). This body — step 5 of the frame, after
//! the position change and before the world draw — compares each compared preference with
//! its `Current_*` shadow, copies a difference into the shadow and acts in §3.10.5.1(b)'s
//! order: the display compares, the two texture-detail scales, brightness, aspect, the
//! field of view, the draw distance and the detail textures, the gamma ramp, then — past
//! the first call (`IsFirstTime`) — the presentation change, `set_mid_radius`, the flush
//! and the aspect setup.
//!
//! Filtering, Multiple Pass Alpha and the three degrade knobs are not compared by retail's
//! body (§3.10.5.1(a) item 4) — they are read where they are used. The degrade knobs are,
//! here too (`App::degrade_state` builds its `Lod` from the store every frame). Filtering
//! and Multiple Pass Alpha are baked into this client's renderers (the samplers inside
//! every texture's bind group) and composed scenes (a subset's draw route), so
//! [`App::follow_baked_preferences`] rebuilds what holds the old value — a declared
//! reading (OP3), tagged at that function.

use crate::display::RenderPreferences;
use crate::play::app::App;

/// `Device::m_DisplayPrefs` as step 1 compares it (§3.10.5.1(b)): `Display.Resolution`,
/// `FullScreen`, `RefreshRate`, `SyncToRefresh` (the dead `Antialiasing` is not a key this
/// store registers).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DisplayShadow {
    pub resolution: u32,
    pub full_screen: bool,
    pub refresh_rate: u32,
    pub sync_to_refresh: bool,
}

impl DisplayShadow {
    /// The four display preferences as the store holds them now — what step 1 compares
    /// against the shadow.
    pub fn read(store: &crate::prefs::Preferences) -> DisplayShadow {
        DisplayShadow {
            resolution: store.u32("Display.Resolution").unwrap_or(0),
            full_screen: store.bool("Display.FullScreen").unwrap_or(false),
            refresh_rate: store.u32("Display.RefreshRate").unwrap_or(0),
            sync_to_refresh: store.bool("Display.SyncToRefresh").unwrap_or(false),
        }
    }
}

/// The `Current_*` shadows and `IsFirstTime` (§3.10.5.1(b)): both texture-detail shadows
/// seeded **−1**, every other at **0** (BSS), `IsFirstTime` **1** — so the first call is a
/// start-up apply whose heavy arms are skipped (their owners did them at build).
/// [DERIVED — retail's shadows and `IsFirstTime` are process statics first read at the
/// log-in screens; here they are born with each world's App, so every world entry's first
/// frame is the start-up apply. No Config edit can happen outside a world.]
#[derive(Debug, Clone)]
pub struct PrefShadows {
    pub display: DisplayShadow,
    pub landscape_texture_detail: i64,
    pub environment_texture_detail: i64,
    pub screen_brightness: f32,
    pub aspect_ratio: u32,
    pub field_of_view: f32,
    pub draw_distance: i32,
    pub building_detail_textures: bool,
    pub is_first_time: bool,
    /// Ours, not retail's: the texture preferences the GPU renderers were built with
    /// (their samplers and upload scale). `None` before the renderers exist.
    pub gpu_texture_key: Option<u64>,
    /// Ours: the routing preferences (`MultiPassAlpha`, the detail windows) the composed
    /// scenes were built under. `None` until the first diff records them.
    pub composed_routing: Option<(bool, bool)>,
}

impl Default for PrefShadows {
    fn default() -> Self {
        PrefShadows {
            display: DisplayShadow::default(),
            landscape_texture_detail: -1,
            environment_texture_detail: -1,
            screen_brightness: 0.0,
            aspect_ratio: 0,
            field_of_view: 0.0,
            draw_distance: 0,
            building_detail_textures: false,
            is_first_time: true,
            gpu_texture_key: None,
            composed_routing: None,
        }
    }
}

impl App {
    /// `SceneTool::PrepareGraphicsDevice` → `Render::UpdateFromPreferences` (§3.10.5.1(b)).
    /// Runs once a frame before the world draw. Answers nothing: a draw-distance change
    /// zeroes the load position, so this frame draws no world (`App::world_up`) — the
    /// black clear behind the UI of §3.10.5.1(f) pass N.
    pub fn update_from_preferences(&mut self) {
        // Step 0: no render device, nothing (IsFirstTime untouched).
        if self.gfx.is_none() {
            return;
        }
        let p = self.render_prefs();
        let store = &self.args.preferences;
        let display = DisplayShadow::read(store);
        let brightness = store.f32("Render.ScreenBrightness").unwrap_or(0.0);
        let aspect_ratio = store.u32("Render.AspectRatio").unwrap_or(0);
        let s = &mut self.pref_shadows;
        let (mut presentation, mut flush, mut gamma, mut aspect, mut radius) =
            (false, false, false, false, false);
        let (mut landscape_moved, mut environment_moved) = (false, false);
        // Step 1 (`Device::m_bIsInitialized` holds for every frame this App draws).
        if display != s.display {
            s.display = display;
            presentation = true;
        }
        // Step 2: `fLandTextureScale = max(pref − 1, 0)`; flush.
        if i64::from(p.landscape_texture_detail) != s.landscape_texture_detail {
            s.landscape_texture_detail = i64::from(p.landscape_texture_detail);
            landscape_moved = true;
            flush = true;
        }
        // Step 3: the clipmap / RGBA / indexed scales; flush.
        if i64::from(p.environment_texture_detail) != s.environment_texture_detail {
            s.environment_texture_detail = i64::from(p.environment_texture_detail);
            environment_moved = true;
            flush = true;
        }
        // Step 4: gamma.
        if brightness != s.screen_brightness {
            s.screen_brightness = brightness;
            gamma = true;
        }
        // Step 5: aspect.
        if aspect_ratio != s.aspect_ratio {
            s.aspect_ratio = aspect_ratio;
            aspect = true;
        }
        // Step 6: `SmartBox::SetDefaultFov(pref)` at once. `m_fGameFOV` is the preference
        // itself here: every lens this frame builds reads it (`App::lens`).
        if p.field_of_view != s.field_of_view {
            s.field_of_view = p.field_of_view;
        }
        // Step 7 (the SmartBox exists for every frame this App draws).
        if p.landscape_draw_distance != s.draw_distance {
            s.draw_distance = p.landscape_draw_distance;
            radius = true;
        }
        let detail_moved = p.building_detail_textures != s.building_detail_textures;
        if detail_moved {
            s.building_detail_textures = p.building_detail_textures;
        }
        let first = std::mem::replace(&mut s.is_first_time, false);
        if flush {
            // Steps 2–3's writes — the only store to the four scales (item MM11,
            // `dat/texture.md` §3.6.1 (j)); nothing resident is rebuilt by them.
            self.dats
                .apply_texture_detail(&p, landscape_moved, environment_moved);
        }
        if detail_moved {
            // `SetDetailTexturing(0, pref)` → `LScape::SetDetailTexturing(0, p, p, 0)`.
            self.dats.set_detail_texturing(p.building_detail_textures);
        }
        // Step 8: `RenderDeviceD3D::SetGamma(pref, false)`.
        if gamma {
            self.set_gamma(brightness);
        }
        // Steps 9–10: the heavy arms, skipped on the first call.
        if !first {
            if presentation {
                self.change_presentation();
            }
            if radius {
                self.set_mid_radius(p.landscape_draw_distance);
            }
            if flush && !presentation {
                self.flush_graphics_resources();
            }
            if aspect {
                // `SetupDisplayAspectRatio` (§3.4, §3.9): this client derives the
                // projection's aspect from the game viewport on every frame it builds a
                // lens, so there is nothing held to set up.
            }
        }
        self.follow_baked_preferences(&p);
    }

    /// `RenderDeviceD3D::SetGamma(pref, false)` (§3.10.7): the clamp to [−0.2, 1.0] stored as
    /// `m_gammaBrightnessVal`; the ramp `clamp(255·i + trunc(510·i·b), 0, 65535)` shows from
    /// the next presented frame — in a window as well as full screen (ADR 0005 D5), drawn by
    /// the last pass of `ac_render::gamma` over the whole image, UI included.
    /// [DERIVED — until the first `SetGamma` no ramp is drawn: retail's full-screen device
    /// starts on `m_gammaBrightnessVal` 0.0 (`255·i`) at creation, its window on none; D5
    /// serves the window, so a never-moved slider shows the window's picture unchanged.
    /// Captures (`--world-shot` / `--hud-shot`) draw no ramp — retail's windowed bar.]
    fn set_gamma(&mut self, brightness: f32) {
        let b = ac_render::gamma::clamp_brightness(brightness);
        self.gamma_next = Some(b);
        if self.gamma_pass.is_none() {
            if let Some(g) = &self.gfx {
                let copyable = g.config.usage.contains(wgpu::TextureUsages::COPY_SRC);
                if copyable {
                    self.gamma_pass = Some(ac_render::gamma::GammaPass::new(
                        &g.device,
                        crate::play::app::Overlay::target_format(g.config.format),
                    ));
                } else {
                    self.log("prefs: the surface is no copy source — the brightness ramp cannot be drawn");
                }
            }
        }
        self.log(&format!(
            "prefs: Render.ScreenBrightness {brightness} — SetGamma({b}): ramp v(255) = {}",
            ac_render::gamma::ramp(b)[255]
        ));
    }

    /// `Device::ChangePresentation` (§3.10.5) → `Render::RestartRenderingSystem`:
    /// `RestartDevice` → `RestoreLostResources` (no purge) → the three callbacks. The
    /// surface is configured again with the present mode chosen afresh from
    /// `Display.SyncToRefresh` — in a window too, ADR 0005 D5 (retail's windowed arm
    /// ignores it, §3.10.2) — at `Display.Resolution`'s size (item OP4,
    /// [`App::resize_presentation`]) — full screen the display mode of that size (item FS1).
    fn change_presentation(&mut self) {
        let sync = self.pref_shadows.display.sync_to_refresh;
        let mut mode = None;
        if let Some(g) = &mut self.gfx {
            // ADR 0005 D5: `Display.SyncToRefresh` picks the synced present in a window too.
            g.config.present_mode = ac_render::backend::present_mode(
                &g.present_modes,
                ac_render::backend::display_prefs(sync),
            );
            mode = Some(g.config.present_mode);
        }
        // `RestartDevice` → `ResetDevice` at the new size, the three black presents
        // (item OP4, `ui/widgets.md` §4.11.4.1 step 2.3).
        let resized = self.resize_presentation();
        let size = self
            .gfx
            .as_ref()
            .map(|g| (g.config.width, g.config.height))
            .unwrap_or_default();
        self.log(&format!(
            "prefs: Display.* moved — ChangePresentation: {}x{}{}, present {mode:?} (SyncToRefresh {sync}, ADR 0005 D5)",
            size.0,
            size.1,
            if resized { " (resized)" } else { "" }
        ));
        // `RestoreLostResources` + the restore callbacks (`RefreshEvent`: the root re-sized
        // and re-anchored), then, on success, global message 0x0E.
        self.refresh_event();
        self.broadcast_global(0xE, 0);
    }

    /// `SmartBox::set_mid_radius(r)` (§3.10.5.1(d)): `CellManager::Reset` — the landscape
    /// table, the resident cells and the sky objects released, the load position zeroed —
    /// when the load point is outdoors or the current cell sees outside; then
    /// `LScape::SetMidRadius(r)`. A manager that had been blocking re-enters the position
    /// at once; otherwise the next frame's `ChangePosition` takes the full arm and builds
    /// the whole table at the new radius (pass N + 1).
    fn set_mid_radius(&mut self, radius: i32) {
        if self.indoor && !self.scene.seen_outside {
            // `keep_lscape_loaded`: no `release_all`, so `SetMidRadius` refuses; the
            // shadow already holds the new value (§3.10.5.1(d), the spec's own reading).
            self.log(&format!(
                "prefs: Render.LandscapeDrawDistance {radius} — refused (the cell does not see outside)"
            ));
            return;
        }
        let blocking = match self.scene.set_mid_radius(&mut self.dats, radius) {
            Ok(b) => b,
            Err(e) => {
                self.log(&format!("prefs: set_mid_radius({radius}): {e}"));
                false
            }
        };
        // Item SC4 — `world/cells.md` §3.8.1 (a): `LScape::release_all` PARKS every block
        // with its statics; only the blocks the park pushed past the cache's maximum lose
        // theirs (`Destroy`).
        let evicted = self.scene.lscape.take_evicted_statics();
        self.push_block_statics(&evicted, &[]);
        let sky = self.atmos.release_sky();
        self.land_view = None;
        // `load_pos.objcell_id = 0`: the next `ChangePosition` is a full one.
        self.scene_cell = 0;
        self.upload_scene();
        self.log(&format!(
            "prefs: Render.LandscapeDrawDistance {radius} — CellManager::Reset: table released, {sky} sky object(s) destroyed{}",
            if blocking { ", re-entered at once (blocking)" } else { "; rebuilt next frame" }
        ));
        if blocking {
            self.change_position();
        }
    }

    /// `Render::FlushGraphicsResources` (§3.10.5.1(c); **item MM11**, `dat/texture.md` §3.6.1 (j)):
    /// ONE resource list (`ac_render::resources`, `s_Resources`) walked in index order, restarting
    /// at 0 after each success — step 2 purges every resource (every texture's device copy, a
    /// plain DAT texture's CPU texels; every surface marked lost), step 3 restores every lost
    /// surface, each arm storing its scale into `fCurrentTextureScale`: a composite's (handler
    /// 3) stores `FULL_RES` and re-bakes its code at the new `fLandTextureScale`'s edge here; a
    /// palette-shifted surface's (2) stores the environment scale and re-makes its combined
    /// texture at it; a database surface's (1) stores the RGBA scale — its texture is rebuilt
    /// from the DAT at its next draw at the value the walk left. Then the callbacks: detail
    /// texturing reset (nothing drawn, `render/material.md` §3.7c) and `RefreshEvent`. Ours
    /// beside it (OP3's reading of "every resource"): the world's renderers, the tunnel, the dolls
    /// and the UI's surfaces dropped and re-created at their next use.
    fn flush_graphics_resources(&mut self) {
        let t = std::time::Instant::now();
        // A composite no live land cell names has no surface in the list (its unlink is
        // the compose's / the sweep's); none is left stale for the walk.
        let live = &self.scene.textures;
        self.dats.retain_composite_links(|c| live.contains_key(&c));
        // Step 2: `GraphicsResource::PurgeResources`.
        let purged = ac_render::resources::purge_resources();
        // Step 3: `GraphicsResource::RestoreLostResources` — handler 3's re-bake is
        // `TexMerge::RestoreSurface` (`Dats::bake_surface`: `CreateLScapeTexture` stores 0).
        let (dats, scene) = (&mut self.dats, &mut self.scene);
        let mut rebaked = 0;
        let mut failed: Vec<String> = Vec::new();
        let report =
            ac_render::resources::restore_lost_resources(|code| match dats.bake_surface(code) {
                Ok(img) => {
                    scene.textures.insert(code, std::sync::Arc::new(img));
                    rebaked += 1;
                    true
                }
                Err(e) => {
                    failed.push(e);
                    false
                }
            });
        if rebaked > 0 {
            // The device re-uploads the re-baked composites; the compose keeps them.
            scene.textures_gen = dats.composites_rebaked();
        }
        for e in &failed {
            self.log(&format!("prefs: flush re-bake: {e}"));
        }
        let scale = ac_render::material::texture_scale();
        self.rebuild_gpu_world();
        if let Some(g) = &mut self.gfx {
            g.ui.purge();
        }
        self.refresh_event();
        self.log(&format!(
            "prefs: texture detail moved — FlushGraphicsResources in {:.1} ms: {purged} purged, {} surface(s) restored ({rebaked} composite(s) re-baked), fCurrentTextureScale {scale}",
            t.elapsed().as_secs_f64() * 1000.0,
            report.restored
        ));
    }

    /// `UIElementManager::RefreshEvent` (§3.10.5.1(c) callback 3): the root re-sized to
    /// the display, the whole tree marked (`ForceUpdate(7)`), redrawn whole — the retained
    /// draw list (item PF2) is rebuilt, never reused across it.
    fn refresh_event(&mut self) {
        if let Some(g) = &self.gfx {
            let (w, h) = (g.config.width, g.config.height);
            let resized = self.ui.display != (w, h);
            // `UIElement::ResizeTo`'s child cascade runs only when the size changed
            // (`widgets.md` §3.6 "Placed elements on a reset" item 5): a same-size reset (a
            // texture-detail change) moves no window.
            let before = if resized {
                self.windows_before_reset()
            } else {
                Vec::new()
            };
            self.ui.set_display(w, h);
            if resized {
                self.reanchor_windows_on_reset(before);
            }
        }
        let roots: Vec<usize> = (0..self.ui.gameplay.elements.len())
            .filter(|&i| self.ui.gameplay.elements[i].parent.is_none())
            .collect();
        for r in roots {
            self.ui.gameplay.force_update(r, 7);
        }
        self.hud_list_cache = None;
    }

    /// Each window root under the gameplay root with its box and `ChatInterface::ResizeTo`'s
    /// latch (`widgets.md` §4.5.5 item 8: the log's `IsAtVerticalEnd`), read BEFORE the
    /// reset's re-anchor resizes it.
    fn windows_before_reset(&mut self) -> Vec<WindowBefore> {
        let root = self.ui.gameplay_root;
        let kids = self.ui.gameplay.elements[root].children.clone();
        let mut out = Vec::new();
        for w in kids {
            let Some(wid) = self.ui.input.window_id_of(&self.ui.gameplay, w) else {
                continue;
            };
            let latch = self.chat_resize_latch(w);
            out.push((w, wid, self.ui.gameplay.elements[w].rect, latch));
        }
        out
    }

    /// **Items RS3, ANCHOR1 — the display reset reaching every window root** (`ui/panels.md`
    /// §5.3.3 "The windows on a display reset", `widgets.md` §3.6 "Placed elements on a reset",
    /// A·R371): the gameplay root's cascade ([`ac_ui::tree::UiManager::set_display`]) has
    /// re-anchored each window — edges 1–4 from its AUTHORED box, a 0 edge from its current
    /// one, whatever placed it — through the window class's own `MoveTo` (twelve of the
    /// thirteen classes clamp into the parent with the size BEFORE the resize; `gmFloatyChatUI`,
    /// windows 2–5, does not, so a floaty chat window placed past the new display stays there)
    /// and then its `ResizeTo` (the DAT min / max; the SBOX's width floor). What the overrides
    /// add on top: `ChatInterface::ResizeTo`'s scroll-to-end for a log that was at its end
    /// (`widgets.md` §4.5.5 item 8), and the new X / Y / W / H written over the stored placement
    /// ([`App::record_placement`]). The SBOX lands on the full display and the world's viewport
    /// follows its box (`panels.md` §5.3.9).
    fn reanchor_windows_on_reset(&mut self, before: Vec<WindowBefore>) {
        let mut sbox_moved = false;
        for (w, wid, before, latch) in before {
            self.chat_resize_follow(latch);
            self.record_placement(w);
            let after = self.ui.gameplay.elements[w].rect;
            if self.ui.gameplay.elements[w].desc.element_id == crate::play::hud::SMARTBOX_3D
                && after != before
            {
                sbox_moved = true;
            }
            if after != before {
                self.log(&format!(
                    "display reset: window {wid} ({:#010x}) ({}, {}) {}x{} -> ({}, {}) {}x{}",
                    self.ui.gameplay.elements[w].desc.element_id,
                    before.x,
                    before.y,
                    before.w,
                    before.h,
                    after.x,
                    after.y,
                    after.w,
                    after.h
                ));
            }
        }
        if sbox_moved {
            self.note_game_viewport("display reset");
        }
    }

    /// The world's GPU state built afresh under the current texture preferences (new
    /// samplers, uploads at the current scale, every upload shadow of item PF1 fresh), the
    /// scene uploaded again, the tunnel and both dolls re-made at their next use, the
    /// dynamics re-built.
    fn rebuild_gpu_world(&mut self) {
        let tex_prefs = self.render_prefs().texture_prefs();
        let Some(g) = &mut self.gfx else { return };
        match crate::worldframe::WorldGpu::build_with(
            &g.device,
            &g.queue,
            crate::play::app::Overlay::target_format(g.config.format),
            &self.dats,
            &self.scene,
            tex_prefs,
        ) {
            Ok(w) => g.world = w,
            Err(e) => {
                println!("prefs: world renderers: {e}");
                return;
            }
        }
        self.pref_shadows.gpu_texture_key = Some(tex_prefs.key());
        self.tunnel = None;
        for d in [self.doll.as_mut(), self.avatar.as_mut()]
            .into_iter()
            .flatten()
        {
            d.prefs = tex_prefs;
            d.invalidate();
        }
        self.dyn_dirty = true;
        self.upload_scene();
    }

    /// [DERIVED — retail re-reads Texture Filtering at every sampler set and Multiple Pass
    /// Alpha at every `DrawMesh`, rebuilding nothing; this client holds both in built state,
    /// so a change rebuilds it on this frame: one long frame (renderers ~0.2–0.3 s, scenes
    /// ~20–75 ms at the reference stance) where retail has none, and an interior's rooms keep
    /// their compose's routing until their next load.]
    /// What this client bakes that retail reads at its point of use (§3.10.5.1(a) item 4):
    /// `Render.TextureFiltering` (the samplers in each renderer's family) and
    /// `Render.MultiPassAlpha` / the detail windows (a subset's route, decided at
    /// compose). A change rebuilds what holds the old value, on this frame.
    fn follow_baked_preferences(&mut self, p: &RenderPreferences) {
        // `Render.MultiPassAlpha`'s backing value, read by every compose.
        ac_render::material::set_multipass_alpha(p.multipass_alpha);
        let key = p.texture_prefs().key();
        if self.pref_shadows.gpu_texture_key.is_some_and(|k| k != key) {
            let t = std::time::Instant::now();
            self.rebuild_gpu_world();
            self.log(&format!(
                "prefs: Render.TextureFiltering moved — renderers rebuilt in {:.1} ms",
                t.elapsed().as_secs_f64() * 1000.0
            ));
        }
        let routing = (p.multipass_alpha, p.building_detail_textures);
        match self.pref_shadows.composed_routing {
            None => self.pref_shadows.composed_routing = Some(routing),
            Some(r) if r != routing => {
                self.pref_shadows.composed_routing = Some(routing);
                let t = std::time::Instant::now();
                if self.world_up() {
                    let eye = self.player_position();
                    self.scene.cell_regs = self.land.registration();
                    if let Err(e) = self.scene.recompose_all_statics(&mut self.dats, &eye) {
                        self.log(&format!("prefs: recompose: {e}"));
                    }
                }
                self.tunnel = None;
                self.dyn_dirty = true;
                if let Some(g) = &mut self.gfx {
                    g.world.forget_sky();
                }
                self.upload_scene();
                self.log(&format!(
                    "prefs: MultiPassAlpha / detail textures moved — scenes recomposed in {:.1} ms",
                    t.elapsed().as_secs_f64() * 1000.0
                ));
            }
            Some(_) => {}
        }
    }
}

/// One window root before a display reset: its element, its `UI_Chat_WindowID`, its box and
/// `ChatInterface::ResizeTo`'s latch ([`App::chat_resize_latch`]).
type WindowBefore = (usize, u32, ac_ui::Rect, Option<(u32, bool)>);

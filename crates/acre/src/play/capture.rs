//! The picture verbs — `--hud-shot`, `--world-shot`, the portal-space shot and `--frame-timing`
//! (moved out of `acre.rs` at the 2026-09-10 split, see [`super`]).

use crate::play::app::App;
use crate::play::doll::Doll;
use crate::play::hud::{
    SUB_ALLEGIANCE, SUB_ATTRIBUTES, SUB_COMPONENTS, SUB_FELLOWSHIP, SUB_FRIENDS, SUB_MAP,
    SUB_OPT_SETTINGS, SUB_SKILLS, SUB_SPELLBOOK, SUB_SQUELCH, TAB_INVENTORY,
};
use crate::play::net::send;
use crate::play::world::tunnel_light;
use ac_render::convert;
use ac_render::headless::{capture_scene, headless_device, HEADLESS_FORMAT};
use ac_render::statics::StaticsRenderer;
use std::path::Path;
use std::time::{Duration, Instant};

// -------------------------------------------------------------------------------------
// World scene (block-view's load path, rebuilt when the player crosses a seam)
// -------------------------------------------------------------------------------------

/// [`capture_scene`] for the two captures that are ONE object and have no world
/// around them — the paperdoll and the portal-space tunnel.
///
/// It exists so that "no dynamics here" reads as a decision at the call site
/// rather than a `None` someone has to go and justify: retail's paperdoll scene
/// is a bare `CEnvCell` holding the doll clone (`widgets.md` §4.7) and §3.6's
/// tunnel is one Setup at the identity frame, so in both cases there is no cell
/// draw list for an object to be filed in.
pub fn capture_scene_no_dynamics(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    statics: &ac_render::statics::StaticsRenderer,
    width: u32,
    height: u32,
    clear: wgpu::Color,
) -> Result<Vec<u8>, ac_render::headless::HeadlessError> {
    capture_scene(device, queue, statics, None, width, height, clear)
}

/// A `CreatureMode` viewport's pixels (`ui/widgets.md` §4.7): the scene over a transparent clear
/// — retail clears depth only and draws onto the host panel — read back as STRAIGHT alpha
/// ([`ac_render::headless::unpremultiply`]) for the HUD's OVER. `statics` must be a
/// [`ac_render::statics::StaticsRenderer::new_viewport`] renderer (item DE1).
pub fn capture_viewport(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    statics: &ac_render::statics::StaticsRenderer,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, ac_render::headless::HeadlessError> {
    let mut px = capture_scene_no_dynamics(
        device,
        queue,
        statics,
        width,
        height,
        wgpu::Color::TRANSPARENT,
    )?;
    ac_render::headless::unpremultiply(&mut px);
    Ok(px)
}

/// **`--world-shot DIR --world-shot-at LOC [--world-shot-eye LOC]
/// [--world-shot-viewport X,Y,W,H]`** — item V's offline replay: no login, no
/// session, the frame re-planned from a `/loc` through
/// `debugline::offline_frame` and rendered through `WorldGpu::record`, the
/// window's own recording. Writes `world-bare.png`, `world.png` (with
/// `--debug-line`'s lines when the flag is on) and `world.txt`, the sidecar.
///
/// What a screenshot's sidecar command runs. **Substituted:** no dynamics (no
/// session, so no objects, no doors), no HUD, a `HEADLESS_FORMAT` target; the
/// eye is PLACED where the sidecar says the sweep put it.
pub fn offline_world_shot(args: &crate::play::app::Args) -> Result<(), String> {
    use crate::debugline::{self as dl, Loc, OfflinePose, Sidecar};
    let dir = args
        .world_shot
        .clone()
        .ok_or("--world-shot-at needs --world-shot DIR")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let loc = Loc::parse(args.world_shot_at.as_deref().ok_or("--world-shot-at LOC")?)?;
    let eye = args.world_shot_eye.as_deref().map(Loc::parse).transpose()?;
    let (w, h) = (args.width, args.height);
    let pose = OfflinePose {
        loc,
        eye,
        size: (w, h),
        viewport: args.world_shot_viewport,
        draw_distance: args.draw_distance,
        clock: args.world_shot_clock,
    };
    // Item SD2: the store holds a sidecar's `--world-shot-prefs` (else the seeds),
    // with the CLI flags over it — the radius, the lens and the routing alike.
    let render = args.render_preferences()?;
    let mut dats = crate::scene::Dats::open(&args.install)?;
    dats.update_from_preferences(&render);
    let mut land = crate::residency::Landscapes::open_on_shared_store(&args.install)?;
    let f = dl::offline_frame_with(&mut dats, &mut land, &pose, &render)?;
    let lines = vec![
        loc.to_string(),
        dl::camera_line(&f.fields),
        dl::motion_line(&dl::FrameFields::default(), None, None),
    ];
    for l in &lines {
        println!("world-shot (offline): {l}");
    }
    let (device, queue) = headless_device().map_err(|e| e.to_string())?;
    let mut world = crate::worldframe::WorldGpu::build_with(
        &device,
        &queue,
        HEADLESS_FORMAT,
        &dats,
        &f.scene,
        render.texture_prefs(),
    )?;
    world.prepare_atmosphere(&device, &queue, &mut dats, &f.scene, &f.plan)?;
    // Item EXT19: `--world-shot-markers`, through the live frame's own marker pass.
    let markers = args
        .world_shot_markers
        .as_deref()
        .map(crate::markers::parse_spec)
        .transpose()?
        .filter(|m| !m.is_empty());
    let px = match &markers {
        None => world.capture(&device, &queue, &f.plan, w, h),
        Some(m) => {
            let verts = crate::markers::build(&crate::markers::MarkerView::of(&f.plan), (w, h), m);
            println!(
                "world-shot (offline): {} marker line(s), {} point(s), {} vertices",
                m.lines.len(),
                m.points.len(),
                verts.len()
            );
            let mut pass = crate::markers::MarkerPass::new(&device, HEADLESS_FORMAT);
            world
                .capture_with_depth_then(
                    &device,
                    &queue,
                    &f.plan,
                    w,
                    h,
                    false,
                    |enc, view, depth| {
                        pass.record(
                            &device,
                            &queue,
                            enc,
                            view,
                            Some(&depth.view),
                            f.plan.base,
                            (w, h),
                            &verts,
                        );
                    },
                )
                .map(|(px, _)| px)
        }
    }
    .map_err(|e| format!("world-shot (offline): {e}"))?;
    let write = |name: &str, bytes: &[u8]| {
        let p = dir.join(name);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
        println!("wrote {}", p.display());
        Ok::<(), String>(())
    };
    write("world-bare.png", &ac_render::png::encode_rgba(w, h, &px))?;
    let mut shot = px;
    let atlas = if args.debug_line {
        dl::load_font(&mut dats.portal(), dl::FONT)
    } else {
        None
    };
    crate::debugline::apply(
        args.debug_line,
        &mut shot,
        w,
        h,
        atlas.as_ref(),
        &lines,
        (dl::MARGIN, dl::MARGIN),
    );
    write("world.png", &ac_render::png::encode_rgba(w, h, &shot))?;
    let sidecar = Sidecar {
        loc,
        eye: f.fields.eye,
        size: (w, h),
        viewport: pose.viewport.unwrap_or((0, 0, w as i32, h as i32)),
        draw_distance: args.draw_distance,
        indoor: f.plan.indoor,
        seed: f.plan.start_cell,
        clock: pose.clock,
        console_log: crate::play::consolelog::active_path().map(|p| p.display().to_string()),
        render: Some(crate::prefs::Preferences::render_line(&render)),
        // The replay draws no dynamics (no session).
        dynamics: Vec::new(),
    };
    write("world.txt", sidecar.text(&lines).as_bytes())
}

/// `--frame-timing SECS`'s run state. See [`App::tick_frame_timing`].
pub struct FrameTimingRun {
    pub secs: u64,
    /// When the clock started — the first frame with the window up.
    pub started: Option<Instant>,
    /// The Indoor-frame-time row's body measurement: where the SIMULATION has
    /// the player after every `drive` (the sweep's own steps), and where the
    /// DRAWN body was last uploaded to (the pop the eye sees). The two differ
    /// exactly when the draw lags the sim.
    pub sim_body: crate::frametime::BodyTrack,
    pub drawn_body: crate::frametime::BodyTrack,
    /// How many dynamics rebuilds carried the player during the run.
    pub drawn_uploads: u32,
}

impl App {
    /// Headless HUD capture (`--hud-shot DIR`): settle the session so the
    /// live state is populated, then write one PNG per panel state — the
    /// assembled HUD composed over a neutral backdrop (transparent HUD
    /// regions show the ground colour). No window, no GPU: this is exactly
    /// the composed HUD `frame()` blits, for a human eye against retail.
    pub fn capture_hud_shots(&mut self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // The shot is the HUD anchored to `--size` (§3.6): 800×600 for the
        // retail-reference comparison, any other size to check the docking.
        let (sw, sh) = (self.args.width, self.args.height);
        self.ui.set_display(sw, sh);
        let view = self.ui.game_viewport();
        println!(
            "hud-shot display {sw}x{sh}, game view ({},{}) {}x{}",
            view.x, view.y, view.w, view.h
        );
        // The doll is live 3D even in the headless capture: a surface-less
        // device renders it offscreen (the inventory shot needs it).
        if self.doll.is_none() {
            match headless_device() {
                Ok((d, q)) => {
                    let prefs = self.render_prefs().texture_prefs();
                    self.doll = Some(Doll::new(d.clone(), q.clone(), prefs));
                    self.avatar = Some(Doll::new(d, q, prefs));
                }
                Err(e) => println!("doll: no headless device ({e}); the viewport shows the panel"),
            }
        }
        // Settle ~3 s so vitals, the description and nearby objects arrive;
        // then subscribe to the allegiance profile (the Social shots need
        // the `0x0020` answer) and settle again.
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            // One clock read per iteration of this loop too — it is a main
            // loop (`physics/frame.md` §3.4).
            self.latch_clock();
            self.pump_net_unframed()?;
            self.drive_step()?;
            // The camera has to settle too, or the capture keeps `FlyCamera`'s
            // construction pose -- 10 m behind the body and 4 m up, which indoors
            // is through a wall and into the next room. `camera.md` §3.4's
            // smoothing is a per-frame lerp toward the goal, so it needs frames:
            // one call lands part way. This is the production camera path, run on
            // the settle loop that was already here.
            self.update_camera();
            std::thread::sleep(Duration::from_millis(20));
        }
        self.subscribe_allegiance(true);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            self.latch_clock();
            self.pump_net_unframed()?;
            self.drive_step()?;
            self.update_camera();
            std::thread::sleep(Duration::from_millis(20));
        }
        self.load_placements_if_due();
        // Icon provenance for the review (what the wire gave each drawn item).
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        for o in self.session.objects() {
            let mine = o.gid.0 == me;
            let worn = self
                .session
                .inventory()
                .get(o.gid.0)
                .is_some_and(|n| n.weenie.wielder_id == me);
            if mine || worn {
                println!(
                    "icon {} {:?}: icon={:?} underlay={:?} overlay={:?}",
                    if mine { "PLAYER" } else { "worn" },
                    o.name.text(),
                    o.icon_id.map(|d| format!("{d:#010X}")),
                    o.icon_underlay.map(|d| format!("{d:#010X}")),
                    o.icon_overlay.map(|d| format!("{d:#010X}")),
                );
            }
        }
        // The world the transparent HUD sits over. Since the `--world-shot`
        // row that is the real drawn frame both indoors AND outdoors, through
        // the production path; the flat classic ground survives only as the
        // fallback for a capture that could not open a device.
        let bg = [40u8, 50, 65, 255];
        let world = self.capture_world_backdrop(sw, sh);
        // The live allegiance profile behind the Social shots, for the
        // review against the retail reference.
        {
            let m = self.session.allegiance();
            println!(
                "allegiance name={:?} totals(members,vassals)={:?} rank_word={}",
                m.allegiance_name(),
                m.totals(),
                m.rank_word()
            );
            if let Some(t) = m.tree() {
                for n in t.nodes() {
                    println!(
                        "  node {:#x} {:?} rank={} hg={} gender={} cp_cached={} cp_tithed={} online={} patron={:?}",
                        n.id().0,
                        n.data.name.text(),
                        n.rank(),
                        n.data.hg,
                        n.data.gender,
                        n.data.cp_cached,
                        n.data.cp_tithed,
                        n.is_logged_in(),
                        t.patron(n.id()).map(|p| p.0)
                    );
                }
            }
            if let Some(d) = self.session.player_description() {
                println!(
                    "options1={:#x} options2={:#x}",
                    d.module.options, d.module.options2
                );
            }
        }
        let shots: [(&str, Option<u32>); 13] = [
            ("hud-default", None),
            ("hud-inventory-slots", Some(TAB_INVENTORY)),
            ("hud-character-attributes", Some(SUB_ATTRIBUTES)),
            ("hud-character-skills", Some(SUB_SKILLS)),
            ("hud-social-allegiance", Some(SUB_ALLEGIANCE)),
            ("hud-social-fellowship", Some(SUB_FELLOWSHIP)),
            ("hud-social-friends", Some(SUB_FRIENDS)),
            ("hud-social-squelch", Some(SUB_SQUELCH)),
            ("hud-spellbook", Some(SUB_SPELLBOOK)),
            ("hud-spellbook-components", Some(SUB_COMPONENTS)),
            ("hud-inventory", Some(TAB_INVENTORY)),
            ("hud-world", Some(SUB_MAP)),
            ("hud-options", Some(SUB_OPT_SETTINGS)),
        ];
        for (name, view) in shots {
            self.show_view(view);
            // The paperdoll "Slots" box checked for its own shot only.
            self.slots_shown = name == "hud-inventory-slots";
            self.ui.set_slots(self.slots_shown);
            let hud = self.compose_hud()?;
            let mut frame = vec![0u8; hud.len()];
            for (i, (dst, src)) in frame
                .chunks_exact_mut(4)
                .zip(hud.chunks_exact(4))
                .enumerate()
            {
                let under = match &world {
                    Some(w) => [w[i * 4], w[i * 4 + 1], w[i * 4 + 2], 255],
                    None => bg,
                };
                let a = u32::from(src[3]);
                for c in 0..3 {
                    dst[c] =
                        ((u32::from(src[c]) * a + u32::from(under[c]) * (255 - a)) / 255) as u8;
                }
                dst[3] = 255;
            }
            let png = ac_render::png::encode_rgba(sw, sh, &frame);
            let path = dir.join(format!("{name}.png"));
            std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
            let lit = hud.iter().skip(3).step_by(4).filter(|&&a| a != 0).count();
            println!("wrote {} ({lit} HUD px)", path.display());
        }
        for out in self.session.logoff() {
            let _ = send(&self.socket, out.to, &out.datagram);
        }
        Ok(())
    }

    /// **The one capture body**: render the live world at `(w, h)` through
    /// [`acre::worldframe::WorldGpu::record`] — the same function
    /// [`App::redraw`] calls — and hand back tightly packed RGBA rows.
    ///
    /// Both live captures come through here. That is the whole point of the
    /// `--world-shot` row: `--hud-shot`'s backdrop used to build its own
    /// renderers and its own single render pass, so it drew no terrain at all
    /// outdoors, and indoors it skipped `portals.md` §4.3 (g)'s depth-only
    /// clear and (h)'s doorway stamp. Each divergence was found and patched
    /// separately, which is the shape that comes back.
    ///
    /// `tag` names the caller in the log lines, because a run of either verb is
    /// read from its console as much as from its PNG.
    pub fn capture_world_frame(&mut self, w: u32, h: u32, tag: &str) -> Result<Vec<u8>, String> {
        // The dynamics rebuild hangs off the FRAME loop, not off `drive`, and a
        // capture has no frame loop — so it is forced current, exactly as the
        // `--hud-shot` backdrop learnt to do in B.6. Without it the shot draws
        // whatever `dyn_entries` happened to hold, which on a fresh login is
        // nothing at all.
        self.dyn_dirty = true;
        self.rebuild_dynamics_if_due();

        let (device, queue) = match &self.doll {
            // Reuse the doll's device when there is one: `--hud-shot` already
            // opened it for the paperdoll viewport, and a second adapter per
            // run is pure cost.
            Some(d) => (d.device.clone(), d.queue.clone()),
            None => headless_device().map_err(|e| e.to_string())?,
        };
        let mut world = crate::worldframe::WorldGpu::build_with(
            &device,
            &queue,
            HEADLESS_FORMAT,
            &self.dats,
            &self.scene,
            self.render_prefs().texture_prefs(),
        )?;
        // The objects standing in the frame, on THIS capture's device (B.6).
        let indoor_frame = self.scene.indoor.clone();
        let me = self.session.player_id().map(|i| i.0);
        // LT2c: the capture path shares the window's viewer light (§3.2.1(a)) so the
        // world-shot matches the drawn frame — the player's own position (the same
        // `player_position` world.rs feeds the live build).
        let me_pos = self.player_position();
        // Item ST7a: the capture draws the App's records — the same part arrays the
        // window's upload read — in the upload order.
        let built: Vec<u32> = self
            .dyn_entries
            .iter()
            .map(|e| e.gid)
            .filter(|g| self.dyn_records.contains_key(g))
            .collect();
        let gids = crate::scene::upload_order(&built, &self.dyn_entries);
        let built_scene = crate::scene::build_dyn_scene_in(
            &mut self.dats,
            &crate::scene::record_views(&self.dyn_records, &gids),
            &self.dyn_entries,
            indoor_frame.as_ref(),
            Some(&self.scene.buildings),
            me,
            Some(&me_pos),
            &self.scene.object_dyn_lights,
        );
        match built_scene {
            Ok(sc) => {
                world.set_dynamics(&device, &queue, &sc.scene);
                // The player's registration at the body the capture draws
                // (`collision.md` §3.8.1(h)) — the entries carry it from the
                // rebuild above.
                if let Some((o, e)) = me.and_then(|m| {
                    sc.gids
                        .iter()
                        .position(|g| *g == m)
                        .zip(self.dyn_entries.iter().find(|e| e.gid == m))
                }) {
                    world.set_player_cells(o, &e.cells);
                    let kids: Vec<usize> = sc
                        .gids
                        .iter()
                        .enumerate()
                        .filter(|(_, g)| {
                            self.dyn_entries.iter().any(|c| {
                                c.gid == **g && c.attach.is_some_and(|a| a.parent == e.gid)
                            })
                        })
                        .map(|(i, _)| i)
                        .collect();
                    world.set_player_children(&kids);
                }
                // The list is built at the REST pose; a door that has swung
                // is re-posed on this capture's device exactly as the window's
                // is (`pose_doors`), or the picture would show it shut.
                // Item ST7b: the writes run `UpdateParts` on the records.
                let mut records = std::mem::take(&mut self.dyn_records);
                let writes = self.door_pose_writes(
                    |id| sc.gids.iter().position(|x| *x == id),
                    &mut records,
                    false,
                );
                self.dyn_records = records;
                for (id, _, object, parts) in writes {
                    let n = world.pose_dynamic_parts(&queue, object, &parts);
                    if let Some(d) = self.doors.get(id) {
                        println!(
                            "{tag}: door {id:#010x} posed on the capture ({n} item slots, frame \
                             {:.1}, {})",
                            d.frame_number(),
                            if d.command == ac_world::seq::DOOR_ON {
                                "open"
                            } else {
                                "shut"
                            }
                        );
                    }
                }
            }
            Err(e) => println!("{tag}: the objects did not build: {e}"),
        }
        // THE decision set, taken by the same function the window takes it
        // with. `world_plan` needs no `Gfx`, which is exactly what the old
        // `arm_portal_clip` could not manage — it began by returning when there
        // was no window, so every capture drew unclipped and unplanned.
        let plan = self.world_plan_for(w, h);
        self.report_world_shot(
            &plan,
            &crate::scene::record_views(&self.dyn_records, &gids),
            tag,
        );
        world
            .prepare_atmosphere(&device, &queue, &mut self.dats, &self.scene, &plan)
            .map_err(|e| format!("{tag}: {e}"))?;
        world
            .capture(&device, &queue, &plan, w, h)
            .map_err(|e| format!("{tag}: {e}"))
    }

    /// **`--world-shot DIR`** — one picture of the live world, outdoors or
    /// indoors, through the production draw path, with the HUD over it.
    ///
    /// # What it is for
    ///
    /// `--hud-shot` outdoors composes the HUD over a flat fill, and its indoor
    /// backdrop builds no [`ac_render::renderer::TerrainRenderer`] and runs one
    /// render pass — so `portals.md` §4.3's landscape half, (g)'s depth-only
    /// clear and (h)'s doorway stamp were ungated by every live capture this
    /// client could take. B.11's ledger row says so and names this verb as the
    /// fix. So this one renders through
    /// [`acre::worldframe::WorldGpu::record`], which is the same function
    /// [`App::redraw`] calls and the only body in the client that builds a
    /// `WorldPass`.
    ///
    /// # Any location, any character
    ///
    /// Ruled 2026-09-10: Holtburg is not the only testing location; any
    /// location is viable, and sampling more places is
    /// better. Nothing here is pinned to a place: the scene, the
    /// cell and the camera are whatever the session arrived with, and the
    /// indoor/outdoor arm is `App::indoor`'s. Outdoors that means the resident
    /// landblock square, its statics and scenery, the buildings standing in it
    /// and the rooms behind their doorways; indoors it means the cell set the
    /// portal walk reaches. The log names what was in frame so the picture has
    /// a witness beside it rather than being read alone.
    ///
    /// # Declared substitutions
    ///
    /// * **Format.** This runs headless, so the renderers are built for
    ///   `HEADLESS_FORMAT` (`Rgba8Unorm`) rather than a swapchain's
    ///   `Bgra8UnormSrgb`. Board defect 44's hiding place is not closed by this
    ///   picture.
    /// * **The HUD composite is CPU**, as every capture in this client is. The
    ///   3-D half is production's; the blend over it is not.
    /// * **No presented frame**, so nothing here exercises the swapchain.
    pub fn capture_world_shot(&mut self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let (w, h) = (self.args.width, self.args.height);
        self.ui.set_display(w, h);
        // Settle exactly as `--hud-shot` does: the camera's smoothing is a
        // per-frame lerp toward the goal (`camera.md` §3.4), so a capture taken
        // without frames keeps `FlyCamera`'s construction pose — 10 m behind
        // the body and 4 m up, which indoors is through a wall.
        //
        // `--world-shot-orbit DEG` turns the look direction (in the player's
        // frame, `camera.md` §3.3) before the settle, so the lerp carries the
        // SOUGHT eye round the player — into a wall, if one is there — and the
        // picture shows where §3.11's sweep put the drawn one.
        if let Some(deg) = self.args.world_shot_orbit {
            self.cam_set.direction =
                glam::Quat::from_rotation_z(deg.to_radians()) * self.cam_set.direction;
            println!("world-shot: camera orbited {deg}° about the player");
        }
        // Item SD2 (BACKLOG #691): the settle runs `SmartBox::UseTime`'s atmosphere
        // tail after the sweep, as the frame tick does (`render/lighting.md` §3.9) —
        // without it no sky object was ever made and the shot drew no sky — and
        // past the 3 s it waits (to a 10 s deadline) for the first tick with the
        // landscape LOADED (`LScape::loaded_cell_id != 0`, `render/sky.md` §3.12),
        // the one that makes them. A sealed cell never loads one; the deadline
        // says so and the shot is taken.
        let start = Instant::now();
        let mut loaded_tick = false;
        while start.elapsed() < Duration::from_secs(3)
            || (!loaded_tick && start.elapsed() < Duration::from_secs(10))
        {
            self.latch_clock();
            self.pump_net_unframed()?;
            self.drive_step()?;
            self.tick_atmosphere();
            loaded_tick |= self.scene.lscape.load_point().is_some();
            self.update_camera();
            std::thread::sleep(Duration::from_millis(20));
        }
        println!(
            "world-shot: atmosphere {} after {:.1} s",
            if loaded_tick {
                "ticked with the landscape loaded"
            } else {
                "never ticked loaded (a sealed cell draws no sky)"
            },
            start.elapsed().as_secs_f64()
        );
        // The dynamics rebuild hangs off the FRAME loop, not off `drive`, and
        // there is no frame loop here — so it is forced current, exactly as the
        // `--hud-shot` backdrop learnt to do in B.6. Without it the shot would
        // draw whatever `dyn_entries` happened to hold, which on a fresh login
        // is nothing at all.
        let px = self.capture_world_frame(w, h, "world-shot")?;
        let lit = px
            .chunks_exact(4)
            .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
            .count();
        println!(
            "world-shot: {w}x{h}, {lit} non-black px of {} ({:.1}%)",
            w * h,
            100.0 * lit as f64 / f64::from(w * h)
        );
        // The bare frame as well as the composite: a HUD covering a defect is
        // exactly how the outdoor half stayed invisible for a milestone.
        let bare = dir.join("world-bare.png");
        std::fs::write(&bare, ac_render::png::encode_rgba(w, h, &px))
            .map_err(|e| format!("{}: {e}", bare.display()))?;
        println!("wrote {}", bare.display());

        let hud = self.compose_hud()?;
        let mut frame = vec![0u8; hud.len()];
        for (i, (dst, src)) in frame
            .chunks_exact_mut(4)
            .zip(hud.chunks_exact(4))
            .enumerate()
        {
            let a = u32::from(src[3]);
            for c in 0..3 {
                dst[c] =
                    ((u32::from(src[c]) * a + u32::from(px[i * 4 + c]) * (255 - a)) / 255) as u8;
            }
            dst[3] = 255;
        }
        let out = dir.join("world.png");
        std::fs::write(&out, ac_render::png::encode_rgba(w, h, &frame))
            .map_err(|e| format!("{}: {e}", out.display()))?;
        let hud_px = hud.iter().skip(3).step_by(4).filter(|&&a| a != 0).count();
        println!("wrote {} ({hud_px} HUD px)", out.display());
        Ok(())
    }

    /// What was actually in frame — the witness beside the picture.
    ///
    /// A capture whose only evidence is the image cannot tell a working scene
    /// from a stable, empty one; `render-outdoor`'s module docs make the same
    /// point about a blessed reference. So the run names its position, its
    /// cell, the resident set, what the walk drew and every object placed.
    pub fn report_world_shot(
        &self,
        plan: &crate::worldframe::FramePlan,
        instances: &[&crate::scene::DynInstance],
        tag: &str,
    ) {
        let pos = self.body().position();
        let cam = self.cam.frame();
        // The frame is the VIEWER's (`pipeline.md` §3.6), so the line names
        // both cells and which one seeded the walk — the threshold row's
        // measurement: a body in a doorway with the camera outdoors is an
        // OUTDOOR frame, and a camera in the room behind the body walks from
        // the room, not from the doorway.
        println!(
            "{tag}: {} frame — the character at cell {:#010X} ({:.2}, {:.2}, {:.3}); the camera at cell {:#010X} ({:.2}, {:.2}, {:.2}){}",
            if plan.indoor { "INDOOR" } else { "OUTDOOR" },
            self.scene_cell,
            pos.frame.origin.x,
            pos.frame.origin.y,
            pos.frame.origin.z,
            plan.viewer_cell,
            cam.origin[0],
            cam.origin[1],
            cam.origin[2],
            if plan.indoor {
                format!(
                    "; the walk starts from {:#010X}{}",
                    plan.start_cell,
                    if plan.start_cell == plan.viewer_cell {
                        " (the camera's)"
                    } else {
                        " (the character's — the camera's cell is not in the frame's stab set)"
                    }
                )
            } else {
                String::new()
            },
        );
        println!(
            "{tag}: viewport {:?}, landscape {:?}, depth-clear-between {}",
            plan.base, plan.landscape, plan.depth_clear_between,
        );
        if plan.indoor {
            println!(
                "{tag}: the portal walk drew {} of {} resident cells",
                plan.drawn_cells, plan.resident_cells,
            );
        } else {
            println!(
                "{tag}: {} landblocks resident, {} terrain vertices, {} statics, \
                 {} building doorway(s) over {} interior cell(s); the walk drew {} room(s)",
                self.scene.lscape.len(),
                self.scene.terrain_vertex_count(),
                self.scene.statics().count(),
                self.scene.buildings.portals.len(),
                plan.resident_cells,
                plan.drawn_cells,
            );
        }
        // A COUNT cannot tell an NPC from a chair, and this verb's whole claim
        // is about what is standing there — so name them (B.6's finding).
        let me = self.session.player_id().map(|i| i.0).unwrap_or(0);
        println!("{tag}: {} object(s) in the frame", instances.len());
        for e in &self.dyn_entries {
            let known = self.session.objects().find(|o| o.gid.0 == e.gid);
            let name = known
                .map(|o| o.name.text().into_owned())
                .unwrap_or_else(|| "?".into());
            println!(
                "   object {:#010x} {name:?} setup {:#010X} in cell {:#010X} at z {:.4}{}",
                e.gid,
                e.setup,
                e.objcell,
                e.frame.origin[2],
                if e.gid == me { "  (the player)" } else { "" },
            );
            // **The height's provenance, not just the height** — the roadmap
            // row "objects rest at the wrong height". A create's z is a drop
            // height (`messages-inbound.md` §3.7.4 field 4) and the RESTING z
            // arrives afterwards in a `0xF748` carrying `has_contact` (§3.7.6).
            // Printing the create's z beside the count of updates makes "this
            // shard sent no rest position" a printed absence instead of an
            // inference from a picture.
            if let Some(o) = known {
                let created = o
                    .create_pos
                    .map_or("-".into(), |p| format!("{:.4}", p.origin[2]));
                let fmt = |u: Option<(f32, bool)>| {
                    u.map_or("-".into(), |(z, c)| {
                        format!("{z:.4}{}", if c { " has_contact" } else { "" })
                    })
                };
                println!(
                    "      created at z {created}; {} x 0xF748 (first {}, last {})",
                    o.position_updates,
                    fmt(o.first_position_update),
                    fmt(o.last_position_update),
                );
            }
        }
    }

    /// The 3D world behind a `--hud-shot`, rendered headless at the shot size.
    ///
    /// **It is now the same body `--world-shot` uses** and no longer a second
    /// draw path: [`App::capture_world_frame`] renders through
    /// [`acre::worldframe::WorldGpu::record`], which is what [`App::redraw`]
    /// calls. That is the roadmap's `--world-shot` item, and it changes this
    /// verb in two ways worth naming:
    ///
    /// * **outdoors it now draws the world.** Before, `--hud-shot` composed the
    ///   HUD over a flat fill outdoors — this returned `None` unless
    ///   `self.indoor` — so the only outdoor world picture a live run could take
    ///   was `--probe-seam`'s;
    /// * **indoors it now runs `portals.md` §4.3's whole envelope.** It used to
    ///   build one render pass, so (g)'s depth-only clear and (h)'s doorway
    ///   stamp did not happen on it and everything downstream of them was
    ///   ungated by every live capture — which is what B.11's ledger row records
    ///   and names this row as the fix for.
    ///
    /// `None` only when the capture itself failed; the reason is printed.
    ///
    /// **Two substitutions, stated rather than assumed** (`CLAUDE.md`'s rule
    /// that a gate substituting a simpler path proves nothing about the real
    /// one):
    ///
    /// * the 3-D half IS the production path — the same renderers, the same
    ///   shaders, the same recording function — but into a `HEADLESS_FORMAT`
    ///   texture rather than the swapchain, so a format-dependent difference
    ///   would not show here. That is exactly defect 44's hiding place and it is
    ///   still open;
    /// * the HUD is composed and blended on the **CPU**, as every `--hud-shot`
    ///   always has been. Nothing about the HUD's on-screen blend is evidenced
    ///   by this image.
    ///
    /// It is a REVIEW capture and not a gate. The offline gate on the shared
    /// path is `cargo xtask parity world-shot`.
    pub fn capture_world_backdrop(&mut self, w: u32, h: u32) -> Option<Vec<u8>> {
        match self.capture_world_frame(w, h, "world backdrop") {
            Ok(px) => {
                let lit = px
                    .chunks_exact(4)
                    .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0)
                    .count();
                println!(
                    "world backdrop: {w}x{h}, {lit} non-black px of {} ({:.1}%)",
                    w * h,
                    100.0 * lit as f64 / f64::from(w * h)
                );
                Some(px)
            }
            Err(e) => {
                println!("world backdrop: {e}");
                None
            }
        }
    }

    /// `hud-portal-space.png` — the tunnel, for the human eye.
    ///
    /// It is the one shot in the set whose background is not the flat classic
    /// ground: §3.6's scene renders behind the HUD exactly as it does in the
    /// world pass, because retail's portal-space viewport is a panel CHILD and
    /// every other window keeps drawing over it. So this frame answers the
    /// question the eye test is for — what does the tunnel look like, and does
    /// the chat log carry "In Portal Space - Please Wait..." while it is up.
    ///
    /// **The substitution, said where the gate is defined.** The tunnel here is
    /// captured OFFSCREEN through `capture_scene` and the HUD is composed on the
    /// CPU over it; the on-screen client renders the same scene through the same
    /// [`StaticsRenderer`] into the swapchain and lets the HUD pass blend over
    /// it. The scene, the camera, the light and the projection are the same code;
    /// the target and the final blend are not. Everything downstream of that
    /// blend — which is precisely where defect 44 lived for the whole of A1 — is
    /// ungated by this shot.
    pub fn capture_portal_space_shot(&mut self, dir: &Path) {
        if let Err(e) = std::fs::create_dir_all(dir) {
            println!("portal-space shot: {}: {e}", dir.display());
            return;
        }
        let (sw, sh) = (self.args.width, self.args.height);
        self.ui.set_display(sw, sh);
        // Run the ladder into the middle of the tunnel. `TAS_TUNNEL_CONTINUE`
        // is at least 2.0 s long (§3.4's floor), so a second and a half in is
        // always inside it and never inside a fade.
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(1500) {
            self.latch_clock();
            if let Err(e) = self.pump_net_unframed() {
                println!("portal-space shot: net: {e}");
                return;
            }
            self.tick_portal_space();
            std::thread::sleep(Duration::from_millis(16));
        }
        if !self.portal.state().shows_tunnel() {
            println!(
                "portal-space shot: SKIPPED — the ladder is {} and the tunnel is not up",
                self.portal.state().name()
            );
            return;
        }
        let Ok((device, queue)) = headless_device() else {
            println!("portal-space shot: no headless device");
            return;
        };
        let mut model = match crate::tunnel::Tunnel::load(&mut self.dats) {
            Ok(t) => t,
            Err(e) => {
                println!("portal-space shot: {e}");
                return;
            }
        };
        let renderer = StaticsRenderer::new_with(
            &device,
            &queue,
            HEADLESS_FORMAT,
            &model.scene,
            self.render_prefs().texture_prefs(),
        );
        // §3.10's pose at the ladder's own frame number, so the shot shows the
        // tunnel where it actually is rather than at its resting placement.
        let fnum = self.portal.tunnel_frame(self.now());
        model.pose_at(fnum);
        renderer.set_part_transforms(&queue, &model.transforms());
        // Cell 0: `CreatureMode::Render`'s private cell (`camera.md` §3.13.7).
        // §3.3.1: the camera is a ROLL about the look axis, the same body the
        // window uses (`tunnel_camera`).
        let cam = crate::tunnel::tunnel_camera(self.portal.camera_roll_deg()).frame();
        // `portalspace.md` §1.2: the tunnel's lens is the world's, over the
        // element's own aspect.
        let aspect = sw as f32 / sh.max(1) as f32;
        let l = self.lens(aspect);
        let vp = convert::view_to_clip_near(l.fov_y, aspect, l.znear, l.zfar)
            * convert::view_from_world(&cam);
        renderer.set_view_proj(&queue, vp, &tunnel_light(), 0);
        renderer.set_fog(&queue, &self.fog_frame(cam.origin));
        let bg =
            match capture_scene_no_dynamics(&device, &queue, &renderer, sw, sh, wgpu::Color::BLACK)
            {
                Ok(px) => px,
                Err(e) => {
                    println!("portal-space shot: capture: {e}");
                    return;
                }
            };
        let hud = match self.compose_hud() {
            Ok(h) => h,
            Err(e) => {
                println!("portal-space shot: compose: {e}");
                return;
            }
        };
        let mut frame = vec![0u8; hud.len()];
        for (i, (dst, src)) in frame
            .chunks_exact_mut(4)
            .zip(hud.chunks_exact(4))
            .enumerate()
        {
            let a = u32::from(src[3]);
            for c in 0..3 {
                let under = u32::from(bg.get(i * 4 + c).copied().unwrap_or(0));
                dst[c] = ((u32::from(src[c]) * a + under * (255 - a)) / 255) as u8;
            }
            dst[3] = 255;
        }
        let path = dir.join("hud-portal-space.png");
        match std::fs::write(&path, ac_render::png::encode_rgba(sw, sh, &frame)) {
            Ok(()) => println!(
                "wrote {} — ladder {}, camera roll {:.1} deg, tunnel frame {:.0}",
                path.display(),
                self.portal.state().name(),
                self.portal.camera_roll_deg(),
                self.portal.tunnel_frame(self.now())
            ),
            Err(e) => println!("portal-space shot: {}: {e}", path.display()),
        }
    }

    /// One composed HUD frame over the classic ground, as a PNG.
    pub fn write_ui_shot(&mut self, dir: &Path, name: &str) -> Result<(), String> {
        let (sw, sh) = (self.args.width, self.args.height);
        // The selection indicator of the frame this state would plan (§6.9.6, item SI1),
        // placed as its own owner spans through the window's object sync (item PP2).
        let plan = self.selected.is_some().then(|| self.world_plan());
        let hud = self.compose_hud_at(plan.as_ref())?;
        let bg = [40u8, 50, 65, 255];
        let mut frame = vec![0u8; hud.len()];
        for (dst, src) in frame.chunks_exact_mut(4).zip(hud.chunks_exact(4)) {
            let a = u32::from(src[3]);
            for c in 0..3 {
                dst[c] = ((u32::from(src[c]) * a + u32::from(bg[c]) * (255 - a)) / 255) as u8;
            }
            dst[3] = 255;
        }
        let png = ac_render::png::encode_rgba(sw, sh, &frame);
        let path = dir.join(format!("{name}.png"));
        std::fs::write(&path, png).map_err(|e| format!("{}: {e}", path.display()))?;
        println!("wrote {}", path.display());
        Ok(())
    }

    /// **`CaptureScreenshot` (`ui/actions.md` row 130; `ui/framework.md` §3.20) — the
    /// screenshot key.** It arms the shot; the frame takes it (item SHOT1,
    /// [`Self::finish_screenshot`]): §3.20.4's shot is the PRESENTED image — every panel,
    /// meter, chat window, tooltip and 3-D preview that was on screen, nothing hidden and
    /// nothing re-rendered for it. Item DR3: a selected door's device census is taken here,
    /// at the key, beside the debug capture.
    pub fn take_screenshot(&mut self) {
        if self.args.capture {
            if let Some((gid, _)) = self.selected.clone() {
                self.door_slot_census(gid, "screenshot");
            }
        }
        self.screenshot_armed = true;
    }

    /// **Item SHOT1 — the armed shot, off the frame just presented** (`ui/framework.md`
    /// §3.20.4, `GenerateSurfaceFromFrontBuffer`). Run after the frame's submit and
    /// `present`: the W × H back buffer ([`crate::play::resolution::BackBuffer`], item VB2)
    /// still holds exactly what [`crate::play::resolution::BackBuffer::flip`] copied 1:1
    /// into the window — the world (or the portal-space tunnel), the UI with every
    /// Viewport hole's scene drawn in place (paperdoll, examine, creator, barber) and the
    /// `--debug-line` quads when that flag draws them on screen, then the brightness ramp
    /// (ADR 0005 D5, which applies it windowed too) — so one GPU copy of it to a
    /// readback buffer is the picture. §3.20.4's windowed arm takes the window's client
    /// rectangle, so the file is the client size: the back buffer from its top-left, cut
    /// where the client is smaller, black past W × H where it is larger — what `flip`
    /// put on screen. Written two ways (item SD2, ADR 0005 D6):
    ///
    /// * **the player's screenshot, always** — [`Self::save_screenshot`]:
    ///   `acre-ScreenShot%05d.png` in the user folder at retail's next free index
    ///   (§3.20.3), then §3.20.5's confirmation line on success only;
    /// * **item V's debug capture, only under `--capture`** — the same PNG as
    ///   `<user folder>\acre-debug\acre-<unix ms>.png` (item LOGQ1,
    ///   [`crate::userfiles::DEBUG_DIR`]) and beside it `<same name>.txt`,
    ///   the sidecar off `plan`, the frame's own plan; a frame with no plan (the tunnel
    ///   up, no world) writes the player's screenshot alone.
    ///
    /// The readback, the PNG encode and both writes run on the frame thread, as the
    /// screenshot's did before this item.
    pub fn finish_screenshot(&mut self, plan: Option<&crate::worldframe::FramePlan>) {
        if !std::mem::take(&mut self.screenshot_armed) {
            return;
        }
        let Some(g) = self.gfx.as_ref() else {
            self.log("screenshot: no window");
            return;
        };
        let (w, h) = (g.back.texture.width(), g.back.texture.height());
        // §3.20.4's windowed arm: the client rectangle, made at its own size; a zero-width
        // or zero-height one yields nothing (a failed capture is silent, §3.20.5).
        let (cw, ch) = g.back.client();
        if cw == 0 || ch == 0 {
            self.log("screenshot: the client area is empty — not taken");
            return;
        }
        let format = g.back.texture.format();
        let mut px = match ac_render::headless::read_texture(&g.device, &g.queue, &g.back.texture) {
            Ok(p) => p,
            Err(e) => {
                self.log(&format!("screenshot: {e}"));
                return;
            }
        };
        let bgra = matches!(
            format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        for p in px.chunks_exact_mut(4) {
            if bgra {
                p.swap(0, 2);
            }
            // The window shows the frame opaque; its alpha channel is never seen.
            p[3] = 255;
        }
        // The client area shows the back buffer from its top-left, 1:1 (`flip`): rows and
        // columns past the client are not on screen; client area past W x H is the black
        // `flip` clears there.
        let mut shot = vec![0u8; (cw as usize) * (ch as usize) * 4];
        for p in shot.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let (rw, rh) = (w.min(cw) as usize, h.min(ch) as usize);
        for y in 0..rh {
            let src = y * (w as usize) * 4;
            let dst = y * (cw as usize) * 4;
            shot[dst..dst + rw * 4].copy_from_slice(&px[src..src + rw * 4]);
        }
        let png = ac_render::png::encode_rgba(cw, ch, &shot);
        self.save_screenshot(&png);
        if self.args.capture {
            match plan {
                Some(plan) => self.write_debug_capture(plan, (cw, ch), &png),
                None => self.log("capture: no world plan on this frame — no sidecar written"),
            }
        }
    }

    /// `Device::SaveScreenshot` + §3.20.5 (`ui/framework.md`): the folder the
    /// preferences file lives in, the first free `acre-ScreenShot%05d.png` there,
    /// the file — and on success only, the confirmation line at chat type `0x1A`
    /// (and so the spew box's, `panels.md` §6.32 — item SX1). A failed capture is
    /// silent in the chat; the console says why.
    fn save_screenshot(&mut self, png: &[u8]) {
        let host = crate::userfiles::RealHost;
        let Some(dir) = self.args.user_files.as_ref().map(|f| f.dir.clone()) else {
            self.log("screenshot: no user folder — not taken");
            return;
        };
        let Some(path) = crate::userfiles::next_screenshot(&host, &dir) else {
            self.log("screenshot: every index 00000..99999 is taken — not taken");
            return;
        };
        match std::fs::write(&path, png) {
            Ok(()) => {
                self.log(&format!("screenshot: wrote {}", path.display()));
                self.add_text_to_scroll(
                    &format!("Screenshot saved to file '{}'", path.display()),
                    0x1A,
                    0,
                );
            }
            Err(e) => self.log(&format!("screenshot: {}: {e}", path.display())),
        }
    }

    /// **Item V's debug capture** (`--capture`, item SD2): the same picture as
    /// `<user folder>\acre-debug\acre-<unix ms>.png` and its `.txt` sidecar (item
    /// LOGQ1: the one fixed debug folder, beside the console log) — what the capture
    /// workflow, the probes and the offline replay read. No user folder (none was
    /// resolved) = no capture, said once.
    fn write_debug_capture(
        &mut self,
        plan: &crate::worldframe::FramePlan,
        (w, h): (u32, u32),
        png: &[u8],
    ) {
        let lines = self.debug_lines_for(plan);
        let v = self.ui.game_viewport();
        let fields = self.camera_fields(plan);
        let sidecar = crate::debugline::Sidecar {
            loc: self.player_loc(),
            eye: fields.eye,
            size: (w, h),
            viewport: (v.x, v.y, v.w, v.h),
            draw_distance: self.args.draw_distance,
            indoor: plan.indoor,
            seed: plan.start_cell,
            clock: Some(self.now()),
            // CL1: the screenshot names the console it was taken in.
            console_log: crate::play::consolelog::active_path().map(|p| p.display().to_string()),
            render: Some(crate::prefs::Preferences::render_line(&self.render_prefs())),
            dynamics: self.sidecar_dynamics(&fields.eye),
        };
        let Some(dir) = self
            .args
            .user_files
            .as_ref()
            .map(|f| crate::userfiles::debug_dir(&f.dir))
        else {
            self.log("capture: no user folder");
            return;
        };
        let dir = dir.as_path();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = dir.join(format!("acre-{stamp}.png"));
        let txt = path.with_extension("txt");
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&path, png))
            .and_then(|()| std::fs::write(&txt, sidecar.text(&lines)));
        match written {
            Ok(()) => self.log(&format!(
                "capture: wrote {} and {}",
                path.display(),
                txt.display()
            )),
            Err(e) => self.log(&format!("capture: {}: {e}", path.display())),
        }
    }

    /// **Item SD2 (BACKLOG #224 + #416)** — the sidecar's `dynamic:` lines: every
    /// built dynamic standing in a cell the frame's view holds
    /// ([`App::land_cell_in_view`]: `CObjCell::IsInView`, the constant 1 for an
    /// EnvCell), at its drawn `m_position` ([`App::object_m_position`]), nearest the
    /// eye first; then each held child of one of those, by its parent and holding
    /// location.
    fn sidecar_dynamics(
        &self,
        eye: &crate::debugline::Loc,
    ) -> Vec<crate::debugline::SidecarDynamic> {
        use crate::debugline::{DynamicAt, Loc, SidecarDynamic};
        let eye_at = glam::Vec3::from_array(eye.origin);
        let mut free: Vec<SidecarDynamic> = self
            .dyn_entries
            .iter()
            .filter(|e| e.attach.is_none() && self.dyn_records.contains_key(&e.gid))
            .filter_map(|e| {
                let p = self.object_m_position(e.gid)?;
                let cell = p.objcell.raw();
                if !self.land_cell_in_view(cell) {
                    return None;
                }
                let q = p.frame.quat();
                let dist = (ac_types::position::get_block_offset(eye.cell, cell) + p.frame.origin
                    - eye_at)
                    .length();
                Some(SidecarDynamic {
                    gid: e.gid,
                    setup: e.setup,
                    at: DynamicAt::World {
                        dist,
                        at: Loc {
                            cell,
                            origin: p.frame.origin.to_array(),
                            quat: [q.w, q.x, q.y, q.z],
                        },
                    },
                })
            })
            .collect();
        free.sort_by(|a, b| {
            let d = |s: &SidecarDynamic| match s.at {
                DynamicAt::World { dist, .. } => dist,
                DynamicAt::Held { .. } => f32::MAX,
            };
            d(a).total_cmp(&d(b))
        });
        let held: Vec<SidecarDynamic> = self
            .dyn_entries
            .iter()
            .filter(|e| self.dyn_records.contains_key(&e.gid))
            .filter_map(|e| {
                let a = e.attach?;
                free.iter()
                    .any(|f| f.gid == a.parent)
                    .then_some(SidecarDynamic {
                        gid: e.gid,
                        setup: e.setup,
                        at: DynamicAt::Held {
                            parent: a.parent,
                            location: a.location_id,
                        },
                    })
            })
            .collect();
        free.extend(held);
        free
    }

    /// `--frame-timing SECS` — the Frame-cadence row's measurement, driven off
    /// the frame it measures.
    ///
    /// On the first frame with the window up it starts the clock and holds
    /// `CameraRotateLeft` (`camera.md` §3.8: a type-1 held verb — the latch is
    /// set here and integrated by `CameraSet::update` every frame, exactly as a
    /// held numpad key would be), so the camera goal moves every frame and the
    /// lerp chases it at its quantum: the row's "camera motion". When SECS have
    /// elapsed it releases the verb, prints the summary and the capture-cadence
    /// model, and quits — `about_to_wait` does the log-off.
    pub fn tick_frame_timing(&mut self) {
        let Some(run) = self.frame_timing.as_mut() else {
            return;
        };
        let now = self.clock.cur_time();
        let Some(started) = run.started else {
            run.started = Some(Instant::now());
            self.stages.start();
            let _ = self
                .cam_set
                .on_action(now, ac_render::cameraset::CAMERA_ROTATE_LEFT, true);
            println!(
                "frame-timing: {} s of camera orbit at {}x{}, {}",
                run.secs,
                self.gfx.as_ref().map(|g| g.config.width).unwrap_or(0),
                self.gfx.as_ref().map(|g| g.config.height).unwrap_or(0),
                if self.indoor { "indoors" } else { "outdoors" }
            );
            return;
        };
        if started.elapsed() < Duration::from_secs(run.secs) {
            return;
        }
        let _ = self
            .cam_set
            .on_action(now, ac_render::cameraset::CAMERA_ROTATE_LEFT, false);
        self.stages.stop();
        let run = self.frame_timing.take().expect("checked above");
        let frames = &self.stages.frames;
        let summary = crate::frametime::summarize(frames);
        let cadence = crate::frametime::capture_cadence(frames, 60.0);
        println!("frame-timing summary ({} frames, ms):", summary.frames);
        print!("{summary}");
        // The Indoor-frame-time row's question is ON a crossing versus
        // BETWEEN crossings, so the same table is printed for each half.
        let (crossing, between): (Vec<_>, Vec<_>) = frames
            .iter()
            .cloned()
            .partition(|f| f.stages.iter().any(|(n, _)| *n == "scene-load"));
        if !crossing.is_empty() {
            let s = crate::frametime::summarize(&crossing);
            println!("frame-timing ON a cell crossing ({} frames, ms):", s.frames);
            print!("{s}");
            let s = crate::frametime::summarize(&between);
            println!("frame-timing BETWEEN crossings ({} frames, ms):", s.frames);
            print!("{s}");
        }
        println!("frame-timing capture model @60 Hz: {cadence}");
        // FP1 (b): where `hud-owners` went, owner by owner.
        for l in
            crate::play::uiframe::summarize_costs(&std::mem::take(&mut self.ui_cost_frames), 12)
        {
            println!("frame-timing {l}");
        }
        println!(
            "frame-timing body (sim, per sweep):   {}",
            run.sim_body.summary()
        );
        println!(
            "frame-timing body (drawn, per upload): {} — {} dynamics rebuilds carried the player (re-taken on the frame its inputs change, item MO1)",
            run.drawn_body.summary(),
            run.drawn_uploads,
        );
        self.quit = true;
    }
}

//! Block viewer: load one outdoor landblock through ac-world and draw it —
//! terrain + LBI statics, windowed with a free-fly camera, or `--headless`
//! to a PNG with no display. (Named `terrain-view` until C3.3 added statics.)
//!
//! ```text
//! block-view [--block 0x44B4FFFF] [--install <dir>] [--fov-deg 60]
//!            [--zfar 1000] [--size 1280x720] [--headless out.png]
//! ```
//!
//! `--install` defaults to `$AC_INSTALL`; DATs are never bundled (root
//! CLAUDE.md rule 1). The default block is cells.md §6's worked example.

use ac_dat::{Container, RegionDesc};
use ac_render::camera::{FlyCamera, FlyInput};
use ac_render::convert;
use ac_render::headless::{capture_frame, headless_device, HEADLESS_FORMAT};
use ac_render::lighting;
use ac_render::material::load_material;
use ac_render::png;
use ac_render::renderer::{create_depth, draw_frame, TerrainRenderer};
use ac_render::statics::{
    build_statics_scene, SceneParams, SkyParams, StaticsRenderer, StaticsScene,
};
use ac_render::terrain::{build_terrain_gpu, TerrainGpu};
use ac_render::texture::RgbaImage;
use ac_types::DataId;
use ac_world::block::{load_block, LoadedBlock, MeshCache};
use ac_world::lscape::BlockDetail;
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

struct Args {
    install: PathBuf,
    block: u32,
    fov_y: f32,
    zfar: f32,
    width: u32,
    height: u32,
    headless: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        install: PathBuf::new(),
        block: 0x44B4_FFFF,
        fov_y: 60f32.to_radians(),
        zfar: 1000.0,
        width: 1280,
        height: 720,
        headless: None,
    };
    let mut install: Option<PathBuf> = std::env::var_os("AC_INSTALL").map(Into::into);
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut val = || it.next().ok_or(format!("{flag}: missing value"));
        match flag.as_str() {
            "--install" => install = Some(val()?.into()),
            "--block" => {
                let v = val()?;
                let hex = v.trim_start_matches("0x").trim_start_matches("0X");
                a.block = u32::from_str_radix(hex, 16).map_err(|e| format!("--block: {e}"))?;
            }
            "--fov-deg" => {
                a.fov_y = val()?
                    .parse::<f32>()
                    .map_err(|e| format!("--fov-deg: {e}"))?
                    .to_radians()
            }
            "--zfar" => a.zfar = val()?.parse().map_err(|e| format!("--zfar: {e}"))?,
            "--size" => {
                let v = val()?;
                let (w, h) = v.split_once('x').ok_or("--size: want WxH")?;
                a.width = w.parse().map_err(|e| format!("--size: {e}"))?;
                a.height = h.parse().map_err(|e| format!("--size: {e}"))?;
            }
            "--headless" => a.headless = Some(val()?.into()),
            other => return Err(format!("unknown flag {other}")),
        }
    }
    a.install = install.ok_or("set $AC_INSTALL or pass --install")?;
    if !(0.0..std::f32::consts::PI).contains(&a.fov_y) || a.fov_y == 0.0 {
        return Err("--fov-deg: FOV must be in (0, 180)".into());
    }
    Ok(a)
}

/// Everything loaded from the DATs, ready for GPU upload.
struct Scene {
    block: LoadedBlock,
    gpu_mesh: TerrainGpu,
    statics_scene: StaticsScene,
    textures: HashMap<u32, Arc<RgbaImage>>,
}

fn load_scene(args: &Args) -> Result<Scene, String> {
    let mut portal = Container::open(&args.install.join("client_portal.dat"))
        .map_err(|e| format!("client_portal.dat: {e}"))?;
    let mut cell = Container::open(&args.install.join("client_cell_1.dat"))
        .map_err(|e| format!("client_cell_1.dat: {e}"))?;

    let region_did = DataId::new(0x1300_0000);
    let entry = portal
        .lookup(region_did)
        .map_err(|e| e.to_string())?
        .ok_or("portal has no region record 0x13000000")?;
    let bytes = portal.read(&entry).map_err(|e| e.to_string())?;
    let region = RegionDesc::parse(&bytes).map_err(|e| format!("region: {e}"))?;

    let block = load_block(
        &mut cell,
        &mut portal,
        &region,
        DataId::new(args.block),
        &mut MeshCache::new(),
        BlockDetail::FULL,
    )
    .map_err(|e| format!("block 0x{:08X}: {e}", args.block))?;

    let gpu_mesh = build_terrain_gpu(&block.terrain, block.did.raw());
    // The block's static lights, selected by the lighting.md §3.2 law from
    // the viewer's start position (the burn-in reads the same list).
    let cam = initial_camera(&block);
    let lights = lighting::select_static_lights(
        &block.lights,
        &cam.position(),
        lighting::MAX_STATIC_LIGHTS_DEFAULT,
    );
    let params = SceneParams {
        lights: &lights,
        ..Default::default()
    };
    let statics_scene = build_statics_scene(&block.statics, &params, |did| {
        load_material(&mut portal, did)
    })
    .map_err(|e| format!("material: {e}"))?;
    // WL1: one composited surface per cell code (cells.md §3.5), baked at the
    // registered seed of `Render.LandscapeTextureDetail` (2, Medium — a 512²
    // surface, `ui/prefs.md`; `ac_render::texmerge`).
    let mut land_surf =
        ac_render::texmerge::LandSurf::new(ac_render::texmerge::ImageScale::HalfRes);
    let mut textures = HashMap::new();
    for b in &gpu_mesh.batches {
        if let std::collections::hash_map::Entry::Vacant(e) = textures.entry(b.code) {
            let img = land_surf
                .make_new_surface(&mut portal, &region, b.code)
                .map_err(|e| format!("surface code 0x{:08X}: {e}", b.code))?;
            e.insert(Arc::new(img));
        }
    }
    println!(
        "block 0x{:08X}: {} terrain vertices, {} texture batch(es), {} statics ({} unique meshes, {} draw items)",
        args.block,
        gpu_mesh.vertices.len(),
        gpu_mesh.batches.len(),
        block.statics.len(),
        statics_scene.meshes.len(),
        statics_scene.opaque.len() + statics_scene.clip.len() + statics_scene.alpha.len(),
    );
    Ok(Scene {
        block,
        gpu_mesh,
        statics_scene,
        textures,
    })
}

/// Start above the block's centre, looking north and gently down — a
/// `Position` in the block's own space (`camera.md` §3.13).
fn initial_camera(block: &LoadedBlock) -> FlyCamera {
    let zmax = block
        .terrain
        .verts
        .iter()
        .map(|v| v[2])
        .fold(f32::NEG_INFINITY, f32::max);
    let mut cam = FlyCamera::new(block.did.raw(), Vec3::new(96.0, 40.0, zmax + 50.0));
    cam.pitch = -0.5;
    cam
}

/// The frame's world→clip matrix — statics carry their own (baked) model
/// matrices, so they take the view-projection alone.
fn view_proj(args: &Args, cam: &FlyCamera, width: u32, height: u32) -> Mat4 {
    convert::view_to_clip(args.fov_y, width as f32 / height as f32, args.zfar)
        * convert::view_from_world(&cam.frame())
}

fn run_headless(args: &Args, scene: &Scene, out: &PathBuf) -> Result<(), String> {
    let (device, queue) = headless_device().map_err(|e| e.to_string())?;
    let renderer = TerrainRenderer::new(
        &device,
        &queue,
        HEADLESS_FORMAT,
        &scene.gpu_mesh,
        &scene.textures,
    )
    .map_err(|e| e.to_string())?;
    let statics = StaticsRenderer::new(&device, &queue, HEADLESS_FORMAT, &scene.statics_scene);
    let cam = initial_camera(&scene.block);
    let vp = view_proj(args, &cam, args.width, args.height);
    renderer.set_view_proj(&queue, vp, cam.cell);
    statics.set_view_proj(&queue, vp, &SkyParams::default(), cam.cell);
    let rgba = capture_frame(
        &device,
        &queue,
        &renderer,
        Some(&statics),
        None,
        args.width,
        args.height,
    )
    .map_err(|e| e.to_string())?;
    std::fs::write(out, png::encode_rgba(args.width, args.height, &rgba))
        .map_err(|e| format!("{}: {e}", out.display()))?;
    println!("wrote {} ({}x{})", out.display(), args.width, args.height);
    Ok(())
}

// ---- Windowed mode (winit 0.30 ApplicationHandler).

use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowId};

/// GPU state that exists only while a window does.
struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    depth: wgpu::TextureView,
    renderer: TerrainRenderer,
    statics: StaticsRenderer,
}

#[derive(Default)]
struct Keys {
    fwd: bool,
    back: bool,
    left: bool,
    right: bool,
    up: bool,
    down: bool,
    fast: bool,
}

struct App {
    args: Args,
    scene: Scene,
    cam: FlyCamera,
    keys: Keys,
    looking: bool,
    last_tick: Instant,
    gfx: Option<Gfx>,
}

impl App {
    fn init_gfx(&mut self, event_loop: &ActiveEventLoop) -> Result<Gfx, String> {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title(format!("acre terrain 0x{:08X}", self.args.block))
                        .with_inner_size(winit::dpi::PhysicalSize::new(
                            self.args.width,
                            self.args.height,
                        )),
                )
                .map_err(|e| e.to_string())?,
        );
        let instance = ac_render::backend::instance_with_adapter();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| e.to_string())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .map_err(|e| format!("no adapter: {e}"))?;
        let (device, queue) = pollster::block_on(
            adapter.request_device(&ac_render::backend::device_descriptor(&adapter)),
        )
        .map_err(|e| e.to_string())?;
        let size = window.inner_size();
        let config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or("surface unsupported by adapter")?;
        surface.configure(&device, &config);
        let depth = create_depth(&device, config.width, config.height);
        let renderer = TerrainRenderer::new(
            &device,
            &queue,
            config.format,
            &self.scene.gpu_mesh,
            &self.scene.textures,
        )
        .map_err(|e| e.to_string())?;
        let statics =
            StaticsRenderer::new(&device, &queue, config.format, &self.scene.statics_scene);
        Ok(Gfx {
            window,
            surface,
            device,
            queue,
            config,
            depth,
            renderer,
            statics,
        })
    }

    fn tick_and_draw(&mut self) {
        let dt = self.last_tick.elapsed().as_secs_f32().min(0.1);
        self.last_tick = Instant::now();
        let input = FlyInput {
            right: (self.keys.right as i8 - self.keys.left as i8) as f32,
            forward: (self.keys.fwd as i8 - self.keys.back as i8) as f32,
            up: (self.keys.up as i8 - self.keys.down as i8) as f32,
            fast: self.keys.fast,
        };
        self.cam.advance(&input, dt);

        let Some(g) = &self.gfx else { return };
        let vp = view_proj(&self.args, &self.cam, g.config.width, g.config.height);
        g.renderer.set_view_proj(&g.queue, vp, self.cam.cell);
        g.statics
            .set_view_proj(&g.queue, vp, &SkyParams::default(), self.cam.cell);
        let frame = match g.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                g.surface.configure(&g.device, &g.config);
                return;
            }
            Err(e) => {
                eprintln!("surface: {e}");
                return;
            }
        };
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = g.device.create_command_encoder(&Default::default());
        draw_frame(
            &mut encoder,
            &view,
            &g.depth,
            &g.renderer,
            Some(&g.statics),
            None,
        );
        g.queue.submit([encoder.finish()]);
        g.window.pre_present_notify();
        frame.present();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gfx.is_none() {
            match self.init_gfx(event_loop) {
                Ok(g) => self.gfx = Some(g),
                Err(e) => {
                    eprintln!("init: {e}");
                    event_loop.exit();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(g) = &mut self.gfx {
                    g.config.width = size.width.max(1);
                    g.config.height = size.height.max(1);
                    g.surface.configure(&g.device, &g.config);
                    g.depth = create_depth(&g.device, g.config.width, g.config.height);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let down = event.state == ElementState::Pressed;
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::KeyW) => self.keys.fwd = down,
                    PhysicalKey::Code(KeyCode::KeyS) => self.keys.back = down,
                    PhysicalKey::Code(KeyCode::KeyA) => self.keys.left = down,
                    PhysicalKey::Code(KeyCode::KeyD) => self.keys.right = down,
                    PhysicalKey::Code(KeyCode::KeyE) | PhysicalKey::Code(KeyCode::Space) => {
                        self.keys.up = down
                    }
                    PhysicalKey::Code(KeyCode::KeyQ) | PhysicalKey::Code(KeyCode::ControlLeft) => {
                        self.keys.down = down
                    }
                    PhysicalKey::Code(KeyCode::ShiftLeft) => self.keys.fast = down,
                    PhysicalKey::Code(KeyCode::Escape) => event_loop.exit(),
                    _ => {}
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Right,
                state,
                ..
            } => self.looking = state == ElementState::Pressed,
            WindowEvent::RedrawRequested => self.tick_and_draw(),
            _ => {}
        }
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if self.looking {
            if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
                self.cam.look(dx as f32, dy as f32);
            }
        }
    }

    fn about_to_wait(&mut self, _el: &ActiveEventLoop) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let scene = match load_scene(&args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    if let Some(out) = args.headless.clone() {
        if let Err(e) = run_headless(&args, &scene, &out) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    let cam = initial_camera(&scene.block);
    let mut app = App {
        args,
        scene,
        cam,
        keys: Keys::default(),
        looking: false,
        last_tick: Instant::now(),
        gfx: None,
    };
    println!(
        "WASD move, Q/E or Ctrl/Space down/up, Shift fast, hold right mouse to look, Esc quits"
    );
    let event_loop = EventLoop::new().expect("event loop");
    event_loop.run_app(&mut app).expect("event loop run");
}

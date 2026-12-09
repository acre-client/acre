//! Item EXT19 — a host's world markers: lines and points in world space drawn over the 3-D
//! view, after the world and before the HUD (the unbuilt-stated row U201's gap).
//!
//! **Not retail** — `[DERIVED — platform]`, the extension seam's own surface
//! (`docs/adr/0005-deliberate-divergences.md` D9): VTank's route line, drawn by a plugin host
//! through [`crate::ext::Action::SetMarkers`]. The projection is the arithmetic
//! `panels::vivid::bounding_box` already runs for the selection indicator (`ui/panels.md`
//! §6.9.6 step 6): the point taken into the viewer's block (`render/camera.md` §3.13.2's
//! `off`), through the frame's `view_proj`, `w < F_EPSILON` refused, NDC onto the game
//! viewport. A segment is clipped against the near plane (§3.4's `[0, 1]`-depth
//! perspective: clip `z ≥ 0`), so a line with one end behind the camera still draws the
//! part in front.
//!
//! The draw is one alpha-blended pass of screen-space triangles into the frame's target,
//! scissored to the game viewport and DEPTH-TESTED against the world pass's depth (compare
//! `LessEqual`, no writes), so walls and hills hide a marker as they hide anything else.
//! Each vertex carries the depth of its world point pulled [`DEPTH_PULL`] m toward the eye
//! along the view ray (the pull leaves the screen position unchanged), so a route lying on
//! the floor does not z-fight it. Without a depth target the pass draws untested.
//! A line is a quad `width` px across, a point a square holding a round dot, both antialiased by the fragment's distance from the centre line
//! (or centre). The pipeline is made the first time a marker is drawn; with no markers set
//! nothing is built, projected or recorded.

use ac_types::frame::F_EPSILON;
use ac_types::position::Position;
use glam::{Mat4, Vec2, Vec3, Vec4};

use crate::ext::{MarkerLine, MarkerPoint, MarkerPos, MarkerTriangle};

/// The host's current markers (a full replacement per `SetMarkers`).
#[derive(Debug, Clone, Default)]
pub struct Markers {
    pub lines: Vec<MarkerLine>,
    pub points: Vec<MarkerPoint>,
    /// Item EXT33: filled triangles.
    pub triangles: Vec<MarkerTriangle>,
}

impl Markers {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty() && self.points.is_empty() && self.triangles.is_empty()
    }
}

/// `--world-shot-markers SPEC` (offline only, to judge a marker style without a host):
/// items separated by `;`, each
/// `L 0xCELL x y z 0xCELL x y z R G B A WIDTH [ARROW_SPACING_M]` (a line) or
/// `P 0xCELL x y z R G B A SIZE` (a point).
pub fn parse_spec(spec: &str) -> Result<Markers, String> {
    let mut m = Markers::default();
    for item in spec.split(';').map(str::trim).filter(|i| !i.is_empty()) {
        let t: Vec<&str> = item.split_whitespace().collect();
        let cell = |i: usize| -> Result<u32, String> {
            let s = t.get(i).ok_or(format!("markers: {item:?} is short"))?;
            let hex = s.trim_start_matches("0x").trim_start_matches("0X");
            u32::from_str_radix(hex, 16).map_err(|e| format!("markers cell {s:?}: {e}"))
        };
        let num = |i: usize| -> Result<f32, String> {
            let s = t.get(i).ok_or(format!("markers: {item:?} is short"))?;
            s.parse::<f32>()
                .map_err(|e| format!("markers field {s:?}: {e}"))
        };
        let pos = |i: usize| -> Result<MarkerPos, String> {
            Ok(MarkerPos {
                objcell: cell(i)?,
                origin: [num(i + 1)?, num(i + 2)?, num(i + 3)?],
            })
        };
        let rgba = |i: usize| -> Result<[u8; 4], String> {
            Ok([num(i)?, num(i + 1)?, num(i + 2)?, num(i + 3)?].map(|c| c.clamp(0.0, 255.0) as u8))
        };
        match t.first().copied() {
            Some("L") => m.lines.push(MarkerLine {
                from: pos(1)?,
                to: pos(5)?,
                rgba: rgba(9)?,
                width: num(13)?,
                arrows: if t.len() > 14 { Some(num(14)?) } else { None },
            }),
            Some("P") => m.points.push(MarkerPoint {
                at: pos(1)?,
                rgba: rgba(5)?,
                size: num(9)?,
            }),
            _ => return Err(format!("markers: {item:?}: want `L ...` or `P ...`")),
        }
    }
    Ok(m)
}

/// What a projection needs of the frame: `Render::viewer_pos`, the world → clip matrix the
/// world pass drew with (viewer-block space) and the game viewport, px `(x, y, w, h)`.
#[derive(Debug, Clone, Copy)]
pub struct MarkerView<'a> {
    pub viewer: &'a Position,
    pub view_proj: Mat4,
    pub viewport: (f32, f32, f32, f32),
}

impl<'a> MarkerView<'a> {
    /// The frame plan's own: its viewer, its matrix, its clamped game viewport (`base`).
    pub fn of(plan: &'a crate::worldframe::FramePlan) -> MarkerView<'a> {
        let (x, y, w, h) = plan.base;
        MarkerView {
            viewer: &plan.viewer,
            view_proj: plan.view_proj,
            viewport: (x as f32, y as f32, w as f32, h as f32),
        }
    }

    /// The point in the viewer's block space (§3.13.2: the exact block delta, then one add
    /// per component). `None` past the render path's bound (a point the draw distance could
    /// never reach — and one `check_render_coord` would refuse).
    pub fn render_point(&self, p: MarkerPos) -> Option<Vec3> {
        let d = ac_render::space::block_delta(self.viewer.objcell.raw(), p.objcell);
        let v = Vec3::new(d[0] + p.origin[0], d[1] + p.origin[1], d[2] + p.origin[2]);
        let lim = ac_render::space::MAX_RENDER_COORD;
        (v.abs().max_element() <= lim).then_some(v)
    }

    fn clip(&self, v: Vec3) -> Vec4 {
        self.view_proj * v.extend(1.0)
    }

    /// The depth the pass tests a render-space point at: its `z / w` after the
    /// [`DEPTH_PULL`] toward the eye (`Render::viewer_pos`'s origin), clamped to `[0, 1]`.
    pub fn depth(&self, p: Vec3) -> f32 {
        let to = self.viewer.frame.origin - p;
        let d = to.length();
        let q = if d > F_EPSILON {
            p + to / d * DEPTH_PULL.min(d * 0.5)
        } else {
            p
        };
        let c = self.clip(q);
        if c.w < F_EPSILON {
            return 0.0;
        }
        (c.z / c.w).clamp(0.0, 1.0)
    }

    /// Clip space → screen px, the viewport mapping `bounding_box` uses (unquantised).
    fn screen(&self, c: Vec4) -> Vec2 {
        let (vx, vy, vw, vh) = self.viewport;
        let ndc = c.truncate() / c.w;
        Vec2::new(
            vx + (ndc.x * 0.5 + 0.5) * vw,
            vy + (1.0 - (ndc.y * 0.5 + 0.5)) * vh,
        )
    }

    /// World → screen px for one point; `None` behind the camera (`w < F_EPSILON`, §6.9.6
    /// step 6) or out of the render path's range.
    pub fn project(&self, p: MarkerPos) -> Option<[f32; 2]> {
        let c = self.clip(self.render_point(p)?);
        if c.w < F_EPSILON {
            return None;
        }
        Some(self.screen(c).to_array())
    }

    /// A world segment on screen, clipped against the near plane: `None` when it lies wholly
    /// behind it.
    pub fn project_segment(&self, a: MarkerPos, b: MarkerPos) -> Option<([f32; 2], [f32; 2])> {
        let (ca, cb) = clip_segment(
            self.clip(self.render_point(a)?),
            self.clip(self.render_point(b)?),
        )?;
        Some((self.screen(ca).to_array(), self.screen(cb).to_array()))
    }
}

/// How far (m) a marker's depth is pulled toward the eye: a route at the feet's height
/// stays over the ground it lies on without fighting its depth.
pub const DEPTH_PULL: f32 = 0.3;

/// The part `[t0, t1]` of the clip-space segment `a → b` in front of the near plane;
/// `None` when none is.
pub fn clip_range(a: Vec4, b: Vec4) -> Option<(f32, f32)> {
    match (in_front(a), in_front(b)) {
        (true, true) => Some((0.0, 1.0)),
        (false, false) => None,
        (fa, _) => {
            let t = (a.z / (a.z - b.z)).clamp(0.0, 1.0);
            let mut p = a + (b - a) * t;
            p.z = p.z.max(0.0);
            p.w = p.w.max(F_EPSILON);
            if !in_front(p) {
                return None;
            }
            Some(if fa { (0.0, t) } else { (t, 1.0) })
        }
    }
}

/// Is a clip-space point in front of the near plane (and projectable)?
fn in_front(c: Vec4) -> bool {
    c.z >= 0.0 && c.w >= F_EPSILON
}

/// Item EXT33: a render-space polygon cut to the half-space `z(p) >= 0` (Sutherland-Hodgman;
/// `z` is linear in render space, as clip space is).
fn clip_polygon(poly: &[Vec3], z: impl Fn(Vec3) -> f32) -> Vec<Vec3> {
    let mut out = Vec::with_capacity(poly.len() + 2);
    for i in 0..poly.len() {
        let (p, q) = (poly[i], poly[(i + 1) % poly.len()]);
        let (zp, zq) = (z(p), z(q));
        if zp >= 0.0 {
            out.push(p);
        }
        if (zp >= 0.0) != (zq >= 0.0) {
            let t = zp / (zp - zq);
            out.push(p + (q - p) * t);
        }
    }
    out
}

/// A clip-space segment cut to the near plane `z = 0` (§3.4's `[0, 1]` depth): both ends
/// in front = unchanged; both behind = `None`; one behind = that end moved onto the plane.
pub fn clip_segment(a: Vec4, b: Vec4) -> Option<(Vec4, Vec4)> {
    let (t0, t1) = clip_range(a, b)?;
    Some((a + (b - a) * t0, a + (b - a) * t1))
}

/// One vertex of the marker pass: the target position in NDC with the tested depth, the fragment's offset from
/// the line's centre line (or the dot's centre) in px, the half width (radius) px, and the
/// straight-alpha colour.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct MarkerVertex {
    pub pos: [f32; 3],
    pub local: [f32; 2],
    pub radius: f32,
    pub rgba: [f32; 4],
}

/// The most chevrons one segment draws (a long leg at a short spacing).
const MAX_ARROWS: usize = 512;

/// Builds a frame's triangles into a `target`-sized frame (px).
struct Builder {
    target: Vec2,
    out: Vec<MarkerVertex>,
}

impl Builder {
    fn ndc(&self, p: Vec2, depth: f32) -> [f32; 3] {
        [
            p.x / self.target.x * 2.0 - 1.0,
            1.0 - p.y / self.target.y * 2.0,
            depth,
        ]
    }

    fn quad(&mut self, corners: [(Vec2, Vec2, f32); 4], radius: f32, rgba: [f32; 4]) {
        for i in [0, 1, 2, 2, 1, 3] {
            let (p, local, depth) = corners[i];
            self.out.push(MarkerVertex {
                pos: self.ndc(p, depth),
                local: local.to_array(),
                radius,
                rgba,
            });
        }
    }

    /// A line `width` px across, its quad one px wider each side for the antialiased edge;
    /// `za` / `zb` the ends' depths (screen-linear, as `z / w` is).
    fn line(&mut self, (a, za): (Vec2, f32), (b, zb): (Vec2, f32), width: f32, rgba: [f32; 4]) {
        let d = b - a;
        if !d.is_finite() || d.length_squared() < 1e-6 {
            return;
        }
        let dir = d.normalize();
        let n = Vec2::new(-dir.y, dir.x);
        let half = (width * 0.5).max(0.25);
        let e = half + 1.0;
        // Half a pixel past each end, so joined segments meet without a notch.
        let (a, b) = (a - dir * 0.5, b + dir * 0.5);
        self.quad(
            [
                (a + n * e, Vec2::new(e, 0.0), za),
                (a - n * e, Vec2::new(-e, 0.0), za),
                (b + n * e, Vec2::new(e, 0.0), zb),
                (b - n * e, Vec2::new(-e, 0.0), zb),
            ],
            half,
            rgba,
        );
    }

    /// A filled screen triangle: no edge softening (the shader's coverage is 1 at the centre
    /// of a huge radius).
    fn fill(&mut self, v: [(Vec2, f32); 3], rgba: [f32; 4]) {
        if v.iter().any(|(p, _)| !p.is_finite()) {
            return;
        }
        for (p, z) in v {
            self.out.push(MarkerVertex {
                pos: self.ndc(p, z),
                local: [0.0, 0.0],
                radius: 1.0e6,
                rgba,
            });
        }
    }

    /// A round dot `radius` px, in a square one px larger.
    fn dot(&mut self, c: Vec2, z: f32, radius: f32, rgba: [f32; 4]) {
        if !c.is_finite() {
            return;
        }
        let e = radius.max(0.5) + 1.0;
        self.quad(
            [
                (c + Vec2::new(-e, -e), Vec2::new(-e, -e), z),
                (c + Vec2::new(e, -e), Vec2::new(e, -e), z),
                (c + Vec2::new(-e, e), Vec2::new(-e, e), z),
                (c + Vec2::new(e, e), Vec2::new(e, e), z),
            ],
            radius.max(0.5),
            rgba,
        );
    }
}

fn colour(rgba: [u8; 4]) -> [f32; 4] {
    rgba.map(|c| f32::from(c) / 255.0)
}

/// The frame's marker triangles: every line clipped and projected (with its chevrons),
/// every point projected; anything behind the camera or out of range drops out.
pub fn build(view: &MarkerView<'_>, target: (u32, u32), markers: &Markers) -> Vec<MarkerVertex> {
    let mut b = Builder {
        target: Vec2::new(target.0.max(1) as f32, target.1.max(1) as f32),
        out: Vec::new(),
    };
    for l in &markers.lines {
        let rgba = colour(l.rgba);
        let (Some(ra), Some(rb)) = (view.render_point(l.from), view.render_point(l.to)) else {
            continue;
        };
        let Some((t0, t1)) = clip_range(view.clip(ra), view.clip(rb)) else {
            continue;
        };
        // The visible ends in render space: clip space is linear in it, so the cut's `t`
        // names the same point in both.
        let (pa, pb) = (ra + (rb - ra) * t0, ra + (rb - ra) * t1);
        let at = |p: Vec3| {
            let mut c = view.clip(p);
            c.w = c.w.max(F_EPSILON);
            view.screen(c)
        };
        let (sa, sb) = (at(pa), at(pb));
        b.line((sa, view.depth(pa)), (sb, view.depth(pb)), l.width, rgba);
        // Chevrons: every `spacing` m along the world segment, pointing from `from` to `to`
        // on screen; one closer than three of its sizes to the last drawn is left out, so a
        // far leg does not smear into a band.
        let Some(spacing) = l.arrows.filter(|s| s.is_finite() && *s > 0.0) else {
            continue;
        };
        let spacing = spacing.max(0.25);
        let len = (rb - ra).length();
        let sd = sb - sa;
        if len < spacing * 0.5 || sd.length_squared() < 1e-6 {
            continue;
        }
        let dir = sd.normalize();
        let n = Vec2::new(-dir.y, dir.x);
        let h = 2.5 + l.width * 1.25;
        let mut last: Option<Vec2> = None;
        let count = ((len / spacing).floor() as usize).clamp(1, MAX_ARROWS);
        for i in 0..count {
            let t = ((i as f32 + 0.5) * spacing / len).min(1.0);
            let p = ra + (rb - ra) * t;
            let c = view.clip(p);
            if !in_front(c) {
                continue;
            }
            let s = view.screen(c);
            let z = view.depth(p);
            if last.is_some_and(|p| p.distance(s) < h * 3.0) {
                continue;
            }
            last = Some(s);
            let tip = s + dir * h * 0.6;
            b.line((s - dir * h * 0.6 + n * h, z), (tip, z), l.width, rgba);
            b.line((s - dir * h * 0.6 - n * h, z), (tip, z), l.width, rgba);
        }
    }
    // Item EXT33: filled triangles, each cut to the near plane (`z = 0` in clip space, linear in
    // render space) and fanned. [DERIVED — host seam: EXT33, RynthCore's Nav3DAddTriangle fill;
    // no retail path draws a host triangle.]
    for t in &markers.triangles {
        let rgba = colour(t.rgba);
        let (Some(pa), Some(pb), Some(pc)) = (
            view.render_point(t.a),
            view.render_point(t.b),
            view.render_point(t.c),
        ) else {
            continue;
        };
        let poly = clip_polygon(&[pa, pb, pc], |p| view.clip(p).z);
        if poly.len() < 3 {
            continue;
        }
        let at = |p: Vec3| {
            let mut c = view.clip(p);
            c.w = c.w.max(F_EPSILON);
            (view.screen(c), view.depth(p))
        };
        let first = at(poly[0]);
        for w in poly[1..].windows(2) {
            b.fill([first, at(w[0]), at(w[1])], rgba);
        }
    }
    for p in &markers.points {
        let Some(r) = view.render_point(p.at) else {
            continue;
        };
        if let Some(s) = view.project(p.at) {
            b.dot(Vec2::from(s), view.depth(r), p.size * 0.5, colour(p.rgba));
        }
    }
    b.out
}

const SHADER: &str = r#"
struct VIn {
  @location(0) pos: vec3f,
  @location(1) local: vec2f,
  @location(2) radius: f32,
  @location(3) rgba: vec4f,
}
struct VOut {
  @builtin(position) pos: vec4f,
  @location(0) local: vec2f,
  @location(1) radius: f32,
  @location(2) rgba: vec4f,
}
@vertex fn vs(v: VIn) -> VOut {
  var o: VOut;
  o.pos = vec4f(v.pos, 1.0);
  o.local = v.local;
  o.radius = v.radius;
  o.rgba = v.rgba;
  return o;
}
@fragment fn fs(i: VOut) -> @location(0) vec4f {
  // Coverage off the distance from the centre line / centre: one px of soft edge.
  let a = clamp(i.radius + 0.5 - length(i.local), 0.0, 1.0);
  return vec4f(i.rgba.rgb, i.rgba.a * a);
}
"#;

/// The marker pass's device objects: the pipeline and a vertex buffer grown on demand.
pub struct MarkerPass {
    pipeline: wgpu::RenderPipeline,
    /// The same, depth-tested against the world pass's depth target.
    pipeline_depth: wgpu::RenderPipeline,
    buf: Option<(wgpu::Buffer, u64)>,
}

impl MarkerPass {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> MarkerPass {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ext-markers"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ext-markers"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let make = |depth: Option<wgpu::DepthStencilState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("ext-markers"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<MarkerVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![
                            0 => Float32x3, 1 => Float32x2, 2 => Float32, 3 => Float32x4
                        ],
                    }],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: Default::default(),
                depth_stencil: depth,
                multisample: Default::default(),
                multiview: None,
                cache: None,
            })
        };
        MarkerPass {
            pipeline: make(None),
            // Tested against the world's depth, never written.
            pipeline_depth: make(Some(wgpu::DepthStencilState {
                format: ac_render::renderer::DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: Default::default(),
                bias: Default::default(),
            })),
            buf: None,
        }
    }

    /// One pass over `view` (loaded, not cleared), scissored to the game viewport `base`
    /// (px `x, y, w, h`) inside a `target`-sized frame, tested against `depth` (the world
    /// pass's depth target, loaded) when there is one. Nothing is recorded for no vertices.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        depth: Option<&wgpu::TextureView>,
        base: (u32, u32, u32, u32),
        target: (u32, u32),
        verts: &[MarkerVertex],
    ) {
        let (x, y) = (base.0.min(target.0), base.1.min(target.1));
        let w = base.2.min(target.0 - x);
        let h = base.3.min(target.1 - y);
        if verts.is_empty() || w == 0 || h == 0 {
            return;
        }
        let bytes: &[u8] = bytemuck::cast_slice(verts);
        let need = bytes.len() as u64;
        if !self.buf.as_ref().is_some_and(|(_, cap)| *cap >= need) {
            let cap = need.next_power_of_two().max(4096);
            let b = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ext-markers"),
                size: cap,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.buf = Some((b, cap));
        }
        let Some((buf, _)) = &self.buf else { return };
        queue.write_buffer(buf, 0, bytes);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ext-markers"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: depth.map(|d| wgpu::RenderPassDepthStencilAttachment {
                view: d,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_scissor_rect(x, y, w, h);
        pass.set_pipeline(if depth.is_some() {
            &self.pipeline_depth
        } else {
            &self.pipeline
        });
        pass.set_vertex_buffer(0, buf.slice(0..need));
        pass.draw(0..verts.len() as u32, 0..1);
    }
}

//! The UI's surface objects as GPU quads — `ui/widgets.md` §3.1 / §3.1.1, ADR 0013 (C1).
//!
//! Every surface owner (a root, or an element authoring `0xCD` ≠ 0) keeps a RETAINED
//! surface: here, one texture. A frame redraws only the owner's dirty rects into it
//! (`ac_ui::draw::raster_owner_rect`, uploaded by [`UiQuads::upload`]) and then draws
//! EVERY owner's quad, in walk order (§3.1 step 1 / §3.1.5 step 2: the quad is re-linked
//! and composited every frame, marked or not).
//!
//! **The blend, §3.1.1 item 4.** Layer blend SRCALPHA / INVSRCALPHA; stage 0 colour and
//! alpha = `MODULATE(TEXTURE, TFACTOR)`, `TFACTOR` = `trunc(o·255)` alpha over white. So a
//! texel `S` lands as `α = S.a · T / 255`, `out = S.rgb · α + W · (1 − α)` — the shader
//! passes `S.rgb` and `S.a · T/255` into the ALPHA_BLENDING state. One texel = one screen
//! pixel, unfiltered (§3.1: filtering is on only when the object's size differs from its
//! surface, which a mode-3 owner never does).
//!
//! **The surface's size, §3.1.4.** A mode-3 owner's surface is its box. A resize that is
//! STRICTLY smaller than the texture on both axes keeps the texture (only the physical
//! size changes — the quad samples the sub-rect); any other recreates it. The whole new
//! surface is marked either way (`ForceUpdate(1)`). A recreated surface starts cleared to
//! `0x00000000`; one resized in place keeps its pixels, and the whole redraw lands over
//! them (item ERASE1, `widgets.md` §3.2.4 (1) 5 / CLIENT 2–3).

//!
//! **The device buffers, item MM6** (`world/memory.md` S11.1 D2 / D3, §3.6 M10): each owner has
//! ONE 4-vertex quad buffer — `x, y = ±0.5`, `uv` to the used fraction of its texture — made at
//! the surface's first draw and replaced on a resize ([`UiQuads::commit`]); ONE 6-index buffer
//! `{0, 2, 1, 1, 2, 3}`, made with the renderer, serves every quad. The quad's screen box and
//! its `TFACTOR` are the draw's own (retail's `SetTransform` and render state): THIS frame's
//! placements, one upload sized to the frame's quads.

use std::collections::{HashMap, HashSet};

use ac_ui::draw::Rect;
use wgpu::util::DeviceExt;

/// An owner's identity across frames: which tree it lives in (the gameplay HUD, a
/// dialog, the tooltip, a drag ghost), its index there, and its element id.
pub type OwnerKey = (u32, usize, u32);

/// The tree tags.
pub const TREE_GAMEPLAY: u32 = 0;
pub const TREE_TOOLTIP: u32 = 1;
pub const TREE_DRAG_GHOST: u32 = 2;
pub const TREE_DEBUG_LINE: u32 = 3;
pub const TREE_SPELL_GHOST: u32 = 4;
/// The talk-focus menu's popup ROOT (`widgets.md` §4.9, item CT2).
pub const TREE_TALK_FOCUS: u32 = 5;
/// The front end's one screen tree (character screen, creation, intro, data patch).
pub const TREE_FRONT: u32 = 10;
/// A dialog's tag is this plus its queue position.
pub const TREE_DIALOG: u32 = 100;

struct OwnerTex {
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
    /// **Item UT2** — the same texture under the LINEAR sampler: `UpdateTransform`'s
    /// `SetMaterialFiltering(1)` when the quad's size is not the surface's (`widgets.md`
    /// §3.1, §3.1.6 (b) — a stretched owner is drawn filtered).
    bind_linear: wgpu::BindGroup,
    /// **Item UT2** — the texture under the REPEAT sampler: a tiled object's quad
    /// (`m_bTile`, `widgets.md` §3.1.6 (a): UV at the box/surface ratio, WRAP).
    bind_tile: wgpu::BindGroup,
    /// Whether this frame's [`UiQuads::place`] tiled the quad.
    tiled: std::cell::Cell<bool>,
    /// Whether this frame's [`UiQuads::place`] stretched the quad (filtering on).
    filtered: std::cell::Cell<bool>,
    /// **Item MM6 — S11.1 D2: the owner's quad vertex buffer** (4 × [`QuadVertex`]), made at
    /// the surface's first draw ([`UiQuads::commit`]), `None` until then and after a resize.
    quad: Option<wgpu::Buffer>,
    /// The texture coordinates `quad` holds (refilled when they change).
    quad_uv: [f32; 2],
    /// The texture's allocated size.
    tex: (u32, u32),
    /// The surface's physical size (≤ `tex`).
    phys: (u32, u32),
    /// **Item ERASE1 — the local blit target** (`world/memory.md` S12 (e) / M9: a UI owner
    /// keeps a CPU surface beside its device texture): the surface's pixels, RGBA at `tex`'s
    /// stride, filled whole with `0x00000000` when made (`MakeUIObject`, `widgets.md`
    /// §3.2.4 (1) 5) and kept by an in-place resize. A redrawn rect starts from these
    /// (§3.2.4 CLIENT 3); [`UiQuads::upload`] writes them and the texture together.
    pixels: std::cell::RefCell<Vec<u8>>,
    /// The last [`UiQuads::place`]: the screen box `[x0, y0, x1, y1]` (clip space), the
    /// texture coordinates `[u, v]` and `TFACTOR`'s alpha. `None` for a new surface.
    placed: std::cell::Cell<Option<[f32; 8]>>,
}

/// **Item MM6** — one vertex of an owner's quad (S11.1 D2: FVF 0x102, XYZ + TEX1, 20 bytes).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadVertex {
    pos: [f32; 3],
    uv: [f32; 2],
}

/// **Item MM6 — S11.1 D3**: the one UI quad index buffer's indices.
const QUAD_INDICES: [u16; 6] = [0, 2, 1, 1, 2, 3];

/// Item MM6: an owner's four corners — `x, y = ±0.5`, `uv` to `(u, v)` — in the order
/// [`QUAD_INDICES`] draws as the two triangles the quad always drew.
fn quad_vertices(uv: [f32; 2]) -> [QuadVertex; 4] {
    let [u, v] = uv;
    [
        QuadVertex {
            pos: [-0.5, -0.5, 0.0],
            uv: [0.0, 0.0],
        },
        QuadVertex {
            pos: [-0.5, 0.5, 0.0],
            uv: [0.0, v],
        },
        QuadVertex {
            pos: [0.5, -0.5, 0.0],
            uv: [u, 0.0],
        },
        QuadVertex {
            pos: [0.5, 0.5, 0.0],
            uv: [u, v],
        },
    ]
}

/// One object of this frame, in draw order: a surface's quad, or a Viewport's hole.
enum Placed {
    Quad(OwnerKey),
    /// A `UIViewportObject` (`ui/widgets.md` §4.7): no surface; its scene is drawn into the
    /// frame here, at the element's screen box (item DV1).
    Hole {
        element: u32,
        rect: Rect,
    },
}

/// A run of this frame's composite list, in order (item DV1): a stretch of quads one pass
/// draws ([`UiQuads::draw_range`]), or a Viewport's hole the caller draws its scene into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiSegment {
    Quads(std::ops::Range<usize>),
    Hole { element: u32, rect: Rect },
}

pub struct UiQuads {
    pipeline: wgpu::RenderPipeline,
    /// Item UIFRAME1: [`Self::pipeline`] for the pass that carries a hole's depth target.
    pipeline_depth: wgpu::RenderPipeline,
    /// Item UIFRAME1: a later hole's in-pass depth-only clear.
    depth_clear: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    /// Item MM6: the frame placements' group layout.
    frame_layout: wgpu::BindGroupLayout,
    /// **Item MM6 — S11.1 D3**: the one quad index buffer, `{0, 2, 1, 1, 2, 3}`, made here.
    indices: wgpu::Buffer,
    /// **Item MM6** — THIS frame's placements, one per [`Self::order`] entry (the draw's
    /// instance), made by [`Self::commit`] at exactly the frame's count.
    frame: Option<wgpu::BindGroup>,
    /// **Item UIFRAME1** — the placement buffer the frame group binds and the entries it
    /// holds: refilled in place while the frame's count fits (`write_buffer`), made anew only
    /// when it grows; `placed` is what it holds, so an unchanged frame writes nothing.
    frame_buf: Option<(wgpu::Buffer, usize)>,
    frame_placed: Vec<[f32; 8]>,
    /// **Item UIFRAME1** — each tree's owner layout, at the list generation it was laid out
    /// from ([`crate::play::uiframe::draw_owners`]).
    pub layouts: HashMap<u32, crate::play::uiframe::TreeLayout>,
    sampler: wgpu::Sampler,
    sampler_linear: wgpu::Sampler,
    sampler_tile: wgpu::Sampler,
    owners: HashMap<OwnerKey, OwnerTex>,
    order: Vec<Placed>,
    max_dim: u32,
}

impl UiQuads {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> UiQuads {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui-quads"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
struct Q { rect: vec4f, uv: vec4f }
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
// Item MM6: this frame's placements; a quad's own is `qs[instance]`.
@group(1) @binding(0) var<storage, read> qs: array<Q>;
struct VOut {
  @builtin(position) pos: vec4f,
  @location(0) uv: vec2f,
  @location(1) @interpolate(flat) factor: f32,
}
// Item MM6: the owner's quad buffer (x, y = ±0.5, uv to the used fraction, S11.1 D2).
@vertex fn vs(@location(0) p: vec3f, @location(1) uv: vec2f, @builtin(instance_index) i: u32) -> VOut {
  let q = qs[i];
  let c = p.xy + vec2f(0.5, 0.5);
  var out: VOut;
  out.pos = vec4f(mix(q.rect.x, q.rect.z, c.x), mix(q.rect.y, q.rect.w, c.y), 0.0, 1.0);
  out.uv = uv;
  out.factor = q.uv.z;
  return out;
}
@fragment fn fs(in: VOut) -> @location(0) vec4f {
  let c = textureSample(t, s, in.uv);
  // MODULATE(TEXTURE, TFACTOR): TFACTOR is white with alpha T/255 (widgets.md §3.1.1).
  return vec4f(c.rgb, c.a * in.factor);
}
"#
                .into(),
            ),
        });
        // One texel = one pixel, unfiltered (§3.1).
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        // Item UT2: a stretched quad is filtered (`widgets.md` §3.1.6 (b)).
        let sampler_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // Item UT2: a tiled object's quad wraps, filtered when the ratio is not 1 (§3.1.6 (a)).
        let sampler_tile = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui-quads"),
            entries: &[
                ac_render::renderer::TEXTURE_SAMPLER_ENTRIES[0],
                ac_render::renderer::TEXTURE_SAMPLER_ENTRIES[1],
            ],
        });
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui-quads-frame"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui-quads"),
            bind_group_layouts: &[&layout, &frame_layout],
            push_constant_ranges: &[],
        });
        let quads = |depth: Option<wgpu::DepthStencilState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("ui-quads"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<QuadVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2],
                    }],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        // SRCALPHA / INVSRCALPHA (§3.1.1 item 4).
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
        let pipeline = quads(None);
        // Item UIFRAME1: the same quads in the composite pass that carries a hole's depth
        // target — no depth test, no depth write.
        let pipeline_depth = quads(Some(wgpu::DepthStencilState {
            format: ac_render::renderer::DEPTH_FORMAT,
            depth_write_enabled: false,
            depth_compare: wgpu::CompareFunction::Always,
            stencil: Default::default(),
            bias: Default::default(),
        }));
        // Item UIFRAME1: a later hole's depth-only clear inside the one pass — a triangle over
        // the viewport writing the clear depth, no colour. [DERIVED — platform: wgpu has no
        // in-pass `Clear`.]
        let clear_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ui-depth-clear"),
            source: wgpu::ShaderSource::Wgsl(
                format!(
                    "@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {{
  let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
  return vec4f(p, {:?}, 1.0);
}}
@fragment fn fs() {{}}
",
                    ac_render::renderer::DEPTH_CLEAR
                )
                .into(),
            ),
        });
        let empty_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ui-depth-clear"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let depth_clear = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ui-depth-clear"),
            layout: Some(&empty_layout),
            vertex: wgpu::VertexState {
                module: &clear_shader,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &clear_shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
                compilation_options: Default::default(),
            }),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: ac_render::renderer::DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        // Item MM6 — S11.1 D3: `RenderUI::CreateUISurfaceIndexBuffer`, at the renderer's start.
        let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ui-quad-indices"),
            contents: bytemuck::cast_slice(&QUAD_INDICES),
            usage: wgpu::BufferUsages::INDEX,
        });
        UiQuads {
            pipeline,
            pipeline_depth,
            depth_clear,
            layout,
            frame_layout,
            indices,
            frame: None,
            frame_buf: None,
            frame_placed: Vec::new(),
            layouts: HashMap::new(),
            sampler,
            sampler_linear,
            sampler_tile,
            owners: HashMap::new(),
            order: Vec::new(),
            max_dim: device.limits().max_texture_dimension_2d.max(1),
        }
    }

    /// Item OP3 — `GraphicsResource::PurgeResources` over the UI's surfaces
    /// (`render/pipeline.md` §3.10.5.1(c)): every surface dropped; the next
    /// [`Self::begin_frame`] re-creates each and answers it as new (drawn whole).
    pub fn purge(&mut self) {
        self.owners.clear();
        self.layouts.clear();
    }

    /// This frame's owners, in walk order, with their physical sizes. Makes a surface for
    /// an owner that has none, resizes one whose size changed (§3.1.4), and releases
    /// every surface whose owner is not listed (§3.1.5: a hidden owner's surface is
    /// destroyed). An owner in `holes` is a Viewport drawn live (§4.7): it gets no surface,
    /// only its place in the order, at its screen box. Answers the owners whose surface is
    /// NEW or was RECREATED — each must be drawn whole, as `SetUIObject` / `ForceUpdate(1)`
    /// mark it.
    pub fn begin_frame(
        &mut self,
        device: &wgpu::Device,
        owners: &[(OwnerKey, (u32, u32))],
        holes: &HashMap<OwnerKey, Rect>,
    ) -> HashSet<OwnerKey> {
        let live: HashSet<OwnerKey> = owners
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| !holes.contains_key(k))
            .collect();
        self.owners.retain(|k, _| live.contains(k));
        self.order.clear();
        let mut fresh = HashSet::new();
        for &(key, (w, h)) in owners {
            if let Some(&rect) = holes.get(&key) {
                self.order.push(Placed::Hole {
                    element: key.2,
                    rect,
                });
                continue;
            }
            let phys = (w.clamp(1, self.max_dim), h.clamp(1, self.max_dim));
            let recreate = match self.owners.get_mut(&key) {
                None => true,
                Some(o) if o.phys == phys => false,
                // §3.1.4: strictly smaller on both axes keeps the texture.
                Some(o) if phys.0 < o.tex.0 && phys.1 < o.tex.1 => {
                    o.phys = phys;
                    // Item MM6 — S11.1 D2: a resize replaces the quad buffer.
                    o.quad = None;
                    fresh.insert(key);
                    false
                }
                Some(_) => true,
            };
            if recreate {
                let o = self.make(device, phys);
                self.owners.insert(key, o);
                fresh.insert(key);
            }
            self.order.push(Placed::Quad(key));
        }
        fresh
    }

    /// This frame's composite list as runs (item DV1): the quads between holes, and each
    /// hole at its walk position. With no hole it is one run of every quad.
    pub fn segments(&self) -> Vec<UiSegment> {
        let mut out = Vec::new();
        let mut start = 0;
        for (i, p) in self.order.iter().enumerate() {
            if let Placed::Hole { element, rect } = p {
                if start < i {
                    out.push(UiSegment::Quads(start..i));
                }
                out.push(UiSegment::Hole {
                    element: *element,
                    rect: *rect,
                });
                start = i + 1;
            }
        }
        if start < self.order.len() {
            out.push(UiSegment::Quads(start..self.order.len()));
        }
        out
    }

    fn make(&self, device: &wgpu::Device, phys: (u32, u32)) -> OwnerTex {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui-surface"),
            size: wgpu::Extent3d {
                width: phys.0,
                height: phys.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // The composed bytes are display-referred, as the one-plane overlay's are
            // (`Overlay::new`'s note, board defect 44) — never an sRGB format.
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui-quad"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let bind_linear = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui-quad-linear"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_linear),
                },
            ],
        });
        let bind_tile = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui-quad-tile"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_tile),
                },
            ],
        });
        OwnerTex {
            texture,
            bind,
            bind_linear,
            bind_tile,
            tiled: std::cell::Cell::new(false),
            filtered: std::cell::Cell::new(false),
            quad: None,
            quad_uv: [0.0, 0.0],
            tex: phys,
            phys,
            pixels: std::cell::RefCell::new(vec![0u8; (phys.0 * phys.1 * 4) as usize]),
            placed: std::cell::Cell::new(None),
        }
    }

    /// **Item ERASE1** — `MakeUIObject`'s whole fill (`widgets.md` §3.2.4 (1) 5) on a surface
    /// this frame kept: owner `key`'s local pixels set to `0x00000000`. Its tree marked it
    /// whole, so the texture is rewritten from them this frame.
    pub fn clear_local(&self, key: OwnerKey) {
        if let Some(o) = self.owners.get(&key) {
            o.pixels.borrow_mut().fill(0);
        }
    }

    /// **Item ERASE1** — the pixels owner `key`'s surface holds under `rect` (its surface
    /// pixels), `rect.w × rect.h` RGBA, top-down: what a redrawn rect starts from
    /// (`widgets.md` §3.2.4 CLIENT 3). Outside the physical surface reads `0x00000000`;
    /// an owner with no surface answers an empty buffer.
    pub fn retained(&self, key: OwnerKey, rect: Rect) -> Vec<u8> {
        let Some(o) = self.owners.get(&key) else {
            return Vec::new();
        };
        let (w, h) = (rect.w.max(0), rect.h.max(0));
        let mut out = vec![0u8; (w * h * 4) as usize];
        let (pw, ph, stride) = (o.phys.0 as i32, o.phys.1 as i32, o.tex.0 as i32);
        let x0 = rect.x.max(0);
        let x1 = (rect.x + w).min(pw);
        if x1 <= x0 {
            return out;
        }
        let px = o.pixels.borrow();
        for y in rect.y.max(0)..(rect.y + h).min(ph) {
            let si = ((y * stride + x0) * 4) as usize;
            let di = (((y - rect.y) * w + (x0 - rect.x)) * 4) as usize;
            let n = ((x1 - x0) * 4) as usize;
            out[di..di + n].copy_from_slice(&px[si..si + n]);
        }
        out
    }

    /// Land a redrawn rect in an owner's surface — `rect` in its surface pixels, `rgba`
    /// exactly `rect.w × rect.h × 4` bytes. The part outside the physical surface is cut.
    /// Answers the bytes written to the surface (0 when nothing landed).
    pub fn upload(&self, queue: &wgpu::Queue, key: OwnerKey, rect: Rect, rgba: &[u8]) -> u64 {
        let Some(o) = self.owners.get(&key) else {
            return 0;
        };
        let (pw, ph) = (o.phys.0 as i32, o.phys.1 as i32);
        let x0 = rect.x.max(0);
        let y0 = rect.y.max(0);
        let x1 = (rect.x + rect.w).min(pw);
        let y1 = (rect.y + rect.h).min(ph);
        if x1 <= x0 || y1 <= y0 || rgba.len() != (rect.w.max(0) * rect.h.max(0) * 4) as usize {
            return 0;
        }
        let (cw, ch) = (x1 - x0, y1 - y0);
        // The source rows of the cut sub-rect — landed in the local blit target too (item
        // ERASE1), so the next redraw of these pixels starts from them.
        let mut px = Vec::with_capacity((cw * ch * 4) as usize);
        let mut local = o.pixels.borrow_mut();
        let stride = o.tex.0 as i32;
        for y in y0..y1 {
            let sy = y - rect.y;
            let si = ((sy * rect.w + (x0 - rect.x)) * 4) as usize;
            let row = &rgba[si..si + (cw * 4) as usize];
            let li = ((y * stride + x0) * 4) as usize;
            local[li..li + row.len()].copy_from_slice(row);
            px.extend_from_slice(row);
        }
        drop(local);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &o.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: x0 as u32,
                    y: y0 as u32,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &px,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(cw as u32 * 4),
                rows_per_image: Some(ch as u32),
            },
            wgpu::Extent3d {
                width: cw as u32,
                height: ch as u32,
                depth_or_array_layers: 1,
            },
        );
        (cw * ch * 4) as u64
    }

    /// `SetVirtualScreenPosition` + `SetMaterialOpacity` (§3.1, §3.1.1): the quad's screen
    /// box — `quad`, the owner's virtual w × h, at its position — and `T = trunc(o · 255)`.
    /// A quad larger or smaller than the surface's physical size draws it STRETCHED (`widgets.md`
    /// §3.1.4: a refused `Resize`, a mode-1 / 2 owner; item UT1). `None` = the physical size.
    #[allow(clippy::too_many_arguments)]
    pub fn place(
        &self,
        queue: &wgpu::Queue,
        key: OwnerKey,
        at: (i32, i32),
        quad: Option<(i32, i32)>,
        tile: bool,
        opacity: f32,
        display: (u32, u32),
    ) {
        let Some(o) = self.owners.get(&key) else {
            return;
        };
        let (qw, qh) = quad.unwrap_or((o.phys.0 as i32, o.phys.1 as i32));
        o.filtered
            .set((qw, qh) != (o.phys.0 as i32, o.phys.1 as i32));
        let (dw, dh) = (display.0.max(1) as f32, display.1.max(1) as f32);
        let x0 = at.0 as f32 / dw * 2.0 - 1.0;
        let x1 = (at.0 + qw) as f32 / dw * 2.0 - 1.0;
        let y0 = 1.0 - at.1 as f32 / dh * 2.0;
        let y1 = 1.0 - (at.1 + qh) as f32 / dh * 2.0;
        let t = (opacity * 255.0) as i32;
        let factor = t.clamp(0, 255) as f32 / 255.0;
        // Item UT2: a tiled quad's UV is the box/surface ratio over the surface (its texture
        // is the surface's own size — a mode-2 surface is never re-sized), WRAPPED.
        o.tiled.set(tile);
        let (u, v) = if tile {
            (
                qw as f32 / o.phys.0.max(1) as f32 * o.phys.0 as f32 / o.tex.0 as f32,
                qh as f32 / o.phys.1.max(1) as f32 * o.phys.1 as f32 / o.tex.1 as f32,
            )
        } else {
            (
                o.phys.0 as f32 / o.tex.0 as f32,
                o.phys.1 as f32 / o.tex.1 as f32,
            )
        };
        // Item MM6: the draw's placement (CPU); [`Self::commit`] uploads the frame's.
        o.placed.set(Some([x0, y0, x1, y1, u, v, factor, 0.0]));
        let _ = queue;
    }

    /// **Item MM6 — the frame's device words, after every [`Self::place`] and before the
    /// draw.** [DERIVED — platform: wgpu has no `SetTransform` / `TFACTOR` state; each quad's
    /// screen box and factor are one entry of the frame's placement array.] An owner with no quad buffer gets one (S11.1 D2: the surface's first draw, or
    /// its first after a resize); one whose texture coordinates changed is refilled. Then THIS
    /// frame's placements — one per order entry, a hole's empty — go up. **Item UIFRAME1:** into
    /// the one placement buffer, in place while they fit, and only when they changed; a frame
    /// with more quads than it holds makes a larger one (no buffer or group per walk —
    /// `widgets.md` §4.7.3, `world/memory.md` S11.1).
    pub fn commit(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let mut placements: Vec<[f32; 8]> = Vec::with_capacity(self.order.len().max(1));
        for p in &self.order {
            let Placed::Quad(key) = p else {
                placements.push([0.0; 8]);
                continue;
            };
            let Some(o) = self.owners.get_mut(key) else {
                placements.push([0.0; 8]);
                continue;
            };
            let placed = o.placed.get().unwrap_or([0.0; 8]);
            let uv = [placed[4], placed[5]];
            match &o.quad {
                None => {
                    o.quad = Some(
                        device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("ui-quad"),
                            contents: bytemuck::cast_slice(&quad_vertices(uv)),
                            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        }),
                    );
                    o.quad_uv = uv;
                }
                Some(buf) if o.quad_uv.map(f32::to_bits) != uv.map(f32::to_bits) => {
                    queue.write_buffer(buf, 0, bytemuck::cast_slice(&quad_vertices(uv)));
                    o.quad_uv = uv;
                }
                Some(_) => {}
            }
            placements.push(placed);
        }
        if placements.is_empty() {
            placements.push([0.0; 8]);
        }
        let fits = self
            .frame_buf
            .as_ref()
            .is_some_and(|(_, cap)| placements.len() <= *cap);
        if !fits {
            let cap = placements.len().next_power_of_two();
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ui-quad-placements"),
                size: (cap * std::mem::size_of::<[f32; 8]>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.frame = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ui-quad-placements"),
                layout: &self.frame_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buf.as_entire_binding(),
                }],
            }));
            self.frame_buf = Some((buf, cap));
            self.frame_placed.clear();
        }
        let same = self.frame_placed.len() == placements.len()
            && self
                .frame_placed
                .iter()
                .zip(&placements)
                .all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits));
        if !same {
            if let Some((buf, _)) = &self.frame_buf {
                queue.write_buffer(buf, 0, bytemuck::cast_slice(&placements));
            }
            self.frame_placed = placements;
        }
    }

    /// `RenderUI::RenderObjects`: every owner's quad, in this frame's walk order (a hole
    /// draws nothing here — see [`UiQuads::segments`]).
    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        self.draw_range(pass, 0..self.order.len());
    }

    /// [`UiQuads::draw`] for one run of the order.
    pub fn draw_range<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        range: std::ops::Range<usize>,
    ) {
        self.draw_range_in(pass, range, false);
    }

    /// **Item UIFRAME1** — the depth-only clear of a hole after the pass's first, over the
    /// pass's current viewport (the hole's box).
    pub fn clear_depth(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.depth_clear);
        pass.draw(0..3, 0..1);
    }

    /// [`UiQuads::draw_range`] in a pass that carries the hole's depth target when `depth`
    /// (item UIFRAME1: the composite is one pass).
    pub fn draw_range_in<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        range: std::ops::Range<usize>,
        depth: bool,
    ) {
        let Some(frame) = &self.frame else {
            return;
        };
        pass.set_pipeline(if depth {
            &self.pipeline_depth
        } else {
            &self.pipeline
        });
        pass.set_bind_group(1, frame, &[]);
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint16);
        for (i, p) in self
            .order
            .iter()
            .enumerate()
            .skip(range.start)
            .take(range.len())
        {
            if let Placed::Quad(key) = p {
                if let Some(o) = self.owners.get(key) {
                    let Some(quad) = &o.quad else {
                        continue;
                    };
                    let bind = if o.tiled.get() {
                        &o.bind_tile
                    } else if o.filtered.get() {
                        &o.bind_linear
                    } else {
                        &o.bind
                    };
                    pass.set_bind_group(0, bind, &[]);
                    pass.set_vertex_buffer(0, quad.slice(..));
                    let i = i as u32;
                    pass.draw_indexed(0..6, 0, i..i + 1);
                }
            }
        }
    }
}

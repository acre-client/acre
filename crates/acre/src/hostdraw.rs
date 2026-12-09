//! Item EXT32 — a host's 2-D draw lists: textured, coloured triangles in screen pixels, each
//! run clipped to a rectangle, drawn over the HUD every frame (and under the brightness ramp,
//! as anything a 1999 D3D client drew before `Present` was).
//!
//! **Not retail** — `[DERIVED — platform]`, the extension seam's own surface
//! (`docs/adr/0005-deliberate-divergences.md` D9). The shape is Dear ImGui's draw data
//! (`ImDrawVert` = position, texture position, packed RGBA; a command = texture, clip rectangle,
//! index range), because the RynthCore plugin contract's windows are drawn with Dear ImGui: a
//! host renders its ImGui frame and hands the result here (`Action::HostDraw`), with its
//! textures (`Action::HostTexture`, the font atlas first). The engine draws exactly what it is
//! given; it holds no ImGui of its own.
//!
//! The pass: one alpha-blended pipeline (`SrcAlpha, OneMinusSrcAlpha`; alpha `One,
//! OneMinusSrcAlpha`, ImGui's own backend blend) into the HUD's attachment, so the bytes compose
//! in the same encoded space the HUD does (`play::app::Overlay::target_format`). Textures are
//! sampled linearly, clamped. A command's clip rectangle becomes the scissor; an empty one draws
//! nothing. The pipeline is made the first frame anything is drawn.

use std::collections::HashMap;
use std::sync::Arc;

/// One vertex, `ImDrawVert`'s layout: position in screen pixels, texture position, colour as
/// packed `0xAABBGGRR` (red in the low byte).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct HostVertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub col: u32,
}

/// One draw command: `index_count` indices from `index_offset`, each added to `vertex_offset`,
/// with `texture` (a [`HostTexture`] id), scissored to `clip` (`x0, y0, x1, y1`, screen pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostCmd {
    pub texture: u32,
    pub clip: [f32; 4],
    pub index_offset: u32,
    pub index_count: u32,
    pub vertex_offset: u32,
}

/// A host's whole 2-D frame. A full replacement each time it is sent; an empty one draws
/// nothing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostDrawData {
    pub vertices: Vec<HostVertex>,
    pub indices: Vec<u32>,
    pub cmds: Vec<HostCmd>,
}

impl HostDrawData {
    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }
}

/// A texture a host draws with: RGBA8, `width × height`, rows packed. Sent again under the same
/// id to replace it; `rgba` empty removes it.
#[derive(Debug, Clone, PartialEq)]
pub struct HostTexture {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// What the host last sent, kept on the [`crate::play::app::App`] until the frame draws it.
#[derive(Debug, Default)]
pub struct HostDraw {
    pub frame: Option<Arc<HostDrawData>>,
    /// Textures sent since the last frame, uploaded before it draws.
    pub pending: Vec<HostTexture>,
}

struct Tex {
    bind: wgpu::BindGroup,
}

/// The pass and its GPU state (on the renderer's `Gfx`).
pub struct HostDrawPass {
    pipeline: wgpu::RenderPipeline,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    screen: wgpu::Buffer,
    screen_bind: wgpu::BindGroup,
    textures: HashMap<u32, Tex>,
    vbuf: Option<(wgpu::Buffer, u64)>,
    ibuf: Option<(wgpu::Buffer, u64)>,
}

const SHADER: &str = r#"
struct Screen { size: vec2<f32>, _pad: vec2<f32> };
@group(0) @binding(0) var<uniform> screen: Screen;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) col: vec4<f32>,
};

@vertex
fn vs(@location(0) pos: vec2<f32>, @location(1) uv: vec2<f32>, @location(2) col: vec4<f32>) -> VsOut {
    var o: VsOut;
    o.pos = vec4<f32>(pos.x / screen.size.x * 2.0 - 1.0, 1.0 - pos.y / screen.size.y * 2.0, 0.0, 1.0);
    o.uv = uv;
    o.col = col;
    return o;
}

@fragment
fn fs(i: VsOut) -> @location(0) vec4<f32> {
    return i.col * textureSample(tex, samp, i.uv);
}
"#;

impl HostDrawPass {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> HostDrawPass {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ext-hostdraw"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let screen_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ext-hostdraw-screen"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ext-hostdraw-tex"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ext-hostdraw"),
            bind_group_layouts: &[&screen_layout, &tex_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ext-hostdraw"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<HostVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x2, 1 => Float32x2, 2 => Unorm8x4
                    ],
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::SrcAlpha,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ext-hostdraw"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let screen = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ext-hostdraw-screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let screen_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ext-hostdraw-screen"),
            layout: &screen_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: screen.as_entire_binding(),
            }],
        });
        HostDrawPass {
            pipeline,
            tex_layout,
            sampler,
            screen,
            screen_bind,
            textures: HashMap::new(),
            vbuf: None,
            ibuf: None,
        }
    }

    /// Make, replace or drop a texture.
    pub fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, t: &HostTexture) {
        if t.rgba.is_empty() || t.width == 0 || t.height == 0 {
            self.textures.remove(&t.id);
            return;
        }
        if t.rgba.len() < (t.width * t.height * 4) as usize {
            return;
        }
        let size = wgpu::Extent3d {
            width: t.width,
            height: t.height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ext-hostdraw"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &t.rgba[..(t.width * t.height * 4) as usize],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(t.width * 4),
                rows_per_image: Some(t.height),
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ext-hostdraw-tex"),
            layout: &self.tex_layout,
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
        self.textures.insert(t.id, Tex { bind });
    }

    fn buffer(
        slot: &mut Option<(wgpu::Buffer, u64)>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        usage: wgpu::BufferUsages,
        bytes: &[u8],
    ) {
        // `write_buffer` wants a multiple of 4; both callers' strides already are.
        let need = bytes.len() as u64;
        if !slot.as_ref().is_some_and(|(_, cap)| *cap >= need) {
            let cap = need.next_power_of_two().max(16384);
            *slot = Some((
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("ext-hostdraw"),
                    size: cap,
                    usage: usage | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                cap,
            ));
        }
        if let Some((b, _)) = slot {
            queue.write_buffer(b, 0, bytes);
        }
    }

    /// Draw `data` into `view` (the HUD's attachment, `target` pixels), loading what is there.
    pub fn record(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        target: (u32, u32),
        data: &HostDrawData,
    ) {
        if data.is_empty() || data.vertices.is_empty() || data.indices.is_empty() {
            return;
        }
        let (tw, th) = (target.0.max(1), target.1.max(1));
        let screen = [tw as f32, th as f32, 0.0, 0.0];
        queue.write_buffer(&self.screen, 0, bytemuck::cast_slice(&screen));
        Self::buffer(
            &mut self.vbuf,
            device,
            queue,
            wgpu::BufferUsages::VERTEX,
            bytemuck::cast_slice(&data.vertices),
        );
        Self::buffer(
            &mut self.ibuf,
            device,
            queue,
            wgpu::BufferUsages::INDEX,
            bytemuck::cast_slice(&data.indices),
        );
        let (Some((vb, _)), Some((ib, _))) = (&self.vbuf, &self.ibuf) else {
            return;
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ext-hostdraw"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.screen_bind, &[]);
        pass.set_vertex_buffer(0, vb.slice(..));
        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
        let (nv, ni) = (data.vertices.len() as u32, data.indices.len() as u32);
        for c in &data.cmds {
            let Some(t) = self.textures.get(&c.texture) else {
                continue;
            };
            let x0 = c.clip[0].max(0.0).floor() as u32;
            let y0 = c.clip[1].max(0.0).floor() as u32;
            let x1 = (c.clip[2].min(tw as f32).ceil().max(0.0) as u32).min(tw);
            let y1 = (c.clip[3].min(th as f32).ceil().max(0.0) as u32).min(th);
            if x1 <= x0 || y1 <= y0 || c.index_count == 0 {
                continue;
            }
            let end = c.index_offset.saturating_add(c.index_count);
            if end > ni || c.vertex_offset >= nv {
                continue;
            }
            pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
            pass.set_bind_group(1, &t.bind, &[]);
            pass.draw_indexed(c.index_offset..end, c.vertex_offset as i32, 0..1);
        }
    }
}

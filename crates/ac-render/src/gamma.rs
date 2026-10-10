//! `RenderDeviceD3D::SetGamma(b, calibrate)` — the Screen Brightness ramp (`render/pipeline.md`
//! §3.10.7, A·R306), applied as a last pass over the presented image.
//!
//! Retail hands one 256-entry word table (the same for red, green and blue) to
//! `IDirect3DDevice9::SetGammaRamp`; the hardware maps every presented channel value `i` to
//! `v(i) / 65535` at scan-out. That is exactly a per-channel lookup on the final framebuffer,
//! UI included, so this pass reproduces it **without an OS gamma call** — and, by ADR 0005
//! D5 (2026-09-28), in a window as well as full screen, where retail's windowed swap
//! chain has no ramp at all.

/// `SetGamma` step 1's bounds: `b > 1.0` → 1.0, `b < −0.2f` → −0.2f.
pub const BRIGHTNESS_MAX: f32 = 1.0;
pub const BRIGHTNESS_MIN: f32 = -0.2;

/// `SetGamma` step 1 — the clamp. A NaN fails both tests and passes through.
pub fn clamp_brightness(b: f32) -> f32 {
    // `f32::clamp` passes a NaN through as well.
    b.clamp(BRIGHTNESS_MIN, BRIGHTNESS_MAX)
}

/// `SetGamma` step 2 — for i = 0 … 255: `t = _ftol2(255·i × b × −2.0f)` (x87 at 53 bits,
/// truncation toward zero), `v = 255·i − t`, clamped to [0, 0xFFFF]. So
/// `v(i) = clamp(255·i + trunc(510·i·b), 0, 65535)`; the default (b = 0) is `255·i`.
pub fn ramp(b: f32) -> [u16; 256] {
    let mut out = [0u16; 256];
    for (i, v) in out.iter_mut().enumerate() {
        let base = 255 * i as i64;
        let t = (base as f64 * f64::from(b) * f64::from(-2.0f32)).trunc() as i64;
        *v = (base - t).clamp(0, 0xFFFF) as u16;
    }
    out
}

const SHADER: &str = r#"
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var<uniform> lut: array<vec4<f32>, 64>;

fn look(c: f32) -> f32 {
    let i = u32(round(clamp(c, 0.0, 1.0) * 255.0));
    return lut[i / 4u][i % 4u];
}

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let c = textureLoad(src, vec2<i32>(p.xy), 0);
    return vec4<f32>(look(c.r), look(c.g), look(c.b), c.a);
}
"#;

/// The last pass: the presented image copied aside, then drawn back through the ramp.
/// [DERIVED — the mechanism: a post-pass on the swap chain's bytes, no OS gamma call, in both
/// window modes (§3.10.7 "What a client copies" + ADR 0005 D5); the 16-bit word reaches the
/// 8-bit target ROUNDED (`v / 65535` written to unorm8) — the driver's quantisation of retail's
/// word is UNKNOWN in §3.10.7.]
pub struct GammaPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    lut: wgpu::Buffer,
    lut_for: Option<u32>,
    copy: Option<(
        wgpu::Texture,
        wgpu::BindGroup,
        (u32, u32),
        wgpu::TextureFormat,
    )>,
    /// The raw (non-sRGB) format the pass reads and writes — the bytes the display shows.
    view_format: wgpu::TextureFormat,
}

impl GammaPass {
    /// `view_format` is the attachment view's format (the swap chain's bytes, no sRGB decode).
    pub fn new(device: &wgpu::Device, view_format: wgpu::TextureFormat) -> GammaPass {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gamma-ramp"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gamma-ramp"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gamma-ramp"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gamma-ramp"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: view_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let lut = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gamma-ramp-lut"),
            size: 256 * 4,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        GammaPass {
            pipeline,
            layout,
            lut,
            lut_for: None,
            copy: None,
            view_format,
        }
    }

    /// Record the ramp over `target` (the frame's texture): copy it aside, then draw every
    /// pixel back through `v(i) / 65535` into `target_view` (the raw attachment view).
    /// `b` is the clamped brightness `SetGamma` stored. The target must allow `COPY_SRC`.
    pub fn record(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Texture,
        target_view: &wgpu::TextureView,
        b: f32,
    ) {
        if self.lut_for != Some(b.to_bits()) {
            let words = ramp(b);
            let mut bytes = Vec::with_capacity(256 * 4);
            for w in words {
                bytes.extend_from_slice(&(f32::from(w) / 65535.0).to_le_bytes());
            }
            queue.write_buffer(&self.lut, 0, &bytes);
            self.lut_for = Some(b.to_bits());
        }
        let size = (target.width(), target.height());
        let format = target.format();
        if self
            .copy
            .as_ref()
            .map_or(true, |(_, _, s, f)| *s != size || *f != format)
        {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gamma-ramp-copy"),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[self.view_format],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor {
                format: Some(self.view_format),
                ..Default::default()
            });
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gamma-ramp"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: self.lut.as_entire_binding(),
                    },
                ],
            });
            self.copy = Some((tex, bind, size, format));
        }
        let (tex, bind, _, _) = self.copy.as_ref().expect("made above");
        encoder.copy_texture_to_texture(
            target.as_image_copy(),
            tex.as_image_copy(),
            wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
        );
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("gamma-ramp"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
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
        pass.set_bind_group(0, bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

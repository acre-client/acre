//! Render-to-texture with CPU readback — a frame with no window, for the
//! roadmap-3 screenshot gate and any environment without a display.

use crate::renderer::{
    create_depth, create_depth_target, draw_frame, DepthTarget, TerrainRenderer,
};
use crate::statics::StaticsRenderer;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum HeadlessError {
    #[error("no compatible GPU adapter")]
    NoAdapter,
    #[error("device request failed: {0}")]
    Device(String),
    #[error("readback map failed: {0}")]
    Map(String),
}

/// The offscreen color format — `Rgba8Unorm`, AS STORED: `pipeline.md`
/// §3.7.1 samples every texture with no sRGB decode and D3D9's backbuffer
/// takes the shaded value as is, so the capture writes as-is bytes the way
/// the window does (`Overlay::target_format` drops the swapchain's sRGB
/// suffix for the world pass too, WL2). A readback is then the bytes an 8-bit
/// PNG stores.
pub const HEADLESS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Acquire a device with no surface.
pub fn headless_device() -> Result<(wgpu::Device, wgpu::Queue), HeadlessError> {
    let instance = crate::backend::instance_with_adapter();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .map_err(|_| HeadlessError::NoAdapter)?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&crate::backend::device_descriptor(&adapter)))
            .map_err(|e| HeadlessError::Device(e.to_string()))?;
    Ok((device, queue))
}

/// Render one frame (terrain + optional statics, the [`draw_frame`] envelope)
/// into an offscreen target and read it back as tightly packed RGBA8 rows,
/// top-to-bottom. The renderers' matrices must already be set.
pub fn capture_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    terrain: &TerrainRenderer,
    statics: Option<&StaticsRenderer>,
    // The frame's DYNAMIC objects, recorded as a second statics list exactly
    // as the windowed path records them (roadmap B.6). `None` for a capture
    // that has none.
    dynamics: Option<&StaticsRenderer>,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, HeadlessError> {
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("headless-color"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HEADLESS_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let color_view = color.create_view(&Default::default());
    let depth_view = create_depth(device, width, height);
    let mut encoder = device.create_command_encoder(&Default::default());
    draw_frame(
        &mut encoder,
        &color_view,
        &depth_view,
        terrain,
        statics,
        dynamics,
    );
    read_back(device, queue, encoder, &color, width, height)
}

/// **The offscreen target every capture in this crate renders into**: make a
/// colour texture and a depth buffer of `format`, hand both to `record`, and
/// read the colour back as tightly packed rows in the texture's OWN channel
/// order (so a `Bgra*` format yields BGRA bytes — the caller swizzles).
///
/// It takes a closure rather than a `WorldPass` because the whole point of
/// roadmap "`--world-shot`" is that the windowed frame and the capture record
/// through ONE function: the caller passes the very body the window runs, and
/// nothing here can substitute a simpler one for it.
pub fn capture_with(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    record: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::TextureView, &DepthTarget),
) -> Result<Vec<u8>, HeadlessError> {
    capture_with_depth(device, queue, format, width, height, false, record).map(|(px, _)| px)
}

/// [`capture_with`] that also reads the DEPTH buffer back — one `f32` per
/// pixel in `[0, 1]`, nearer is smaller, `DEPTH_CLEAR` where nothing drew —
/// when `want_depth` is set (an empty `Vec` otherwise). What a gate needs to
/// ask "did this fragment land behind the terrain" of a frame, which no colour
/// readback can answer.
pub fn capture_with_depth(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    want_depth: bool,
    record: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::TextureView, &DepthTarget),
) -> Result<(Vec<u8>, Vec<f32>), HeadlessError> {
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("headless-world"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let color_view = color.create_view(&Default::default());
    let depth = create_depth_target(device, width, height);
    let mut encoder = device.create_command_encoder(&Default::default());
    record(&mut encoder, &color_view, &depth);
    if !want_depth {
        return read_back(device, queue, encoder, &color, width, height).map(|px| (px, Vec::new()));
    }
    let depth_rows = (width * 4).div_ceil(256) * 256;
    let depth_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("headless-depth-readback"),
        size: u64::from(depth_rows) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &depth.texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::DepthOnly,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &depth_buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(depth_rows),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let px = read_back(device, queue, encoder, &color, width, height)?;
    let slice = depth_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::Wait)
        .map_err(|e| HeadlessError::Map(format!("{e:?}")))?;
    rx.recv()
        .map_err(|e| HeadlessError::Map(e.to_string()))?
        .map_err(|e| HeadlessError::Map(e.to_string()))?;
    let mapped = slice.get_mapped_range();
    let mut out = Vec::with_capacity((width * height) as usize);
    for row in 0..height {
        let start = (row * depth_rows) as usize;
        let bytes = &mapped[start..start + (width * 4) as usize];
        out.extend(
            bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        );
    }
    drop(mapped);
    depth_buf.unmap();
    Ok((px, out))
}

/// [`capture_frame`] for a frame that needs `world/portals.md` §4.3's envelope
/// — the landscape guard and the depth-only clear between the landscape and
/// the cells (roadmap B.11).
///
/// `capture_frame` is the same thing with the guard `Open` and no split, and
/// stays as it is so the rows that predate B.11 are byte-for-byte unaffected.
pub fn capture_world(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    w: &crate::renderer::WorldPass<'_>,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, HeadlessError> {
    capture_world_then(device, queue, w, width, height, |_, _, _| {})
}

/// [`capture_world`] with one more recording step between the world draw and
/// the read-back — `after(encoder, color_view, depth_view)` — for a gate's
/// SABOTAGE frame that has to draw something production never would (the
/// deleted render-building row's "landscape allowed to win its ties"). Production
/// captures use [`capture_world`]; this exists so a sabotage does not have to
/// be expressed as a production flag.
pub fn capture_world_then(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    w: &crate::renderer::WorldPass<'_>,
    width: u32,
    height: u32,
    after: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::TextureView, &wgpu::TextureView),
) -> Result<Vec<u8>, HeadlessError> {
    capture_with(
        device,
        queue,
        HEADLESS_FORMAT,
        width,
        height,
        |encoder, color, depth| {
            crate::renderer::record_world(
                encoder,
                color,
                &depth.view,
                Some(crate::renderer::CLEAR_COLOR),
                w,
            );
            after(encoder, color, &depth.view);
        },
    )
}

/// Draw the landscape once more OVER a finished world frame — colour kept,
/// depth a FRESH cleared buffer — so the terrain paints wherever it exists in
/// view, in front of every wall and floor. A sabotage step for
/// [`capture_world_then`]'s hook: production never draws in this order, and
/// the point is exactly that the outcome cannot depend on a depth tie (the
/// first version kept the depth and lost to the floor on DX12 while winning
/// on Vulkan).
pub fn record_terrain_over(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    width: u32,
    height: u32,
    terrain: &TerrainRenderer,
) {
    let scratch_depth = create_depth(device, width, height);
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("sabotage-landscape-last"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: &scratch_depth,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(crate::renderer::DEPTH_CLEAR),
                store: wgpu::StoreOp::Store,
            }),
            stencil_ops: None,
        }),
        timestamp_writes: None,
        occlusion_query_set: None,
    });
    terrain.record(&mut pass);
}

/// Render ONE statics list alone — no terrain — over a solid clear into an
/// offscreen target and read it back as RGBA8 rows. This is the `Viewport`
/// widget's hole (`ui/widgets.md` §4.7): retail sets the device viewport
/// to the element rect, clears it, and renders a self-contained mini-scene
/// (the paperdoll's `CreatureMode`); the HUD composites the result at the
/// element's rect. The renderer's matrices must already be set.
pub fn capture_scene(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    statics: &StaticsRenderer,
    // A second statics list recorded after the first, for the frame's DYNAMIC
    // objects (roadmap B.6). `None` for a scene that has none — the paperdoll
    // and the portal-space tunnel are one object each.
    dynamics: Option<&StaticsRenderer>,
    width: u32,
    height: u32,
    clear: wgpu::Color,
) -> Result<Vec<u8>, HeadlessError> {
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("viewport-color"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HEADLESS_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let color_view = color.create_view(&Default::default());
    let depth_view = create_depth(device, width, height);
    let mut encoder = device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("viewport"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(crate::renderer::DEPTH_CLEAR),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        // Same order as the windowed world pass: both opaque lists, then both
        // deferred flushes (`render/pipeline.md` §3.6 — every opaque subset
        // before any translucent one).
        // Item MM6: this picture's per-draw words start from none.
        statics.end_frame();
        if let Some(d) = dynamics {
            d.end_frame();
        }
        statics.record(&mut pass);
        if let Some(d) = dynamics {
            d.record(&mut pass);
        }
        statics.flush_alpha(&mut pass);
        if let Some(d) = dynamics {
            d.flush_alpha(&mut pass);
        }
    }
    read_back(device, queue, encoder, &color, width, height)
}

/// Read a whole 4-byte-per-texel colour texture back, rows unpadded, in the texture's own
/// channel order — one copy submitted after everything already queued, so it reads what the
/// last submit left there (item SHOT1: the window's presented back buffer). The texture
/// needs `COPY_SRC`.
pub fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
) -> Result<Vec<u8>, HeadlessError> {
    let encoder = device.create_command_encoder(&Default::default());
    read_back(
        device,
        queue,
        encoder,
        texture,
        texture.width(),
        texture.height(),
    )
}

/// Copy a rendered colour target into a mapped buffer and unpad the rows.
fn read_back(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    mut encoder: wgpu::CommandEncoder,
    color: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, HeadlessError> {
    // Buffer rows must be 256-byte aligned for texture→buffer copies.
    let bytes_per_row = (width * 4).div_ceil(256) * 256;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("headless-readback"),
        size: u64::from(bytes_per_row) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: color,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);

    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::Wait)
        .map_err(|e| HeadlessError::Map(format!("{e:?}")))?;
    rx.recv()
        .map_err(|e| HeadlessError::Map(e.to_string()))?
        .map_err(|e| HeadlessError::Map(e.to_string()))?;

    let mapped = slice.get_mapped_range();
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        let start = (row * bytes_per_row) as usize;
        out.extend_from_slice(&mapped[start..start + (width * 4) as usize]);
    }
    drop(mapped);
    readback.unmap();
    Ok(out)
}

/// Item DE1 — a `CreatureMode` viewport capture back to STRAIGHT alpha, in place.
///
/// A [`crate::statics::StaticsRenderer::new_viewport`] target holds premultiplied colour with
/// the alpha channel as coverage ([`crate::statics::viewport_alpha`]): a mote at alpha `a` over
/// the transparent clear is `(c·a, a)`. The HUD composites a viewport's pixels straight-alpha
/// OVER its host panel, so each pixel is divided back to `c`, and `c·a + panel·(1 − a)` is
/// what retail's in-place draw puts on the panel (`ui/widgets.md` §4.7).
/// [DERIVED — `client/docs/04-DERIVED.md`: the division rounds to the nearest byte, so a
/// composited pixel is retail's to within one 8-bit step.]
pub fn unpremultiply(px: &mut [u8]) {
    for p in px.chunks_exact_mut(4) {
        let a = u32::from(p[3]);
        if a == 0 || a == 255 {
            continue;
        }
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

//! `D3DPolyRender::DrawPortalPolyInternal` — the "blank" portal polygon
//! (`world/portals.md` §4.3 (h), `world/envcell.md` §3.11's pass 1).
//!
//! # What it is, and what it is not
//!
//! §4.3 (h) reads the two shipped flag words out of the image: `maxZ1 = 7` for
//! the building-portal draw and **`maxZ2 = 6`** for this one, with bit 0 = force
//! the vertex z to the far plane, bit 1 = **vertex alpha 0**, bit 2 = depth
//! **write** stays enabled. Bit 1 is set in both, so *"the polygon is
//! **invisible**, and the seven-entry colour cycle sitting beside it … is dead
//! debug paint. Its production job is the two side effects: **stamp the depth
//! buffer over the hole** and bump `portalsDrawnCount`."* A client that fills a
//! doorway with an opaque colour is implementing the debug path.
//!
//! So this renderer draws nothing at all: `ColorWrites::empty()` is exactly
//! "alpha 0 over the destination" with none of the arithmetic, and it is what
//! the shipped `maxZ2` asks for. The render state is (h)'s, verbatim: no
//! texture, alpha test off, **`DEPTHTEST_ALWAYS`** with depth write on,
//! `CULLMODE_NONE`, one triangle fan per polygon. `maxZ2` leaves bit 0 CLEAR,
//! so the vertex z is the ordinary projected one and not the far plane.
//!
//! # Why it matters on our device
//!
//! Depth-test ALWAYS plus depth write means the doorway's own plane goes into
//! the depth buffer over the hole, immediately after §4.3 (g)'s depth-only
//! clear and before the cells draw. Anything farther away than the doorway then
//! fails the ordinary depth test and cannot paint over the landscape that was
//! just drawn through it. Item PV1: it is the ONLY guard — each reached cell
//! draws whole under strict LESS, no scissor (`world/portals.md` §5.3.1 (e)),
//! so a neighbouring cell's pixels outside the doorway are rejected by this
//! depth and by nothing else.
//!
//! The stamp itself IS clipped: `DrawPortalPolyInternal` is one of
//! `ACRender::polyClipFinish`'s three callers (§8.1 (g)) and runs inside the
//! cell's `setup_view(i)` loop (`envcell.md` §3.11 step 5), so retail stamps the
//! portal polygon clipped to the cell's region POLYGON (§8.1 (d)). **Item BC1:**
//! so does ours — per frame, per cell in the walk's order, per view region, each
//! polygon is cut at `w ≥ cdstW` and against every region edge
//! (`ac_world::pview::clip_portal_poly`, the walk's own clipper) and the clipped
//! polygon is what is drawn; no scissor ([`PortalStamp::set_view_clip`]).
//!
//! `portalsDrawnCount` has no analogue here: (g)'s `forceClear` is dead-false
//! in the shipped client and the count's only reader is that condition, so the
//! clear happens on every frame whose landscape pass ran and nothing needs to
//! count.

use crate::statics::CellClip;
use glam::Mat4;

/// The blank-portal draw for one frame: the `0xFFFFFFFF` cell portals of every
/// cell that might be drawn, keyed by cell so the clip can order them as it
/// does the cells and clip each to its cell's region (as a rect).
pub struct PortalStamp {
    pipeline: wgpu::RenderPipeline,
    /// Item PF1: the bytes last written to `globals` (`crate::statics::write_if_changed`).
    last_globals: std::sync::Mutex<Vec<u8>>,
    globals: wgpu::Buffer,
    globals_bind: wgpu::BindGroup,
    /// **Item BC1** — the [`StampMode::Doorway`] stamp's input polygons, block-local, and
    /// this frame's clipped triangles: the buffer (item MM6: made for the frame at exactly
    /// its clipped vertices) and `(cell, vertex range)` in the walk's order.
    polys: Vec<StampPoly>,
    clipped: std::sync::Mutex<Option<wgpu::Buffer>>,
    clipped_ranges: std::sync::Mutex<Vec<(u32, std::ops::Range<u32>)>>,
    /// **Item RR4** — the [`StampMode::Doorway`] stamp's polygons by cell: input indices sorted
    /// by `(clip_cell, index)`, so a drawn cell's polygons are one range (no scan of every
    /// polygon per cell). Built with the stamp.
    by_cell: Vec<(u32, usize)>,
    /// **Item RR4** — a [`StampMode::BuildingPortal`] stamp's frame: per doorway this frame
    /// DRAWS ([`Self::set_view_regions`]' `drawn`, in its emission order), its building key and
    /// its ranges in the frame's buffer (`clipped`) — one range outdoors, one per outside
    /// region it survived indoors (`portals.md` §8.1 (d)). Only these corners are rebased and
    /// uploaded (`render/pipeline.md` §3.10.9 W12: `Draw(1)` runs for a drawn building only).
    frame_polys: std::sync::Mutex<Vec<(u32, std::ops::Range<u32>)>>,
    /// How many cells (a [`StampMode::Doorway`] stamp) or doorways (a
    /// [`StampMode::BuildingPortal`] stamp) contribute a polygon ([`Self::cells`]).
    cell_count: usize,
    /// Which shipped flag word this stamp draws with.
    mode: StampMode,
}

/// §4.3 (h)'s two shipped flag words, one per caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StampMode {
    /// **`maxZ2 = 6`** — `envcell.md` §3.11's pass 1, the blank-portal loop
    /// inside (c)'s guard: bit 0 CLEAR, so the vertex z is the doorway's own
    /// projected depth.
    Doorway,
    /// **`maxZ1 = 7`** — `portals.md` §5.5's pass 1, the building-portal draw
    /// of §4.3 (i): bit 0 SET, so *"the vertex z is forced to `0x3F7FFFEF`
    /// (≈0.99999, the far plane) instead of the projected `zw/w`"*. Drawn
    /// before the room behind the hole, it resets the depth over the doorway
    /// to far, so the room is depth-tested against nothing the terrain pass
    /// left there — which is what keeps the terrain under a building's floor
    /// from winning the depth test through the floorboards from outside.
    BuildingPortal,
}

/// `0x3F7FFFEF` as the f32 it is — the far-plane depth (h) forces under bit 0.
/// Written as a literal because `f32::from_bits` is not `const` at the MSRV;
/// the test below pins the bits.
pub const FAR_PLANE_Z: f32 = 0.999_999;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct StampGlobals {
    view_proj: [f32; 16],
    /// `.x` is 1.0 under [`StampMode::BuildingPortal`], 0.0 otherwise; `.y`
    /// is [`FAR_PLANE_Z`]; `.z` is 1.0 when the vertices are already clip-space
    /// (the [`StampMode::Doorway`] stamp's clipped polygons, item BC1); `.w` is
    /// unused. Padded to a vec4 for the uniform layout.
    far: [f32; 4],
}

const SHADER: &str = r#"
struct Globals { view_proj: mat4x4<f32>, far: vec4<f32> };
@group(0) @binding(0) var<uniform> g: Globals;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    // The doorway's OWN clip-space z and w, perspective-interpolated, so the
    // fragment can recover the depth the polygon would have written without
    // maxZ1 bit 0 -- the depth the terrain test is against.
    @location(0) own: vec2<f32>,
};

@vertex
fn vs_main(@location(0) pos: vec4<f32>) -> VsOut {
    // Item BC1: the doorway stamp's polygons arrive clipped, in clip space.
    var p = pos;
    if (g.far.z < 0.5) {
        p = g.view_proj * vec4<f32>(pos.xyz, 1.0);
    }
    let own = vec2<f32>(p.z, p.w);
    // maxZ1 bit 0: the depth written is the far plane, whatever the doorway's own.
    if (g.far.x > 0.5) {
        p.z = g.far.y * p.w;
    }
    return VsOut(p, own);
}

// Writes no colour -- the target's write mask is empty. It exists because a
// render pipeline needs a fragment stage to reach the depth test at all.
@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}
"#;

/// One stamped polygon: the cell whose region it is clipped to, the
/// landblock its corners are measured from, and the corners, block-local.
#[derive(Debug, Clone, PartialEq)]
pub struct StampPoly {
    /// For [`StampMode::Doorway`] the portal's own cell; for
    /// [`StampMode::BuildingPortal`] the doorway's `other_cell_id`, the cell
    /// the hole opens into (the cell whose region it opens).
    pub clip_cell: u32,
    /// The `objcell_id` whose landblock `verts` are measured from.
    pub block: u32,
    pub verts: Vec<[f32; 3]>,
}

/// HH2's shared pipeline family for [`PortalStamp`]: the globals bind-group
/// layout and the one render pipeline, built once per `(device, target
/// format)` and shared for the device's life (`crate::pipelines`;
/// `render/pipeline.md` §3.7). Both stamps (`Doorway`, `BuildingPortal`) build
/// the identical pipeline — the mode is a per-frame uniform flag, not a state —
/// so a stamp rebuilt on a crossing clones it instead of calling
/// `create_render_pipeline`.
pub(crate) struct StampFamily {
    globals_layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}

impl StampFamily {
    fn build(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> StampFamily {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("portal-stamp"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("portal-stamp-globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                // The building stamp's fragment stage reads the guard flag.
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let layouts: Vec<&wgpu::BindGroupLayout> = vec![&globals_layout];
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("portal-stamp"),
            bind_group_layouts: &layouts,
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("portal-stamp"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 16,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    // §4.3 (h) bit 1: the vertex alpha is 0, so the polygon
                    // changes no pixel. An empty write mask is that, exactly.
                    write_mask: wgpu::ColorWrites::empty(),
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                // `CULLMODE_NONE`: a doorway is looked through from both sides.
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: crate::renderer::DEPTH_FORMAT,
                // §4.3 (h) bit 2 + `DEPTHTEST_ALWAYS`.
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        StampFamily {
            globals_layout,
            pipeline,
        }
    }
}

fn stamp_family(device: &wgpu::Device, format: wgpu::TextureFormat) -> std::sync::Arc<StampFamily> {
    crate::pipelines::family(device, format, || StampFamily::build(device, format))
}

impl PortalStamp {
    /// Build from block-local polygons, in draw order. Each polygon is fanned
    /// into triangles, which is what `D3DPT_TRIANGLEFAN` is.
    /// The [`StampMode::Doorway`] stamp — `envcell.md` §3.11 pass 1.
    pub fn new(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        polys: &[StampPoly],
    ) -> PortalStamp {
        Self::with_mode(device, target_format, polys, StampMode::Doorway)
    }

    /// A stamp under either shipped flag word. `polys` are keyed by the cell
    /// whose region they are clipped to: for [`StampMode::BuildingPortal`]
    /// that is the doorway's `other_cell_id`, the cell the hole opens into.
    pub fn with_mode(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        polys: &[StampPoly],
        mode: StampMode,
    ) -> PortalStamp {
        // A Doorway stamp counts runs of one cell's polygons; a building stamp counts doorways.
        let mut cell_count = 0;
        let mut last: Option<u32> = None;
        for p in polys.iter().filter(|p| p.verts.len() >= 3) {
            if mode != StampMode::Doorway || last != Some(p.clip_cell) {
                cell_count += 1;
            }
            last = Some(p.clip_cell);
        }
        let mut by_cell: Vec<(u32, usize)> = polys
            .iter()
            .enumerate()
            .map(|(i, p)| (p.clip_cell, i))
            .collect();
        by_cell.sort_unstable();
        // HH2: the globals layout and the pipeline are built once per
        // (device, target format) and shared (`crate::pipelines`,
        // `render/pipeline.md` §3.7). This stamp clones them; its globals
        // buffer and bind group below are its own.
        let fam = stamp_family(device, target_format);
        let globals_layout = fam.globals_layout.clone();
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("portal-stamp-globals"),
            size: std::mem::size_of::<StampGlobals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("portal-stamp-globals"),
            layout: &globals_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals.as_entire_binding(),
            }],
        });
        let pipeline = fam.pipeline.clone();
        PortalStamp {
            pipeline,
            last_globals: Default::default(),
            globals,
            globals_bind,
            polys: polys.to_vec(),
            clipped: Default::default(),
            clipped_ranges: Default::default(),
            by_cell,
            frame_polys: Default::default(),
            cell_count,
            mode,
        }
    }

    pub fn mode(&self) -> StampMode {
        self.mode
    }

    /// Arm this frame's view→clip (in the viewer's block space). **Item RR4:** no corner is
    /// rebased here — each frame path rebases only the polygons it draws ([`Self::set_view_clip`],
    /// [`Self::set_view_regions`]), `off = get_block_offset(viewer_cell, block) + corner`, delta
    /// then add (`camera.md` §3.13.2), every frame (§3.13.5).
    pub fn set_view_proj(&self, queue: &wgpu::Queue, vp: Mat4, viewer_cell: u32) {
        let _ = viewer_cell;
        self.write_globals(queue, vp, self.mode == StampMode::Doorway);
    }

    /// The frame's globals with the vertex space named: `clip_space` = the buffer holds
    /// clip-space polygons, else rebased world corners.
    fn write_globals(&self, queue: &wgpu::Queue, vp: Mat4, clip_space: bool) {
        crate::statics::write_if_changed(
            None,
            queue,
            &self.globals,
            0,
            bytemuck::bytes_of(&StampGlobals {
                view_proj: vp.to_cols_array(),
                far: [
                    if self.mode == StampMode::BuildingPortal {
                        1.0
                    } else {
                        0.0
                    },
                    FAR_PLANE_Z,
                    if clip_space { 1.0 } else { 0.0 },
                    0.0,
                ],
            }),
            &self.last_globals,
        );
    }

    /// **Item BC2 / RR4 — the [`StampMode::BuildingPortal`] stamp's frame**, over the doorways
    /// this frame DRAWS: `drawn` are input polygon indices, the doorways of the buildings the
    /// frame's step list visits (`render/pipeline.md` §3.10.9 W12 — `DrawBuilding`'s `Draw(1)`
    /// runs for a drawn building only), in §5.3.1 (c)'s emission order with §5.4's sidedness
    /// gate applied. Only their corners are rebased and uploaded (`world/memory.md` S11.1: a
    /// per-frame hand-over sized by what the frame draws) — never every resident doorway.
    /// Outdoors (`regions` `None`) the walk's region is the viewport and each doorway is drawn
    /// unclipped. Inside an indoor frame's landscape pass (item BW1) `DrawPortalPolyInternal`
    /// clips each doorway polygon against the view in force — the outside region POLYGONS
    /// (`portals.md` §8.1 (d)): cut by `ac_world::pview::clip_portal_poly` against each region
    /// and drawn as clip-space triangles, with no scissor.
    pub fn set_view_regions(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vp: Mat4,
        viewer_cell: u32,
        regions: Option<(&[ac_world::pview::Poly2], (f32, f32))>,
        drawn: &[usize],
    ) {
        let regions = regions.filter(|(r, _)| !r.is_empty());
        self.write_globals(queue, vp, regions.is_some());
        let m = vp.to_cols_array();
        let mut verts: Vec<[f32; 4]> = Vec::new();
        let mut frame: Vec<(u32, std::ops::Range<u32>)> = Vec::new();
        for &pi in drawn {
            let Some(p) = self.polys.get(pi).filter(|p| p.verts.len() >= 3) else {
                continue;
            };
            let rebased: Vec<[f32; 3]> = p
                .verts
                .iter()
                .map(|v| crate::space::object_offset(viewer_cell, p.block, *v))
                .collect();
            match regions {
                None => {
                    let start = verts.len() as u32;
                    let at = |v: [f32; 3]| [v[0], v[1], v[2], 1.0];
                    for i in 1..rebased.len() - 1 {
                        verts.extend([at(rebased[0]), at(rebased[i]), at(rebased[i + 1])]);
                    }
                    frame.push((p.clip_cell, start..verts.len() as u32));
                }
                Some((regions, viewport)) => {
                    for region in regions {
                        let poly =
                            ac_world::pview::clip_portal_poly(&rebased, &m, viewport, region);
                        if poly.len() < 3 {
                            continue;
                        }
                        let start = verts.len() as u32;
                        for i in 1..poly.len() - 1 {
                            verts.extend([poly[0], poly[i], poly[i + 1]]);
                        }
                        frame.push((p.clip_cell, start..verts.len() as u32));
                    }
                }
            }
        }
        self.upload_clipped(device, queue, &verts);
        *self.frame_polys.lock().expect("stamp polys") = frame;
    }

    /// The frame's clipped triangles (items BC1 / BC2). [DERIVED — platform (item MM6): wgpu has
    /// no `DrawPrimitiveUP`; the frame's portal polygons are ONE upload.] Made for the frame at
    /// exactly `verts` and replacing the last frame's (S11.1: `DrawPortalPolyInternal` is a
    /// per-draw hand-over); none when nothing survived.
    fn upload_clipped(&self, device: &wgpu::Device, queue: &wgpu::Queue, verts: &[[f32; 4]]) {
        let _ = queue;
        *self.clipped.lock().expect("stamp buffer") = (!verts.is_empty()).then(|| {
            wgpu::util::DeviceExt::create_buffer_init(
                device,
                &wgpu::util::BufferInitDescriptor {
                    label: Some("portal-stamp-clipped"),
                    contents: bytemuck::cast_slice(verts),
                    usage: wgpu::BufferUsages::VERTEX,
                },
            )
        });
    }

    /// **Item BC1** — the [`StampMode::Doorway`] stamp's frame: [`Self::set_view_proj`],
    /// then every polygon clipped as `DrawPortalPolyInternal` clips it (`portals.md`
    /// §8.1 (d), (g)) — per cell in `clip`'s order, per view region of that cell (the
    /// `setup_view(i)` loop, `envcell.md` §3.11), each of the cell's polygons rebased into
    /// the viewer's block and cut by `ac_world::pview::clip_portal_poly` — fanned and
    /// uploaded as clip-space vertices. No clip (no walk this frame) stamps nothing.
    pub fn set_view_clip(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vp: Mat4,
        viewer_cell: u32,
        clip: Option<&CellClip>,
    ) {
        self.set_view_proj(queue, vp, viewer_cell);
        let m = vp.to_cols_array();
        let mut verts: Vec<[f32; 4]> = Vec::new();
        let mut ranges: Vec<(u32, std::ops::Range<u32>)> = Vec::new();
        if let Some(clip) = clip {
            let viewport = clip.stamp_viewport();
            for cell in clip.order() {
                let Some(regions) = clip.stamp_regions_of(*cell) else {
                    continue;
                };
                let start = verts.len() as u32;
                // Item RR4: the cell's polygons, one range of `by_cell`, in input order.
                let from = self.by_cell.partition_point(|(c, _)| c < cell);
                let to = self.by_cell.partition_point(|(c, _)| c <= cell);
                for region in regions {
                    for p in self.by_cell[from..to].iter().map(|&(_, i)| &self.polys[i]) {
                        let rebased: Vec<[f32; 3]> = p
                            .verts
                            .iter()
                            .map(|v| crate::space::object_offset(viewer_cell, p.block, *v))
                            .collect();
                        let poly =
                            ac_world::pview::clip_portal_poly(&rebased, &m, viewport, region);
                        if poly.len() < 3 {
                            continue;
                        }
                        for i in 1..poly.len() - 1 {
                            verts.extend([poly[0], poly[i], poly[i + 1]]);
                        }
                    }
                }
                let end = verts.len() as u32;
                if end > start {
                    ranges.push((*cell, start..end));
                }
            }
        }
        self.upload_clipped(device, queue, &verts);
        *self.clipped_ranges.lock().expect("stamp ranges") = ranges;
    }

    /// Stamp the doorways of every cell the frame draws, in the cells' order —
    /// §3.11's pass 1 runs inside the cell's `setup_view(i)` loop and
    /// `DrawPortalPolyInternal` clips against the view in force (`portals.md`
    /// §8.1 (d)). The polygons are the ones [`Self::set_view_clip`] clipped to
    /// each region this frame (item BC1); no scissor. Pass 2 draws the cell
    /// whole (item PV1).
    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>, clip: &CellClip) {
        let ranges = self.clipped_ranges.lock().expect("stamp ranges");
        let slot = self.clipped.lock().expect("stamp buffer");
        let Some(buf) = slot.as_ref() else {
            return;
        };
        if ranges.is_empty() {
            return;
        }
        crate::passbinds::pipeline(pass, &self.pipeline);
        crate::passbinds::group(pass, 0, &self.globals_bind);
        crate::passbinds::vertex(pass, buf);
        for cell in clip.order() {
            for (c, r) in ranges.iter() {
                if c == cell {
                    pass.draw(r.clone(), 0..1);
                }
            }
        }
    }

    /// `DrawBuilding`'s portal pass 1 for ONE building (`world/portals.md`
    /// §5.5, §4.3.1(3)): every doorway polygon keyed `key` — the building's
    /// LAND cell (`physics/collision.md` §3.8.1(f)) — under the far-plane flag
    /// word, `DEPTHTEST_ALWAYS` with depth write, no bias, and no scissor of
    /// its own beyond the caller's viewport. Drawn at that cell's turn in
    /// §4.3.2's order, so it punches everything drawn before it and nothing
    /// drawn after.
    ///
    /// The polygons are the frame's ([`Self::set_view_regions`]' `drawn`): §5.3.1 (c)'s
    /// emission sequence (`ac_world::pview::emission_order`) with §5.4's sidedness gate
    /// already applied (`ac_world::pview::doorway_faces`: the stamp is drawn inside
    /// `ConstructView`, after that gate, so a doorway facing away stamps nothing). The
    /// polygons keyed `key` are drawn in that sequence and no other; a polygon absent from
    /// it is not drawn. Indoors (item BC2) they are the polygons as clipped to the outside
    /// regions (`portals.md` §8.1 (d)), in the same order.
    pub fn record_key(&self, pass: &mut wgpu::RenderPass<'_>, key: u32) {
        let frame = self.frame_polys.lock().expect("stamp polys");
        if !frame.iter().any(|(k, _)| *k == key) {
            return;
        }
        let slot = self.clipped.lock().expect("stamp buffer");
        let Some(buf) = slot.as_ref() else {
            return;
        };
        crate::passbinds::pipeline(pass, &self.pipeline);
        crate::passbinds::group(pass, 0, &self.globals_bind);
        crate::passbinds::vertex(pass, buf);
        for (_, r) in frame.iter().filter(|(k, _)| *k == key) {
            pass.draw(r.clone(), 0..1);
        }
    }

    /// Every polygon of the frame at once, unordered — the outdoor frame's SABOTAGE arm
    /// only (`2e7904a`'s shape; `WorldGpu::legacy_batched`, which hands the frame every
    /// doorway).
    pub fn record_all(&self, pass: &mut wgpu::RenderPass<'_>) {
        let frame = self.frame_polys.lock().expect("stamp polys");
        if frame.is_empty() {
            return;
        }
        let slot = self.clipped.lock().expect("stamp buffer");
        let Some(buf) = slot.as_ref() else {
            return;
        };
        crate::passbinds::pipeline(pass, &self.pipeline);
        crate::passbinds::group(pass, 0, &self.globals_bind);
        crate::passbinds::vertex(pass, buf);
        for (_, r) in frame.iter() {
            pass.draw(r.clone(), 0..1);
        }
    }

    /// How many cells contributed a doorway — the count a caller asserts
    /// rather than trusting an empty stamp to be a legitimate one.
    pub fn cells(&self) -> usize {
        self.cell_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §4.3 (h): bit 0 of `maxZ1` forces the vertex z to `0x3F7FFFEF`.
    #[test]
    fn the_far_plane_depth_is_the_shipped_dword() {
        assert_eq!(FAR_PLANE_Z.to_bits(), 0x3F7F_FFEF);
    }
}

//! The wgpu draw path for one loaded block's terrain.
//!
//! Device conventions from pipeline.md: depth is `[0,1]`, cleared to far
//! (1.0), compared **Less** — §3.11 as corrected by A·R216, *"the depth
//! function every world subset binds is `D3DCMP_LESS` … strict, not
//! LESSEQUAL"*, and the frame order it corrects names *"opaque terrain +
//! statics + objects"*, so the terrain is one of those subsets (item TP2d);
//! with the convert-module matrices the AC
//! front winding reaches the device counter-clockwise, so opaque geometry
//! culls back faces with `front_face = Ccw` (§4); the sampler is §3.7.1's
//! block after `SetSurface`'s trilinear request, rewritten by
//! `Render.TextureFiltering` (`crate::sampling`, WL2). The frame envelope
//! ([`draw_frame`], §3.6) is clear → opaque terrain → opaque statics; the
//! deferred translucent alpha-list pass is still absent — it needs the
//! unspecced material layer to know which subsets are translucent (§5).

use crate::sampling::TexturePrefs;
use crate::statics::StaticsRenderer;
use crate::terrain::{TerrainGpu, TerrainVertex};
use crate::texture::RgbaImage;
use bytemuck::Zeroable;
use glam::Mat4;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use thiserror::Error;

/// pipeline.md §3.6: the depth buffer clears to far = 1.0.
pub const DEPTH_CLEAR: f32 = 1.0;
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

#[derive(Debug, Error)]
pub enum RendererError {
    /// A batch names a surface code the caller did not bake — strict, like
    /// ac-world's MissingDid.
    #[error("code 0x{0:08X}: no baked terrain surface for this batch")]
    MissingTexture(u32),
}

/// Vertices one landblock's terrain occupies on the device: 8 × 8 cells, two
/// triangles each, expanded per corner (`cells.md` §3.3/§3.4). Every block
/// this client generates is the full 8 × 8 grid (`ac_world::lscape`: the
/// terrain planes are the same at every band), so a block is one fixed slot.
pub const BLOCK_VERTS: usize = 8 * 8 * 2 * 3;
/// Land cells per block — one [`TerrainRenderer`] cell entry each.
const BLOCK_CELLS: usize = 64;
/// Item RR4: a grid position with no uploaded cell ([`TerrainRenderer::cell_in`]).
const NO_CELL: u32 = u32::MAX;

/// **The fragment texture + filtering sampler pair** (item DP2 — the one
/// spelling): binding 0 a filterable 2D float texture, binding 1 a filtering
/// sampler, both fragment-visible. A layout that adds bindings starts from
/// these two entries.
pub const TEXTURE_SAMPLER_ENTRIES: [wgpu::BindGroupLayoutEntry; 2] = [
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
];

/// A bind-group layout of exactly [`TEXTURE_SAMPLER_ENTRIES`].
/// One composite's slot in the terrain renderer (item MM4): see `TerrainRenderer::textures`.
pub struct CompositeSlot {
    /// The device copy (M3), `None` until the code's first drawn cell.
    bind: Option<wgpu::BindGroup>,
    /// How many resident blocks name the code.
    refs: usize,
    /// The CPU copy (M2) — the scene's own image, shared.
    cpu: Arc<RgbaImage>,
}

pub fn texture_bind_group_layout(device: &wgpu::Device, label: &str) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &TEXTURE_SAMPLER_ENTRIES,
    })
}

/// **Item MM3** — a texture's bind group without its sampler: binding 0 of
/// [`TEXTURE_SAMPLER_ENTRIES`] alone.
/// [DERIVED — platform (item MM3): wgpu's D3D12 backend gives every bind group that holds a
/// sampler its own sampler-index buffer (DM3: 59 + 28 MB, one per texture); retail binds a
/// sampler state per stage. A world texture's group carries the texture alone and the sampler
/// group is bound beside it, so the buffers left are one per sampler group — a fixed few.]
pub fn texture_only_layout(device: &wgpu::Device, label: &str) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[TEXTURE_SAMPLER_ENTRIES[0]],
    })
}

/// **Item MM3** — one filtering sampler, fragment-visible, at binding 0: the group a world
/// draw binds its sampler through ([`texture_only_layout`]).
pub fn sampler_only_layout(device: &wgpu::Device, label: &str) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            ..TEXTURE_SAMPLER_ENTRIES[1]
        }],
    })
}

/// **Item MM3** — `sampler` as a [`sampler_only_layout`] bind group.
pub fn sampler_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    label: &str,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Sampler(sampler),
        }],
    })
}

/// What the terrain stream holds this frame (item MM3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamHolds {
    Nothing,
    /// [`TerrainRenderer::set_batched`]'s whole resident landscape, texture-batched.
    Batched,
    /// [`TerrainRenderer::set_order`]'s drawn cells, in §4.3.2's order.
    Ordered,
}

/// The resident landscape's terrain on the device, **per landblock** (item
/// HH3c — `world/cells.md` §3.8 step 4: a seam shifts the table in place,
/// releases the blocks that fell off and fetches only the new slots;
/// `world/portals.md` §4.3.2: the landscape draws block by block).
///
/// **Item MM3 — no per-block terrain vertex or index buffer** (`world/memory.md` §3.6 X4, §3.3
/// item 5, S6: *"the terrain is drawn as user-pointer primitives from the CPU polygons"*;
/// `render/pipeline.md` §3.10.9 W11: `landPolyDraw` → `DrawPrimitiveUP`, *"the vertices go up
/// from user memory every frame"*). Each resident block keeps its drawn vertices on the CPU — a
/// fixed-size slot of the CPU mirror, its lit colours in it — and one row of the block-delta
/// table; [`Self::add_block`] fills a slot and [`Self::remove_block`] frees it. Every frame the
/// drawn cells' vertices are handed over in ONE upload ([`Self::set_order`]; the batched
/// whole, [`Self::set_batched`]) and drawn from it, unindexed. **Item MM6** (`world/memory.md`
/// S11.1, *"NOT device streams in retail: the terrain … a per-frame upload sized by the frame's
/// drawn cells, nothing kept"*; §3.6 X7 / X8): the upload is made for the frame at exactly its
/// drawn cells' vertices, with the delta rows of exactly the blocks those cells are in, and
/// the next frame's replaces it — no capacity is carried; nothing per block lives on the device.
pub struct TerrainRenderer {
    pipeline: wgpu::RenderPipeline,
    /// Item PF1: the bytes last written to `globals[..80]` and `globals[80..]`
    /// (`crate::statics::write_if_changed`).
    last_globals: std::sync::Mutex<Vec<u8>>,
    last_fog: std::sync::Mutex<Vec<u8>>,
    /// The texture preferences the samplers and the per-frame LOD bias
    /// follow (`crate::sampling`).
    prefs: TexturePrefs,
    /// The colour format the pipeline was built for (a grown delta table
    /// re-asks the family for its layout).
    format: wgpu::TextureFormat,
    globals: wgpu::Buffer,
    /// Item MM3: the globals, the delta table and the sampler (binding 2) — the one group of
    /// this renderer that holds a sampler. Item MM6: made with each frame's upload (its delta
    /// table is the frame's); `None` before the first.
    globals_bind: Option<wgpu::BindGroup>,
    texture_layout: wgpu::BindGroupLayout,
    /// **Item GS3** — the stage-0 sampler group a land cell's draw binds at group 2: WRAP for a
    /// uniform cell, else CLAMP (`world/cells.md` §3.5.1 A·R463; [`TerrainFamily`]).
    wrap_bind: wgpu::BindGroup,
    clamp_bind: wgpu::BindGroup,
    /// **Item MM6** — this frame's block-delta table (`camera.md` §3.13.2): one `vec4` per
    /// block the frame's drawn cells are in ([`Self::frame_rows`]), written against the
    /// viewer's cell ([`Self::set_view_proj`], and at the upload with the last viewer).
    frame_deltas: Option<wgpu::Buffer>,
    /// Item MM6: this frame's delta rows — each the resident row ([`Self::blocks`]) it carries.
    frame_rows: Vec<u32>,
    /// Item MM6: the viewer's cell the last [`Self::set_view_proj`] named.
    viewer: std::cell::Cell<Option<u32>>,
    /// **Item HH9** — device work done since the counter was last taken:
    /// `(textures created, buffers created, queue writes)`. The COUNT is the
    /// cost (item FPS1 measured one device call at ~24 us whatever its
    /// payload), and `world/cells.md` §3.8.1(d) says retail's shift does none
    /// of it, so this is what the cost guard reads.
    device_counts: std::cell::Cell<(usize, usize, usize)>,
    /// Row → the landblock (its `0xBXBYFFFF` id) whose delta the row carries.
    /// A freed row keeps its word but is written as the viewer's own block
    /// (delta zero) until reused.
    blocks: Vec<u32>,
    row_used: Vec<bool>,
    row_of: HashMap<u32, u32>,
    free_rows: Vec<u32>,
    /// The CPU slot store: `slot_capacity` slots of [`BLOCK_VERTS`] — the blocks' drawn
    /// vertices (S6's CPU polygons, `z − zFightTerrainAdjust`, lit). Item MM3: CPU only.
    slot_capacity: usize,
    mirror: Vec<TerrainVertex>,
    /// Per mirror vertex, its block's grid vertex ([`TerrainGpu::grid`]) —
    /// what [`Self::relight`] reads the block's colours at.
    grid_mirror: Vec<u8>,
    slot_of: HashMap<u32, usize>,
    free_slots: Vec<usize>,
    /// One device texture per baked surface CODE in use (cells.md §3.5.2's
    /// cache, on the device side), with how many resident blocks name it —
    /// dropped when the last one leaves (`CLandBlockStruct::RemoveSurfaces`).
    /// **Item MM4 (MM3's pointer)** — per composite CODE a resident block names: the CPU copy's
    /// `Arc` (`world/memory.md` §3.6 M2 — the scene's image, shared, never duplicated), how many
    /// resident blocks name it, and the DEVICE copy, made lazily at the code's cell's FIRST
    /// DRAW (§3.1 step 6 / §3.4: *"Every composite's device copy exists only after its cell has
    /// been drawn once"*) — never at `add_block`.
    textures: HashMap<u32, CompositeSlot>,
    /// Per slot, [`BLOCK_CELLS`] entries: the block's land cells in its
    /// piece's (texture-batched) order — `None` in a free slot or past a
    /// block's last cell. A cell's index is `slot · 64 + i`.
    cells: Vec<Option<CellEntry>>,
    /// **Item RR4** — per slot, [`BLOCK_CELLS`] entries in GRID order: `slot · 64 + cx · 8 + cy`
    /// → that cell's index into `cells` ([`NO_CELL`] = none). The frame's step list reaches a
    /// cell by index under its block's slot (`render/pipeline.md` §3.10.9 W10, `draw_array` by
    /// pointer) — no `(block, cx, cy)` hash per cell. Written at [`Self::add_block`].
    cell_at: Vec<u32>,
    /// **Item RR4** — per `cells` entry, its two triangles' planes `(n, d)` on the DRAWN
    /// vertices (`n · p + d = 0`), stored when the block's positions are written
    /// ([`Self::add_block`], [`Self::rewrite_positions`]) — `landPolysDraw`'s
    /// `Plane::which_side2` reads the polygon's stored plane (§3.10.9 W11); nothing is
    /// recomputed per frame ([`Self::cell_faces_eye`]).
    cell_planes: Vec<[[f32; 4]; 2]>,
    /// **Item RR4** — [`Self::install`]'s resident-row → frame-row map, kept across frames and
    /// reset for the frame's own rows only (never a fresh `vec` over every resident row).
    frame_row_of: Vec<u32>,
    /// The texture-batched whole — [`Self::record`]'s order: texture
    /// ascending, then block word ascending, then the block's cells — as a cell
    /// list with one run (of list positions) per texture. Rebuilt by
    /// [`Self::commit`] after the resident set changed; written into the stream
    /// by [`Self::set_batched`], which fills `batched_pos`.
    batched: Vec<(u32, std::ops::Range<usize>)>,
    batched_cells: Vec<usize>,
    batched_pos: Vec<u32>,
    batched_dirty: bool,
    /// `world/portals.md` §4.3.2's order, installed by
    /// [`TerrainRenderer::set_order`]: the cells in DRAWN order, far first,
    /// their vertices laid end to end in the stream; `order_pos[i]` is
    /// where the `i`-th ordered cell's vertices start (one past the end last).
    ordered: Vec<usize>,
    order_pos: Vec<u32>,
    /// **Item MM3 — the terrain stream** (`render/pipeline.md` §3.10.9 W11): the frame's
    /// drawn vertices, written every frame. Item MM6: made for the frame at exactly
    /// `stream_len` vertices and replaced by the next frame's (`world/memory.md` S11.1).
    stream: Option<wgpu::Buffer>,
    stream_len: usize,
    stream_holds: StreamHolds,
    /// The gather the stream is written from (CPU, reused).
    stream_scratch: Vec<TerrainVertex>,
}

/// One resident land cell of the pool: its surface code (cells.md §3.5.2 —
/// the key of its composited texture) and its six vertices' absolute range in
/// the pooled buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CellEntry {
    code: u32,
    /// Item GS3: the cell's `stippling` bit 0 — WRAP when set, CLAMP when clear
    /// ([`crate::terrain::TerrainCell::wrap`]).
    wrap: bool,
    vertices: std::ops::Range<u32>,
}

/// HH2's shared pipeline family for [`TerrainRenderer`]: the shader, the two
/// bind-group layouts, the pipeline layout, the sampler and the one render
/// pipeline — built once per `(device, target format)` and shared for the
/// device's life (`crate::pipelines`; `render/pipeline.md` §3.7). A terrain
/// renderer rebuilt on a landblock seam clones these instead of calling
/// `create_render_pipeline`.
pub(crate) struct TerrainFamily {
    globals_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    wrap_bind: wgpu::BindGroup,
    clamp_bind: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
}

impl TerrainFamily {
    fn build(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        prefs: TexturePrefs,
    ) -> TerrainFamily {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("terrain"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    // The fragment stage reads the LOD bias (WL2).
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let texture_layout = texture_only_layout(device, "terrain-texture");
        // Item GS3: the sampler its own group (2), so a cell's draw picks WRAP or CLAMP by
        // binding one of two fixed groups (item MM3: a composite's group holds its texture alone).
        let sampler_layout = sampler_only_layout(device, "terrain-sampler");

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("terrain"),
            bind_group_layouts: &[&globals_layout, &texture_layout, &sampler_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terrain"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<TerrainVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![
                        0 => Float32x3, 1 => Float32x2, 2 => Uint32, 3 => Unorm8x4
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    // Opaque pass: blending off (pipeline.md §3.7 baseline).
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                // §4: AC front winding + these matrices → device CCW front,
                // cull back for opaque single-sided.
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                // §4: [0,1] LH depth — cleared far is 1.0, nearer is smaller,
                // so the comparison is a LESS family one and never GREATER.
                // **Item TP2d**: which member is not config — `material.md`
                // §3.4 as corrected (A·R216) reads `zfuncVal` as the `.data`
                // constant 2 = `DEPTHTEST_LESS`, and `pipeline.md` §3.11 says
                // *"the depth function every world subset binds"* is that
                // constant, strict. §3.11's older bullet still says "use
                // `LessEqual`, not `GreaterEqual`" — that sentence is about the
                // DIRECTION of the comparison, and the correction is about
                // which member of the family; they are not in conflict.
                depth_compare: wgpu::CompareFunction::Less,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            cache: None,
        });
        // `pipeline.md` §3.7.1: the trilinear request of `SetSurface` under the
        // preference's rewrites (terrain and objects do not differ in filtering) — item GS2:
        // on the composite's autogen chain. **Item GS3** — the address pair: the terrain
        // forwarder passes the land polygon's `stippling & 1`, and stage 0 is
        // `ADDRESSU = ADDRESSV = WRAP` when it is set, `CLAMP` when clear (§3.7.1 A·R462/A·R463);
        // `world/cells.md` §3.5.1 (A·R463) sets the bit on both triangles of a UNIFORM cell
        // only. One sampler per mode; a cell's draw binds its mode's group.
        let sampler_bind = |address: wgpu::AddressMode| {
            let s = device.create_sampler(&prefs.sampler_descriptor(address, "terrain"));
            sampler_bind_group(device, &sampler_layout, &s, "terrain-sampler")
        };
        let wrap_bind = sampler_bind(wgpu::AddressMode::Repeat);
        let clamp_bind = sampler_bind(wgpu::AddressMode::ClampToEdge);
        // `shader` and `layout` were consumed building the pipeline above; the
        // family stores only what a renderer clones.
        TerrainFamily {
            globals_layout,
            texture_layout,
            wrap_bind,
            clamp_bind,
            pipeline,
        }
    }
}

fn terrain_family(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    prefs: TexturePrefs,
) -> std::sync::Arc<TerrainFamily> {
    crate::pipelines::family_keyed(device, format, prefs.key(), || {
        TerrainFamily::build(device, format, prefs)
    })
}

impl TerrainRenderer {
    /// An empty pool — no block resident. Production builds the landscape
    /// this way and adds each resident block's piece (HH3c).
    pub fn empty(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
    ) -> Self {
        Self::empty_with(device, queue, target_format, TexturePrefs::default())
    }

    /// [`Self::empty`] under the player's texture preferences
    /// (`Render.TextureFiltering`, `Render.EnvironmentTextureDetail`).
    pub fn empty_with(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        prefs: TexturePrefs,
    ) -> Self {
        // HH2: shader, layouts, sampler and pipeline are built once per
        // (device, target format, preference) and shared (`crate::pipelines`,
        // `render/pipeline.md` §3.7). This renderer clones the handles.
        let fam = terrain_family(device, target_format, prefs);
        let _ = queue;
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            // view_proj (64 B) + the LOD bias vec4 (§3.7.1's per-frame write),
            // then `lighting.md` §3.8's three fog vec4s at 80 ([`Self::set_fog`]).
            size: 128,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // One CPU slot's worth, never drawn until a block fills it. An INDOOR scene has no
        // terrain at all (`world/envcell.md` §3.11 draws the cell, not the landblock) — its
        // store stays empty, no stream is ever made, and `record` draws nothing.
        let slot_capacity = 1;
        let mirror = vec![TerrainVertex::zeroed(); BLOCK_VERTS * slot_capacity];
        Self {
            pipeline: fam.pipeline.clone(),
            last_globals: Default::default(),
            last_fog: Default::default(),
            prefs,
            format: target_format,
            globals,
            globals_bind: None,
            texture_layout: fam.texture_layout.clone(),
            wrap_bind: fam.wrap_bind.clone(),
            clamp_bind: fam.clamp_bind.clone(),
            frame_deltas: None,
            frame_rows: Vec::new(),
            viewer: std::cell::Cell::new(None),
            device_counts: std::cell::Cell::new((0, 0, 0)),
            blocks: Vec::new(),
            row_used: Vec::new(),
            row_of: HashMap::new(),
            free_rows: Vec::new(),
            slot_capacity,
            grid_mirror: vec![0; mirror.len()],
            mirror,
            slot_of: HashMap::new(),
            free_slots: vec![0],
            textures: HashMap::new(),
            cells: vec![None; BLOCK_CELLS * slot_capacity],
            cell_at: vec![NO_CELL; BLOCK_CELLS * slot_capacity],
            cell_planes: vec![[[0.0; 4]; 2]; BLOCK_CELLS * slot_capacity],
            frame_row_of: Vec::new(),
            batched: Vec::new(),
            batched_cells: Vec::new(),
            batched_pos: vec![0],
            batched_dirty: false,
            ordered: Vec::new(),
            order_pos: vec![0],
            stream: None,
            stream_len: 0,
            stream_holds: StreamHolds::Nothing,
            stream_scratch: Vec::new(),
        }
    }

    /// The pool filled from a MERGED mesh: [`Self::empty`], then one
    /// [`Self::add_block`] per block row of `mesh` in row order, then
    /// [`Self::commit`]. One path — a renderer built from a merged mesh and one
    /// grown block by block hold the same pool (`hh3c-invariant` asserts it).
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target_format: wgpu::TextureFormat,
        mesh: &TerrainGpu,
        textures: &HashMap<u32, Arc<RgbaImage>>,
    ) -> Result<Self, RendererError> {
        let mut r = Self::empty(device, queue, target_format);
        for piece in mesh.split_blocks() {
            r.add_block(device, queue, piece.blocks[0], &piece, textures)?;
        }
        r.commit(device);
        r.set_batched(device, queue);
        Ok(r)
    }

    fn globals_bind_of(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        deltas: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: deltas.as_entire_binding(),
                },
            ],
        })
    }

    /// Whether `block_word` (`0xXXYY`) holds a slot.
    pub fn has_block(&self, block_word: u32) -> bool {
        self.slot_of.contains_key(&block_word)
    }

    /// How many blocks are resident in the pool.
    pub fn resident_blocks(&self) -> usize {
        self.slot_of.len()
    }

    /// The block words resident, ascending.
    pub fn resident(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self.slot_of.keys().copied().collect();
        v.sort_unstable();
        v
    }

    /// One block's six-vertex cells as uploaded, in the pool's cell order —
    /// for a path-against-path check; `None` when the block is not resident.
    pub fn block_vertices(&self, block_word: u32) -> Option<Vec<TerrainVertex>> {
        let slot = *self.slot_of.get(&block_word)?;
        let mut out = Vec::new();
        for i in 0..BLOCK_CELLS {
            if let Some(c) = &self.cells[slot * BLOCK_CELLS + i] {
                for v in &self.mirror[c.vertices.start as usize..c.vertices.end as usize] {
                    // The row is the pool's; a comparison across two pools
                    // reads positions and UVs, so it is normalised away.
                    out.push(TerrainVertex { block: 0, ..*v });
                }
            }
        }
        Some(out)
    }

    /// `CLandBlock::generate`'s upload for ONE block (`cells.md` §3.8 step 4:
    /// a fetched or regenerated slot): `piece` is the block's own expansion
    /// ([`crate::terrain::build_terrain_gpu`], one row), `block` its
    /// `0xBXBYFFFF` id. A block already resident is replaced. The surface a
    /// batch names (by its code word) must be baked in `textures`.
    fn bump_textures(&self) {
        let (t, b, w) = self.device_counts.get();
        self.device_counts.set((t + 1, b, w));
    }
    fn bump_buffers(&self) {
        let (t, b, w) = self.device_counts.get();
        self.device_counts.set((t, b + 1, w));
    }
    fn bump_writes(&self) {
        let (t, b, w) = self.device_counts.get();
        self.device_counts.set((t, b, w + 1));
    }

    /// **Item HH9** — `(textures created, buffers created, queue writes)` since
    /// the last take, and reset. What `parity crossing-allocs` counts.
    pub fn take_device_counts(&self) -> (usize, usize, usize) {
        self.device_counts.replace((0, 0, 0))
    }

    /// How many composite textures the device holds, and how many of them no
    /// resident (drawn) block names right now — since item TC1, the composites only
    /// PARKED blocks name (`world/cells.md` §3.5.2.1).
    pub fn texture_residency(&self) -> (usize, usize) {
        let held = self.textures.values().filter(|t| t.bind.is_some()).count();
        let unreferenced = self
            .textures
            .values()
            .filter(|t| t.bind.is_some() && t.refs == 0)
            .count();
        (held, unreferenced)
    }

    /// **The pre-HH9 eviction, kept for the check and called by nothing else.**
    /// It is what `remove_block` used to do inline: destroy a composite the
    /// moment no resident block names it. `parity crossing-allocs` runs it as
    /// its sabotage arm so the guard has a reading to fail; production must
    /// never call it: a block leaving the grid parks with its cells and keeps
    /// its composites (`world/cells.md` §3.5.2.1, item TC1).
    pub fn evict_unreferenced_textures_pre_hh9(&mut self) -> usize {
        let before = self.textures.len();
        self.textures.retain(|_, t| t.refs > 0);
        before - self.textures.len()
    }

    /// **Item TC1 — a composite's device texture lives as long as its composite**
    /// (`world/cells.md` §3.5.2.1: at `lcell_count` 0 the `SurfInfo`, the `CSurface`, the
    /// `ImgTex` and the D3D texture go in the same call; no free list, no age, no cap).
    /// Drops every texture no device block names and `keep` does not hold (the CPU
    /// composite is gone). Answers how many went.
    pub fn retain_textures(&mut self, keep: impl Fn(u32) -> bool) -> usize {
        let before = self.textures.len();
        self.textures.retain(|code, t| t.refs > 0 || keep(*code));
        before - self.textures.len()
    }

    /// **Item HH13, reshaped by MM4** — take every composite of `textures` this pool does not
    /// hold, at refcount 0, as its CPU copy only: the compose worker's bakes for the square
    /// ahead. Nothing is uploaded here (`world/memory.md` §3.1 step 6: the device copy at the
    /// cell's first draw). A composite nothing names is dropped by the next
    /// [`Self::retain_textures`] sweep (item TC1). Answers how many.
    pub fn ensure_textures(
        &mut self,
        _device: &wgpu::Device,
        _queue: &wgpu::Queue,
        textures: &HashMap<u32, Arc<RgbaImage>>,
    ) -> usize {
        let mut n = 0;
        for (code, img) in textures {
            if let std::collections::hash_map::Entry::Vacant(e) = self.textures.entry(*code) {
                e.insert(CompositeSlot {
                    bind: None,
                    refs: 0,
                    cpu: Arc::clone(img),
                });
                n += 1;
            }
        }
        n
    }

    /// **Item MM4 — `ImgTex::GetD3DTexture` for one composite** (`world/memory.md` §3.1 step 6):
    /// the device copy, made from the CPU copy the first time a cell painted by `code` is
    /// drawn; an existing one is kept. Answers whether one was made.
    fn ensure_device_copy(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        code: u32,
    ) -> bool {
        let Some(t) = self.textures.get_mut(&code) else {
            return false;
        };
        if t.bind.is_some() {
            return false;
        }
        let bind = upload_texture(device, queue, &self.texture_layout, &t.cpu);
        t.bind = Some(bind);
        self.bump_textures();
        true
    }

    pub fn add_block(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        block: u32,
        piece: &TerrainGpu,
        textures: &HashMap<u32, Arc<RgbaImage>>,
    ) -> Result<(), RendererError> {
        assert!(
            piece.vertices.len() <= BLOCK_VERTS && piece.cells.len() <= BLOCK_CELLS,
            "a landblock piece is at most {BLOCK_VERTS} vertices / {BLOCK_CELLS} cells \
             (got {} / {})",
            piece.vertices.len(),
            piece.cells.len()
        );
        let bw = block >> 16;
        if self.slot_of.contains_key(&bw) {
            self.remove_block(bw);
        }
        // Every surface first, so a missing one leaves the pool untouched. Item MM4: the
        // block names its codes and hands over their CPU copies; NO device copy is made here —
        // that is the cell's first draw's (`set_order` / `set_batched`, §3.1 step 6).
        let _ = (device, queue);
        for b in &piece.batches {
            if let std::collections::hash_map::Entry::Vacant(e) = self.textures.entry(b.code) {
                let img = textures
                    .get(&b.code)
                    .ok_or(RendererError::MissingTexture(b.code))?;
                e.insert(CompositeSlot {
                    bind: None,
                    refs: 0,
                    cpu: Arc::clone(img),
                });
            }
        }
        for b in &piece.batches {
            if let Some(t) = self.textures.get_mut(&b.code) {
                t.refs += 1;
            }
        }
        // A delta row.
        let row = match self.free_rows.pop() {
            Some(r) => r,
            None => {
                self.blocks.push(block);
                self.row_used.push(false);
                (self.blocks.len() - 1) as u32
            }
        };
        self.blocks[row as usize] = block;
        self.row_used[row as usize] = true;
        self.row_of.insert(bw, row);
        // A CPU slot (item MM3: nothing on the device).
        let slot = match self.free_slots.pop() {
            Some(s) => s,
            None => {
                let want = (self.slot_capacity * 2).max(1);
                self.mirror
                    .resize(BLOCK_VERTS * want, TerrainVertex::zeroed());
                self.grid_mirror.resize(BLOCK_VERTS * want, 0);
                self.cells.resize(BLOCK_CELLS * want, None);
                self.cell_at.resize(BLOCK_CELLS * want, NO_CELL);
                self.cell_planes.resize(BLOCK_CELLS * want, [[0.0; 4]; 2]);
                for s in (self.slot_capacity + 1..want).rev() {
                    self.free_slots.push(s);
                }
                let s = self.slot_capacity;
                self.slot_capacity = want;
                s
            }
        };
        let base = slot * BLOCK_VERTS;
        for (i, v) in piece.vertices.iter().enumerate() {
            self.mirror[base + i] = TerrainVertex { block: row, ..*v };
            self.grid_mirror[base + i] = piece.grid.get(i).copied().unwrap_or(0);
        }
        self.slot_of.insert(bw, slot);
        for (i, c) in piece.cells.iter().enumerate() {
            let code = piece.batches[c.batch as usize].code;
            let at = slot * BLOCK_CELLS + i;
            self.cells[at] = Some(CellEntry {
                code,
                wrap: c.wrap,
                vertices: base as u32 + c.vertices.start..base as u32 + c.vertices.end,
            });
            if c.cx < 8 && c.cy < 8 {
                self.cell_at[slot * BLOCK_CELLS + c.cx as usize * 8 + c.cy as usize] = at as u32;
            }
        }
        self.store_planes(slot);
        self.invalidate_orders();
        Ok(())
    }

    /// **Item RR4** — the slot's cells' two triangle planes on the drawn vertices
    /// ([`Self::cell_planes`]): `n` the unit normal of `(p1 − p0) × (p2 − p0)` (zero for a
    /// degenerate triangle), `d = −n · p0`. Run where the positions are written, never per
    /// frame.
    fn store_planes(&mut self, slot: usize) {
        for i in 0..BLOCK_CELLS {
            let at = slot * BLOCK_CELLS + i;
            let Some(e) = &self.cells[at] else {
                continue;
            };
            let verts = &self.mirror[e.vertices.start as usize..e.vertices.end as usize];
            let mut planes = [[0.0f32; 4]; 2];
            for (plane, tri) in planes.iter_mut().zip(verts.chunks_exact(3)) {
                let p = |i: usize| glam::Vec3::from_array(tri[i].pos);
                let n = (p(1) - p(0)).cross(p(2) - p(0)).normalize_or_zero();
                *plane = [n.x, n.y, n.z, -n.dot(p(0))];
            }
            self.cell_planes[at] = planes;
        }
    }

    /// **Item BC1 — `generate`'s direction-only arm on the device** (`world/cells.md`
    /// §3.8.1(a)): the resident block's slot keeps everything — its cells, its
    /// batches, its colours (`calc_lighting` does not run on that arm) — and only
    /// the vertex POSITIONS are rewritten from `piece`, in place. A block not
    /// resident here is left alone.
    pub fn rewrite_positions(&mut self, block: u32, piece: &TerrainGpu) {
        let Some(&slot) = self.slot_of.get(&(block >> 16)) else {
            return;
        };
        let base = slot * BLOCK_VERTS;
        let n = piece.vertices.len().min(BLOCK_VERTS);
        for (i, v) in piece.vertices.iter().take(n).enumerate() {
            self.mirror[base + i].pos = v.pos;
        }
        // Item RR4: the stored planes follow the positions.
        self.store_planes(slot);
    }

    /// `LScape::set_landscape_lighting` → `CLandBlockStruct::calc_lighting` on
    /// every resident block (`render/lighting.md` §3.7.1: the whole square on a
    /// light tick): each slot's vertices take their grid vertex's packed colour
    /// from `colors(block_word)` — one entry per land vertex — on the CPU (item MM3: the
    /// next frame's stream carries them). A block `colors` has no answer for keeps what it has.
    pub fn relight(&mut self, mut colors: impl FnMut(u32) -> Option<Vec<[u8; 4]>>) {
        let mut slots: Vec<(u32, usize)> = self.slot_of.iter().map(|(b, s)| (*b, *s)).collect();
        slots.sort_unstable();
        for (bw, slot) in slots {
            let Some(c) = colors(bw) else {
                continue;
            };
            let base = slot * BLOCK_VERTS;
            for i in base..base + BLOCK_VERTS {
                if let Some(col) = c.get(self.grid_mirror[i] as usize) {
                    self.mirror[i].color = *col;
                }
            }
        }
    }

    /// `TexMerge::RestoreSurface` reaching the device (`cells.md` §3.5.3): every
    /// surface a resident block names is re-uploaded from `textures` under
    /// its code, its block count kept. A NAMED code the map no longer holds is
    /// an error, as in [`Self::add_block`].
    ///
    /// **Item PB1.** A composite no resident block names and the new bake does not
    /// carry is dropped here, and [`Self::add_block`] uploads it again from the bake
    /// when a block next names it. Nothing is held for the region: a composite's
    /// lifetime is its land cells' refcount (`world/cells.md` §3.5.2.1 / §3.5.2.2,
    /// A·R366 / A·R436 — HH9's "the entry is the region's" reading is retired; item
    /// TC1 built the refcount, [`Self::retain_textures`] the device half).
    pub fn rebake_textures(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &HashMap<u32, Arc<RgbaImage>>,
    ) -> Result<(), RendererError> {
        let codes: Vec<u32> = self.textures.keys().copied().collect();
        for code in codes {
            let Some(img) = textures.get(&code) else {
                let named = self.textures.get(&code).is_some_and(|t| t.refs > 0);
                if named {
                    return Err(RendererError::MissingTexture(code));
                }
                self.textures.remove(&code);
                continue;
            };
            // Item MM4: the CPU copy is the re-baked one; a device copy that exists is re-made
            // from it (`world/cells.md` §3.5.3: re-baked in place), one that does not waits for
            // the cell's next draw.
            if let Some(t) = self.textures.get_mut(&code) {
                t.cpu = Arc::clone(img);
                if t.bind.is_some() {
                    t.bind = Some(upload_texture(device, queue, &self.texture_layout, img));
                }
            }
        }
        Ok(())
    }

    /// **The pre-PB1 re-bake, kept for `parity portal-arrival`'s sabotage arm
    /// and called by nothing else.** It is what [`Self::rebake_textures`] did
    /// until item PB1: every composite the device holds must be in `textures`,
    /// or the whole re-bake refuses. Item HH9 made the device keep a composite
    /// past its last reference, and a scene with no landscape carries no
    /// texture map — so this body refused the portal's arrival in a sealed
    /// cell and `WorldGpu::rebuild_scene` never reached the cells.
    pub fn rebake_textures_strict_pre_pb1(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &HashMap<u32, Arc<RgbaImage>>,
    ) -> Result<(), RendererError> {
        let codes: Vec<u32> = self.textures.keys().copied().collect();
        for code in codes {
            let img = textures
                .get(&code)
                .ok_or(RendererError::MissingTexture(code))?;
            if let Some(t) = self.textures.get_mut(&code) {
                t.cpu = Arc::clone(img);
                if t.bind.is_some() {
                    t.bind = Some(upload_texture(device, queue, &self.texture_layout, img));
                }
            }
        }
        Ok(())
    }

    /// `CLandBlock::release_all` on a slot that fell off the table
    /// (`cells.md` §3.8 step 4): the block's cells leave both orders, its slot
    /// and row are freed, and a texture no resident block names any more is
    /// dropped. Returns whether the block was resident.
    pub fn remove_block(&mut self, block_word: u32) -> bool {
        let Some(slot) = self.slot_of.remove(&block_word) else {
            return false;
        };
        // A block names a texture once per batch, however many cells use it.
        //
        // **Item TC1 — the device reference is dropped here; the TEXTURE goes with
        // its composite.** `world/cells.md` §3.5.2.1: a block leaving the grid does
        // not tear its cells down — it parks on LAND_BLOCK's free list and keeps its
        // composites — and a composite dies at `lcell_count` 0 with its device
        // texture in the same call. So this count only says which composites a
        // DRAWN block names; [`Self::retain_textures`] drops the ones no drawn block
        // names whose composite the scene no longer holds (HH9's "kept for the
        // region" reading is retired).
        for tex in self.textures_of(slot) {
            if let Some(t) = self.textures.get_mut(&tex) {
                t.refs = t.refs.saturating_sub(1);
            }
        }
        for i in 0..BLOCK_CELLS {
            self.cells[slot * BLOCK_CELLS + i] = None;
            self.cell_at[slot * BLOCK_CELLS + i] = NO_CELL;
        }
        self.free_slots.push(slot);
        if let Some(row) = self.row_of.remove(&block_word) {
            self.row_used[row as usize] = false;
            self.free_rows.push(row);
        }
        self.invalidate_orders();
        true
    }

    /// Both index orders are stale once the resident set changed: the
    /// batched one is rebuilt by [`Self::commit`], §4.3.2's by the next
    /// [`Self::set_order`] (its early-out compares cell indices, and a reused
    /// slot's indices now mean another block's cells).
    fn invalidate_orders(&mut self) {
        self.batched_dirty = true;
        self.ordered.clear();
        self.order_pos = vec![0];
        // Item MM3: the stream's cells may now name another block's slot.
        self.stream_holds = StreamHolds::Nothing;
    }

    /// Rebuild the texture-batched cell list after adds/removes: texture ascending,
    /// then block word ascending, then the block's cells in piece order — the
    /// order a merged [`crate::terrain::build_terrain_gpu_blocks`] over the
    /// resident blocks in block-word order lays its vertices out, so
    /// [`Self::record`] rasterises the same triangles in the same order as the
    /// one-buffer path it replaces. Item MM3: a CPU list; [`Self::set_batched`] writes it.
    pub fn commit(&mut self, _device: &wgpu::Device) {
        if !self.batched_dirty {
            return;
        }
        self.batched_dirty = false;
        let mut by_tex: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        let mut blocks: Vec<(u32, usize)> = self.slot_of.iter().map(|(b, s)| (*b, *s)).collect();
        blocks.sort_unstable();
        for (_, slot) in blocks {
            for i in 0..BLOCK_CELLS {
                let at = slot * BLOCK_CELLS + i;
                if let Some(c) = &self.cells[at] {
                    by_tex.entry(c.code).or_default().push(at);
                }
            }
        }
        let mut list: Vec<usize> = Vec::new();
        let mut runs = Vec::with_capacity(by_tex.len());
        for (tex, v) in by_tex {
            let start = list.len();
            list.extend(v);
            runs.push((tex, start..list.len()));
        }
        self.batched = runs;
        self.batched_cells = list;
        if self.stream_holds == StreamHolds::Batched {
            self.stream_holds = StreamHolds::Nothing;
        }
    }

    /// **Item MM3** — write `cells`' vertices end to end into the stream from vertex 0 (the
    /// frame's `DrawPrimitiveUP` copies); `pos` takes each cell's first vertex (one past the end
    /// last). [DERIVED — platform (item MM6): wgpu has no `DrawPrimitiveUP`; the frame's per-cell
    /// hand-overs are ONE upload.] **Item MM6** (`world/memory.md` S11.1, §3.6 X7 / X8): the stream is made for this
    /// frame at exactly these vertices, and the delta table at exactly the blocks they are in
    /// (each vertex's row renumbered into it); both replace the last frame's — nothing sized by
    /// a past frame is kept.
    fn install(&mut self, device: &wgpu::Device, cells: &[usize], pos: &mut Vec<u32>) {
        let mut scratch = std::mem::take(&mut self.stream_scratch);
        scratch.clear();
        pos.clear();
        for &c in cells {
            pos.push(scratch.len() as u32);
            if let Some(Some(e)) = self.cells.get(c) {
                scratch.extend_from_slice(
                    &self.mirror[e.vertices.start as usize..e.vertices.end as usize],
                );
            }
        }
        pos.push(scratch.len() as u32);
        // The frame's delta rows: the resident rows these vertices name, in first-use order.
        // Item RR4: the map is kept and only the frame's own rows are reset after.
        let mut frame_row = std::mem::take(&mut self.frame_row_of);
        if frame_row.len() < self.blocks.len() {
            frame_row.resize(self.blocks.len(), u32::MAX);
        }
        self.frame_rows.clear();
        for v in scratch.iter_mut() {
            let r = v.block as usize;
            if r < self.blocks.len() && frame_row[r] == u32::MAX {
                frame_row[r] = self.frame_rows.len() as u32;
                self.frame_rows.push(v.block);
            }
            v.block = if r < self.blocks.len() {
                frame_row[r]
            } else {
                0
            };
        }
        for &r in &self.frame_rows {
            frame_row[r as usize] = u32::MAX;
        }
        self.frame_row_of = frame_row;
        let n = scratch.len();
        self.stream_len = n;
        self.stream = (n > 0).then(|| {
            self.bump_buffers();
            wgpu::util::DeviceExt::create_buffer_init(
                device,
                &wgpu::util::BufferInitDescriptor {
                    label: Some("terrain-stream"),
                    contents: bytemuck::cast_slice(&scratch[..n]),
                    usage: wgpu::BufferUsages::VERTEX,
                },
            )
        });
        // One `vec4` per frame row; never zero-sized (wgpu refuses), and no vertex reads past it.
        let deltas = self.viewer.get().map_or_else(
            || vec![[0.0f32; 4]; self.frame_rows.len().max(1)],
            |viewer| self.frame_delta_rows(viewer),
        );
        self.bump_buffers();
        let table = wgpu::util::DeviceExt::create_buffer_init(
            device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("terrain-block-deltas"),
                contents: bytemuck::cast_slice(&deltas),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            },
        );
        let fam = terrain_family(device, self.format, self.prefs);
        self.globals_bind = Some(Self::globals_bind_of(
            device,
            &fam.globals_layout,
            &self.globals,
            &table,
        ));
        self.frame_deltas = Some(table);
        self.stream_scratch = scratch;
    }

    /// Item MM6: this frame's delta rows against `viewer_cell` (`camera.md` §3.13.2) — one per
    /// [`Self::frame_rows`] entry, at least one.
    fn frame_delta_rows(&self, viewer_cell: u32) -> Vec<[f32; 4]> {
        let words: Vec<u32> = self
            .frame_rows
            .iter()
            .map(|&r| self.blocks.get(r as usize).copied().unwrap_or(viewer_cell))
            .collect();
        let mut rows = crate::statics::block_deltas(&words, viewer_cell);
        if rows.is_empty() {
            rows.push([0.0; 4]);
        }
        rows
    }

    /// **Item MM3** — the texture-batched whole ([`Self::commit`]'s list) written into the
    /// stream for [`Self::record`]: a frame that draws the landscape batched (no §4.3.2 order
    /// planned) calls this before it records, every frame.
    pub fn set_batched(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        // Item MM4: every code the batched draw paints gets its device copy now (its first
        // draw, §3.1 step 6).
        let codes: Vec<u32> = self.batched.iter().map(|(t, _)| *t).collect();
        for c in codes {
            self.ensure_device_copy(device, queue, c);
        }
        let cells = std::mem::take(&mut self.batched_cells);
        let mut pos = std::mem::take(&mut self.batched_pos);
        self.install(device, &cells, &mut pos);
        self.batched_cells = cells;
        self.batched_pos = pos;
        self.stream_holds = StreamHolds::Batched;
    }

    /// The textures the block in `slot` names — one per batch, read off its
    /// cells (a cell names its batch's texture).
    fn textures_of(&self, slot: usize) -> Vec<u32> {
        let mut v: Vec<u32> = (0..BLOCK_CELLS)
            .filter_map(|i| self.cells[slot * BLOCK_CELLS + i].as_ref().map(|c| c.code))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Write the frame's view→clip matrix (column-major, as glam stores it;
    /// in the VIEWER's block space) and this frame's block-delta table
    /// against `viewer_cell` — `Render::viewer_pos.objcell_id`. Every frame,
    /// not on a block change (`camera.md` §3.13.5).
    pub fn set_view_proj(&self, queue: &wgpu::Queue, vp: Mat4, viewer_cell: u32) {
        // §3.7.1: `BeginScene`'s one mip LOD bias, every frame (−1.4 iff
        // Sharp, else 0.0), beside the view-projection.
        let mut g = [0f32; 20];
        g[..16].copy_from_slice(&vp.to_cols_array());
        g[16] = self.prefs.lod_bias();
        // Item PF1: each range is written only when its bytes change.
        crate::statics::write_if_changed(
            None,
            queue,
            &self.globals,
            0,
            bytemuck::cast_slice(&g),
            &self.last_globals,
        );
        // Item MM6: the frame's delta rows, into the frame's table (and remembered for the
        // next upload, which writes its own).
        self.viewer.set(Some(viewer_cell));
        if let Some(table) = &self.frame_deltas {
            let rows = self.frame_delta_rows(viewer_cell);
            self.bump_writes();
            queue.write_buffer(table, 0, bytemuck::cast_slice(&rows));
        }
    }

    /// `lighting.md` §3.8: this frame's fog states and the eye the radial
    /// distance is measured from, after the LOD bias ([`Self::set_view_proj`]
    /// writes the first 80 bytes and never these). A renderer nobody calls this
    /// on keeps the zeroed buffer — FOGENABLE off.
    pub fn set_fog(&self, queue: &wgpu::Queue, fog: &crate::fog::FogFrame) {
        crate::statics::write_if_changed(
            None,
            queue,
            &self.globals,
            80,
            bytemuck::cast_slice(&fog.uniform()),
            &self.last_fog,
        );
    }

    /// The landblocks this terrain is measured from, in delta-table order
    /// (a freed row keeps its last word).
    pub fn blocks(&self) -> &[u32] {
        &self.blocks
    }

    /// Record the whole resident landscape into an already-begun opaque pass
    /// as one texture-batched list ([`Self::commit`]'s order). The indoor
    /// landscape pass and the outdoor frame's sabotage arm draw this way; the
    /// outdoor frame draws [`TerrainRenderer::record_ordered`].
    /// Item MM3: from the stream as [`Self::set_batched`] wrote it; a stream holding this
    /// frame's §4.3.2 order instead draws that order whole.
    pub fn record(&self, pass: &mut wgpu::RenderPass<'_>) {
        match self.stream_holds {
            StreamHolds::Ordered => return self.record_ordered(pass, 0, self.ordered.len()),
            StreamHolds::Nothing => return,
            StreamHolds::Batched => {}
        }
        let (Some(buf), Some(globals)) = (&self.stream, &self.globals_bind) else {
            return;
        };
        // Item RR2: through the pass's one shadow (`crate::passbinds`).
        crate::passbinds::pipeline(pass, &self.pipeline);
        crate::passbinds::group(pass, 0, globals);
        crate::passbinds::vertex(pass, buf);
        let len = self.stream_len as u32;
        for (tex, run) in &self.batched {
            let Some(bind) = self.textures.get(tex).and_then(|t| t.bind.as_ref()) else {
                continue;
            };
            // Item GS3: one draw per run of the texture's cells sharing an address mode.
            let mut i = run.start;
            while i < run.end {
                let wrap = self.wrap_of(self.batched_cells[i]);
                let mut j = i + 1;
                while j < run.end && self.wrap_of(self.batched_cells[j]) == wrap {
                    j += 1;
                }
                let (a, b) = (self.batched_pos[i].min(len), self.batched_pos[j].min(len));
                if a < b {
                    crate::passbinds::group(pass, 1, bind);
                    crate::passbinds::group(pass, 2, self.sampler_bind(wrap));
                    pass.draw(a..b, 0..1);
                }
                i = j;
            }
        }
    }

    /// Item GS3: the cell's `stippling` bit 0 (`world/cells.md` §3.5.1) — `false` for a slot
    /// past the store.
    fn wrap_of(&self, cell: usize) -> bool {
        self.cells
            .get(cell)
            .and_then(|c| c.as_ref())
            .is_some_and(|c| c.wrap)
    }

    /// **Item GS3** — the stage-0 sampler group for a land cell: `D3DTADDRESS_WRAP` on both axes
    /// when its `stippling` bit 0 is set, `D3DTADDRESS_CLAMP` when clear (`render/pipeline.md`
    /// §3.7.1). Bound per run of cells; the pass's shadow (`crate::passbinds`) skips a repeat.
    fn sampler_bind(&self, wrap: bool) -> &wgpu::BindGroup {
        if wrap {
            &self.wrap_bind
        } else {
            &self.clamp_bind
        }
    }

    /// **Item PF4 — `landPolysDraw`'s eye-side test** (`world/cells.md` §3.9(d), ~1546): each of
    /// the cell's two triangles is tested against the eye, and the pair, the one front-facing
    /// triangle, or nothing is drawn. `false` = both triangles face away: the cell submits no
    /// terrain. The test runs on the DRAWN plane (the mirror's `z − zFightTerrainAdjust`
    /// vertices), so it removes exactly the triangles the pipeline's back-face cull
    /// (`cull_mode = Back`, `front_face = Ccw`) discards; a triangle within `F_EPSILON` of the
    /// eye is kept (it covers no pixel either way). `eye` is in the cell's block frame.
    /// **Item RR4:** on the planes stored with the block ([`Self::cell_planes`]),
    /// `Plane::which_side2`'s `n · eye + d` (`render/pipeline.md` §3.10.9 W11) — no cross
    /// product or normalize per frame.
    pub fn cell_faces_eye(&self, t: usize, eye: glam::Vec3) -> bool {
        let Some(Some(e)) = self.cells.get(t) else {
            return false;
        };
        let tris = ((e.vertices.end - e.vertices.start) / 3).min(2) as usize;
        self.cell_planes[t][..tris].iter().any(|&[x, y, z, d]| {
            glam::Vec3::new(x, y, z).dot(eye) + d >= -ac_world::inview::F_EPSILON
        })
    }

    /// The uploaded land cell `(cx, cy)` of block `block_word` (`0xXXYY`).
    pub fn cell_of(&self, block_word: u32, cx: u8, cy: u8) -> Option<usize> {
        let slot = self.block_slot(block_word)?;
        self.cell_in(slot, cx, cy)
    }

    /// **Item RR4** — the block's CPU slot (`0xXXYY`), for [`Self::cell_in`]: one lookup per
    /// block the frame walks.
    pub fn block_slot(&self, block_word: u32) -> Option<usize> {
        self.slot_of.get(&block_word).copied()
    }

    /// **Item RR4** — land cell `(cx, cy)` of the block in `slot`, by index ([`Self::cell_at`]).
    pub fn cell_in(&self, slot: usize, cx: u8, cy: u8) -> Option<usize> {
        if cx >= 8 || cy >= 8 {
            return None;
        }
        self.cell_at
            .get(slot * BLOCK_CELLS + cx as usize * 8 + cy as usize)
            .copied()
            .filter(|&i| i != NO_CELL)
            .map(|i| i as usize)
    }

    /// Install this frame's `world/portals.md` §4.3.2 order — the drawn cells, far first.
    /// **Item MM3:** every frame, their vertices go into the stream end to end
    /// (`landPolyDraw` → `DrawPrimitiveUP`, `render/pipeline.md` §3.10.9 W11: *"the vertices
    /// go up from user memory every frame"*); no index buffer is kept.
    pub fn set_order(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, cells: &[usize]) {
        // Item MM4 (`world/memory.md` §3.1 step 6 / §3.4): a composite's device copy is made at
        // its cell's FIRST DRAW — here, for the codes of the cells this frame draws, none before.
        let codes: Vec<u32> = cells
            .iter()
            .filter_map(|&c| self.cells.get(c).and_then(|c| c.as_ref()).map(|c| c.code))
            .collect();
        for c in codes {
            self.ensure_device_copy(device, queue, c);
        }
        let mut pos = std::mem::take(&mut self.order_pos);
        self.install(device, cells, &mut pos);
        self.order_pos = pos;
        self.ordered.clear();
        self.ordered.extend_from_slice(cells);
        self.stream_holds = StreamHolds::Ordered;
    }

    /// `DrawLandCell` for the ordered cells `[from, to)` of
    /// [`TerrainRenderer::set_order`]: one draw per run of consecutive cells
    /// painted by the same texture under the same address mode (item GS3), from the stream. The GPU rasterises a draw's
    /// triangles in vertex order, so a run IS those cells in that order — the
    /// order is §4.3.2's, not re-sorted by texture.
    pub fn record_ordered(&self, pass: &mut wgpu::RenderPass<'_>, from: usize, to: usize) {
        if self.stream_holds != StreamHolds::Ordered {
            return;
        }
        let (Some(buf), Some(globals)) = (&self.stream, &self.globals_bind) else {
            return;
        };
        let to = to.min(self.ordered.len());
        if from >= to {
            return;
        }
        let len = self.stream_len as u32;
        // Item RR2: through the pass's one shadow (`crate::passbinds`).
        crate::passbinds::pipeline(pass, &self.pipeline);
        crate::passbinds::group(pass, 0, globals);
        crate::passbinds::vertex(pass, buf);
        // Item GS3: a run is consecutive cells sharing the texture AND the address mode.
        let key_of = |i: usize| {
            self.cells
                .get(self.ordered[i])
                .and_then(|c| c.as_ref())
                .map(|c| (c.code, c.wrap))
        };
        let mut i = from;
        while i < to {
            let key = key_of(i);
            let mut j = i + 1;
            while j < to && key_of(j) == key {
                j += 1;
            }
            let (a, b) = (self.order_pos[i].min(len), self.order_pos[j].min(len));
            if let Some((bind, wrap)) = key
                .and_then(|(t, w)| Some((self.textures.get(&t)?.bind.as_ref()?, w)))
                .filter(|_| a < b)
            {
                crate::passbinds::group(pass, 1, bind);
                crate::passbinds::group(pass, 2, self.sampler_bind(wrap));
                pass.draw(a..b, 0..1);
            }
            i = j;
        }
    }
}

/// The frame envelope (pipeline.md §3.6): clear color + depth (to far),
/// then opaque terrain, then opaque statics (depth write on), then the
/// deferred translucent pass — `FlushAlphaList(0.0)` after ALL opaque
/// geometry: the clip list first, then the alpha list, each in insertion
/// order with no sort (material.md §3.6).
pub fn draw_frame(
    encoder: &mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    terrain: &TerrainRenderer,
    statics: Option<&StaticsRenderer>,
    dynamics: Option<&StaticsRenderer>,
) {
    record_world(
        encoder,
        color,
        depth,
        Some(CLEAR_COLOR),
        &WorldPass {
            terrain,
            statics,
            cells: None,
            dynamics,
            viewport: None,
            landscape: LandscapeGuard::Open,
            depth_clear_between: false,
            portal_stamp: None,
            building_stamp: None,
            interleave: None,
            cell_clip: None,
            sky: None,
            sky_after: None,
            sky_views: None,
        },
    );
}

/// `world/portals.md` §4.3 (c)+(d)'s guard over the whole landscape pass, in
/// the three states a frame can be in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandscapeGuard {
    /// `outside_view.view_count == 0` — the landscape does not draw at all.
    /// Standing in a room with no line of sight out, which before B.11 drew a
    /// whole landblock ring through the floor.
    Closed,
    /// Outdoors: the pass runs over the whole viewport. There is no portal
    /// region at all, because the landscape IS the pass the portals are
    /// reached from (§4.3 (f)).
    Open,
    /// Indoors with a doorway in view (`outside_view.view_count != 0`): the
    /// pass runs over the whole viewport too — the outside region narrows it
    /// only as (d)'s `block_check` accept / reject per landblock and land cell
    /// (`world/cells.md` §3.8.2), never as a scissor (item PV1; terrain
    /// polygons are clipped by the rasteriser's frustum alone, §8.1 (g)).
    /// The rect, at framebuffer coordinates, is the bounding box of the outside
    /// region and is read ONLY by a building's doorway STAMP drawn inside this
    /// pass: `DrawPortalPolyInternal` runs its polygon through
    /// `polyClipFinish` against the view in force (§8.1 (d)/(g)), which the
    /// rect stands in for (declared at `ac_world::pview`).
    Outside(u32, u32, u32, u32),
}

/// The clear every world pass starts from: opaque BLACK. `world/envcell.md`
/// §3.11.2 (A·R119): retail clears the colour buffer to black every frame;
/// `render/sky.md` §3.9: the sky is geometry drawn over it (§3.2), so black is
/// what shows only where neither the sky box nor the landscape covers the
/// pixel — or on a frame that draws no sky (indoors with no outside view).
/// Named once so the windowed path and the offline captures cannot drift apart.
pub const CLEAR_COLOR: wgpu::Color = wgpu::Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

/// One frame's world draw, as `world/portals.md` §4.3 orders it.
pub struct WorldPass<'a> {
    pub terrain: &'a TerrainRenderer,
    /// The landscape half: the blocks' statics, and the building interiors.
    pub statics: Option<&'a StaticsRenderer>,
    /// The resident interior cells, recorded after `statics` in every group —
    /// the order one merged list used to have. Kept as its own list so a cell
    /// crossing re-uploads the rooms and not the landscape.
    pub cells: Option<&'a StaticsRenderer>,
    pub dynamics: Option<&'a StaticsRenderer>,
    /// The device viewport `(x, y, w, h)` in framebuffer pixels — the clamped
    /// game view. `None` means the whole attachment, which is every offline
    /// capture.
    pub viewport: Option<(f32, f32, f32, f32)>,
    /// §4.3 (c)+(d): whether, and through what, the LANDSCAPE half draws.
    /// Build it with [`crate::statics::landscape_guard_of`], never by hand —
    /// the "no clip armed" case must come out [`LandscapeGuard::Open`] and not
    /// closed.
    pub landscape: LandscapeGuard,
    /// §4.3 (g): clear the DEPTH buffer between the landscape half and the
    /// cells, and nothing else — `Clear(4, …)` is `D3DCLEAR_ZBUFFER` alone, so
    /// the colour the landscape just painted stays. It is what stops an
    /// interior floor z-fighting with the ground at the same height, and a
    /// client that skips it *"gets grass through the floorboards"*.
    ///
    /// It sits INSIDE (c)'s guard, so a caller passes `true` only on a frame
    /// whose landscape half actually ran.
    pub depth_clear_between: bool,
    /// §4.3 (h) / `envcell.md` §3.11's pass 1: the blank portal polygons, and
    /// the clip that orders and scissors them. Recorded immediately after (g)'s
    /// depth clear and before the cells, because that is where the guard puts
    /// pass 1 — so it is meaningful only on a frame that has the clear, which
    /// is the same condition.
    pub portal_stamp: Option<&'a crate::portalstamp::PortalStamp>,
    /// §4.3 (i) / §5.5's pass 1: the BUILDING doorway polygons under `maxZ1`
    /// (the far plane), `DEPTHTEST_ALWAYS` with depth write, no depth bias.
    /// Read ONLY by the outdoor frame's sabotage arm (no [`Self::interleave`]):
    /// the whole terrain first, then every doorway stamped at once — `2e7904a`'s
    /// shape, which punches a farther building's doorway through a nearer hill.
    /// Production stamps each building inside [`Self::interleave`].
    pub building_stamp: Option<&'a crate::portalstamp::PortalStamp>,
    /// `world/portals.md` §4.3.2(g)'s frame loop for an OUTDOOR frame — the
    /// production path. `None` records the sabotage arm above.
    pub interleave: Option<Interleave<'a>>,
    pub cell_clip: Option<&'a crate::statics::CellClip>,
    /// `render/sky.md` §3.2: `GameSky::Draw(0)` — the sky pass, first inside
    /// `LScape::draw`, before any landblock, under the landscape's guard (a
    /// [`StaticsRenderer::new_sky_pass`] renderer). `None`: no sky this frame.
    pub sky: Option<&'a StaticsRenderer>,
    /// `render/sky.md` §3.2: `GameSky::Draw(1)` — `after_sky_cell`, `LScape::draw`'s
    /// last step, after every landblock and before the caller's alpha drain
    /// (`material.md` §3.6: `PView::DrawCells` / the frame end flush AFTER
    /// `LScape::draw`), under the same state and the same outside view as
    /// [`Self::sky`]. `None`: weather off, the player indoors, or nothing in
    /// the cell.
    pub sky_after: Option<&'a StaticsRenderer>,
    /// §3.3: an indoor frame's outside view — the per-view planes the sky's
    /// whole-mesh accept/reject runs against. `None` outdoors.
    pub sky_views: Option<&'a [Vec<glam::Vec4>]>,
}

/// One step of `world/portals.md` §4.3.2(g)'s frame loop, planned by the
/// caller from the §4.3.2 order and the frame's registrations.
#[derive(Debug, Clone, PartialEq)]
pub enum LandStep {
    /// `DrawLandCell` for the ordered cells `[from, to)` of the terrain's
    /// installed order ([`TerrainRenderer::set_order`]) — cells with nothing
    /// to sort run together.
    Terrain { from: usize, to: usize },
    /// `DrawSortCell(cell)` — for each building registered in the cell (an
    /// index into [`Interleave::buildings`]) `DrawBuilding`: the doorway stamp,
    /// the rooms reached through it, then the shell (§4.3 (i), §4.3.1(2)) —
    /// then `DrawObjCell(cell)`: the objects registered in the cell, each part
    /// drawn by the FIRST cell that holds it (§4.3.2(j)).
    ///
    /// **Item LV1** — `in_view`: the cell's `in_view` word is not `OUTSIDE`
    /// (`world/cells.md` §3.8.2(k)). `DrawBlock`'s pass 1 (`UpdateObjCell` +
    /// the shadow-part sort) runs only for a cell in view; pass 2's object
    /// draw runs for every cell of a submitted block (`alwaysDrawObjects` is
    /// the image constant 1), so a `false` here skips the sort and the cell
    /// arm and still draws the objects with the state they hold.
    ///
    /// **Item RR1** — `objects`: the slot of the cell's object list in each renderer of the
    /// walk (`[statics, dynamics]`, [`crate::statics::StaticsRenderer::land_list`]), taken
    /// where the step is made, so `DrawObjCell` reaches the list by index (W13).
    Sort {
        cell: u32,
        buildings: Vec<usize>,
        in_view: bool,
        objects: [Option<u32>; 2],
    },
}

/// The outdoor frame's §4.3.2 interleave: the steps, the building stamp, and
/// per building (keyed by its LAND cell, §3.8.1(f)) the clip its own doorway
/// walk produced.
/// [DERIVED — platform] **Item LW1** — the recorder's per-frame lists, one set reused across
/// frames (the derived ledger's platform row): the per-cell halves, the merged
/// opaque order, the run under encode, the deferred list and the frame stamp.
/// Retail's `DrawBlock` walks each cell's persistent `shadow_part_list` in
/// place (`cells.md` §3.8.3); ours needs an output order per cell for the
/// encoder, and these are its buffers — allocated once, cleared per use.
#[derive(Default)]
pub struct RecordScratch {
    pub cell_objs: Vec<crate::statics::CellObjects>,
    pub filled: Vec<bool>,
    pub opaque: Vec<(usize, usize)>,
    pub run: Vec<usize>,
    pub alpha: crate::statics::AlphaLists,
    pub stamp: crate::statics::Stamp,
    /// **Item RORD1** — the cells' ONE part lists across both renderers, each kept from frame
    /// to frame ([`MergedCell`]), indexed by the DYNAMICS renderer's list slot (a cell holds
    /// one only while a dynamic part is filed there; a re-given slot names its new cell).
    pub merged: Vec<MergedCell>,
    /// Item RORD1: a merged list's patch sets and its walk's sequence, reused.
    pub merge_set: std::collections::HashSet<(u8, usize)>,
    pub merge_old: std::collections::HashSet<(u8, usize)>,
    pub merge_seq: Vec<(usize, usize, usize)>,
    /// **Item RORD2** — the rooms' ONE part lists across renderers ([`EnvHold`]).
    pub env: EnvHold,
    /// **Item CMPFIX1** — how many [`MergedCell`]s rebuilt on a renumber epoch since the last
    /// [`Self::take_epoch_rebuilds`].
    pub epoch_rebuilds: u32,
}

impl RecordScratch {
    /// **Item CMPFIX1** — `(land cells, EnvCells)`: the kept lists rebuilt from their cell's
    /// filing because a renderer's [`crate::statics::StaticsRenderer::compact`] renumbered its
    /// parts, since the last call; both counters reset.
    pub fn take_epoch_rebuilds(&mut self) -> (u32, u32) {
        (
            std::mem::take(&mut self.epoch_rebuilds),
            std::mem::take(&mut self.env.epoch_rebuilds),
        )
    }
}

/// **Item RORD2 — one EnvCell's `shadow_part_list` when more than one renderer files parts
/// in it** (`world/envcell.md` §3.13.2.1(j)/(k): `DrawObjCellForDummies` sorts "the cell's
/// OWN, PERSISTENT array" in place, so the pre-sort order is the LAST sort's output). Ours files
/// a room's statics (the cells renderer) and its dynamics in separate lists; this is their one
/// list, `(renderer, part)`: made in append order (each renderer's list in turn, statics
/// before dynamics), patched only after a renderer's filing word moved (a part that left goes,
/// the rest keep their places; a part that entered is appended), re-sorted in place by
/// [`crate::statics::insertion_sort`] each time the walk draws the cell, and walked in order.
///
/// [DERIVED — platform] as [`MergedCell`]: retail's list is the cell's member; ours lives
/// beside the renderers' lists, keyed by cell id. An entry lives while some renderer files
/// parts in its cell (retail's list lives with its cell); the map is pruned to that only when
/// it has doubled since the last prune, never per frame.
///
/// **Item CMPFIX1** — a list is keyed by part NUMBER, and a compaction renumbers parts without
/// a filing change; on a renderer's renumber epoch moving, the list is rebuilt from the
/// filing (as when first made) before it is read, never patched by its stale numbers.
#[derive(Default)]
pub struct EnvHold {
    cells: std::collections::HashMap<u32, EnvMerged>,
    /// Item CMPFIX1: lists rebuilt on a renumber epoch ([`RecordScratch::take_epoch_rebuilds`]).
    epoch_rebuilds: u32,
    prune_at: usize,
    now: std::collections::HashSet<(u8, usize)>,
    old: std::collections::HashSet<(u8, usize)>,
    seq: Vec<(usize, usize, usize)>,
}

#[derive(Default)]
struct EnvMerged {
    gens: Vec<u32>,
    /// Item CMPFIX1: each renderer's renumber epoch the list's part numbers were read under.
    epochs: Vec<u32>,
    order: Vec<(u8, usize)>,
}

/// **Item RORD1 — one land cell's `shadow_part_list` when BOTH renderers file parts in it**
/// (`world/envcell.md` §3.13.2.1(j): the sort "runs IN PLACE on the cell's OWN, PERSISTENT
/// array", so the pre-sort order is the LAST sort's output; `render/pipeline.md` §3.10.9 W9 /
/// W13, (d): the frame writes "the part list's ORDER (W9, in place)"). Ours files a cell's
/// statics and dynamics in two renderers' lists; this is their one list, `(renderer, part)`
/// in retail's order: made from the two lists in append order (the statics, filed at block
/// load, then the dynamics), patched only when a list's content word changes (a part left: it
/// goes, the rest keep their places; a part entered: appended), and re-sorted in place by
/// [`crate::statics::insertion_sort`] each frame its cell is in view. The draw walks it.
///
/// [DERIVED — platform] retail's list is the cell's member; ours lives beside the two
/// renderers' lists and is reached by the dynamics list's slot. Its order and content are the
/// one list's; within each renderer it agrees with that renderer's own (W9-sorted) list.
///
/// **Item CMPFIX1** — `order` holds part NUMBERS, which a compaction renumbers without moving
/// a list's length (so `gens` stays); when either renderer's renumber epoch moved, the list is
/// rebuilt from the two lists (as when first made) before it is read, never patched.
#[derive(Default)]
pub struct MergedCell {
    cell: u32,
    slots: [u32; 2],
    gens: [u32; 2],
    epochs: [u32; 2],
    order: Vec<(u8, usize)>,
}

pub struct Interleave<'a> {
    pub steps: &'a [LandStep],
    /// **Item LW1** — the frame's reused record lists ([`RecordScratch`]).
    pub scratch: &'a std::cell::RefCell<RecordScratch>,
    /// The building stamp, armed with this frame's drawn doorways in their emission sequence
    /// (`world/portals.md` §5.3.1's chain law, §5.4's sidedness gate applied; item RR4:
    /// [`crate::portalstamp::PortalStamp::set_view_regions`]).
    pub stamp: &'a crate::portalstamp::PortalStamp,
    pub buildings: &'a [(u32, crate::statics::CellClip)],
    /// **Item SC2's sabotage knob**, for `parity building-flush` only: the
    /// pre-SC2 shape — a SECOND `FlushAlphaList(0.0)` per building, between
    /// its portal pass and its shell pass, where `material.md` §3.6's table has
    /// exactly one, before either. Production passes `false`.
    pub shell_flush_pre_sc2: bool,
}

/// Record one frame's world draw into `encoder`.
///
/// Two render passes when [`WorldPass::depth_clear_between`] is set and one
/// otherwise, because on a `wgpu` device a depth-only clear IS a pass boundary:
/// the second pass loads the colour attachment and clears only depth.
///
/// Within each half the order is `render/pipeline.md` §3.6's and is not an
/// arrangement of convenience — every opaque subset first, the translucent ones
/// flushed after all of them, so a dynamics list that flushed its own alpha
/// before the statics' opaque entries would blend against a half-drawn frame.
pub fn record_world(
    encoder: &mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    color_clear: Option<wgpu::Color>,
    w: &WorldPass<'_>,
) {
    // Item DE2: the passes below are tracked; none is once this returns.
    let _tracked = crate::passbinds::Tracked;
    // Item RW5: the record lists of a frame recorded with no interleave (its scratch).
    let mut local_scratch = RecordScratch::default();
    let begin = |encoder: &mut wgpu::CommandEncoder,
                 label: &'static str,
                 col: Option<wgpu::Color>|
     -> wgpu::RenderPass<'static> {
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: match col {
                        Some(c) => wgpu::LoadOp::Clear(c),
                        None => wgpu::LoadOp::Load,
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(DEPTH_CLEAR),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        // Items DE2 / RR2: a new pass binds nothing yet (`crate::passbinds`).
        crate::passbinds::begin_pass();
        pass.forget_lifetime()
    };
    // **Item RR2** — `render/pipeline.md` §3.10.9 (a) 3 / §3.10.9.1 (d): retail sets the viewport
    // ONCE per frame (`set_default_view`), and no world draw sets one of its own. Here: once per
    // render pass, as it opens (a pass boundary resets wgpu's viewport and scissor). Nothing in
    // these passes clips by a scissor (item PV1); a recorder's set of the same rect is suppressed
    // by the pass's shadow (`crate::passbinds`).
    let arm = |pass: &mut wgpu::RenderPass<'_>| {
        if let Some((x, y, vw, vh)) = w.viewport {
            crate::passbinds::viewport(pass, x, y, vw, vh);
            crate::passbinds::scissor(pass, (x as u32, y as u32, vw as u32, vh as u32));
        }
    };
    {
        let mut pass = begin(encoder, "world-landscape", color_clear);
        arm(&mut pass);
        // §4.3 (c): ONE guard covers `LScape::draw`, the statics standing on
        // it, and its `FlushAlphaList(0.0)` — drawn over the whole viewport
        // (item PV1: (d)'s region is the land view's accept / reject, never a
        // scissor).
        let open = match w.landscape {
            LandscapeGuard::Closed => false,
            LandscapeGuard::Open => true,
            LandscapeGuard::Outside(..) => true,
        };
        let lists = [w.statics, w.cells, w.dynamics];
        // `world/portals.md` §4.3.2(g)'s frame loop — every OUTDOOR frame, and
        // (item BW1, §4.3 (j)) every INDOOR frame whose doorway delivered an
        // outside region: (c)'s whole landscape pass, `DrawBuilding` included,
        // per cell in the §4.3.2 order (the land view's accept / reject), so a
        // farther building's doorway stamp never punches a nearer hill. An
        // indoor frame then continues into (g)'s depth clear and the cells.
        if w.interleave.is_some() || !w.depth_clear_between {
            if let Some(il) = &w.interleave {
                // `world/portals.md` §4.3.2(g): `for blk in block_draw_order:
                // for cell in cell_draw_order: DrawLandCell(cell);
                // DrawSortCell(cell)` — far to near, ONE frame-stamp
                // generation over the whole landscape and the rooms its
                // buildings reach (§4.3 (c): the counter's second bump sits in
                // the indoor walk's guard, which a building walk never opens).
                if open {
                    // `render/sky.md` §3.2: `LScape::draw`'s first step, the
                    // sky pass, before any landblock.
                    if let Some(s) = w.sky {
                        s.record_sky(&mut pass, w.sky_views);
                    }
                    // Item LW1: the frame's lists from the reused scratch, cleared.
                    let mut sc = il.scratch.borrow_mut();
                    let sc = &mut *sc;
                    let mut stamp = std::mem::take(&mut sc.stamp);
                    stamp.next_frame();
                    let mut alpha = std::mem::take(&mut sc.alpha);
                    alpha.clear();
                    let objs: [Option<&StaticsRenderer>; 2] = [w.statics, w.dynamics];
                    sc.cell_objs
                        .resize_with(objs.len(), crate::statics::CellObjects::default);
                    sc.filled.clear();
                    sc.filled.resize(objs.len(), false);
                    // `render/material.md` §3.6's table: `DrawBuilding` makes ONE
                    // `FlushAlphaList(0.0)`, "before the building's own geometry"
                    // — §3.7(j): "before either `CPhysicsPart::Draw` pass", the
                    // portal pass (the rooms) and the shell pass alike. Everything
                    // queued so far draws (the clip list, then the alpha list,
                    // each in insertion order) and the lists start empty. (Item
                    // SC2: this client flushed a second time between the two
                    // passes until SC2; that shape stays behind the knob.)
                    //
                    // Item RW4 — `FlushAlphaList(fraction)` (`render/pipeline.md` §3.10.9 W18,
                    // `render/material.md` §3.6): each list is held to its 3,000 entries at the
                    // append (item RR1), and the flush returns without drawing unless either
                    // list holds at least `fraction · 3000`. `DrawBuilding` passes 0.0;
                    // W10's per-cell flush passes 0.75 (phase 2).
                    //
                    // **Item PF7 / RR1** — each renderer's `FrameCtx` (the live player
                    // registration and family, the landscape views, the part matrices, the
                    // viewer) is taken ONCE per frame, here, and read by every step below —
                    // the cell walks, the shells, the rooms, the flushes. Nothing inside the
                    // step loop writes those lists (the pose writers are the App's, between
                    // frames), so the frame is the same one; no body below locks them again.
                    let ctxs = frame_ctxs(&objs);
                    // **Item RR1 — W18** (`render/pipeline.md` §3.10.9 W18 `[W14.thresh]`, (f) 7):
                    // the flush decides by its two counts; the caps were held at each append
                    // ([`crate::statics::AlphaLists::push`]).
                    let flush = |pass: &mut wgpu::RenderPass<'_>,
                                 alpha: &mut crate::statics::AlphaLists,
                                 building: u32,
                                 phase: u8,
                                 fraction: f32| {
                        let (n_clip, n_alpha) = alpha.counts();
                        let gate = fraction * crate::statics::AlphaLists::CAP as f32;
                        if (n_clip as f32) < gate && (n_alpha as f32) < gate {
                            return;
                        }
                        if let Some(s) = w.statics.filter(|s| s.trace_armed()) {
                            let mut ev = crate::statics::FlushEvent {
                                building,
                                phase,
                                clip: n_clip,
                                alpha: n_alpha,
                                room: 0,
                            };
                            for (_, a) in alpha.drain_order() {
                                if matches!(
                                    a.site(),
                                    crate::statics::SITE_ROOMS_ROOM
                                        | crate::statics::SITE_CLIPPED_ROOM
                                ) {
                                    ev.room += 1;
                                }
                            }
                            s.trace_flush(ev);
                        }
                        draw_alpha_lists(pass, &objs, &ctxs, alpha);
                    };
                    for step in il.steps {
                        match step {
                            LandStep::Terrain { from, to } => {
                                w.terrain.record_ordered(&mut pass, *from, *to);
                            }
                            LandStep::Sort {
                                cell,
                                buildings,
                                in_view,
                                objects,
                            } => {
                                for &b in buildings {
                                    let Some((key, clip)) = il.buildings.get(b) else {
                                        continue;
                                    };
                                    // §3.6: `DrawBuilding`'s one flush, first.
                                    // §4.3.1(3): the stamp never takes a depth
                                    // test, so it punches everything drawn
                                    // before it — this cell's own terrain
                                    // included — and nothing drawn after.
                                    flush(&mut pass, &mut alpha, *key, 0, 0.0);
                                    // Items BW1 / PV1 / BC2: indoors, the STAMP alone is
                                    // clipped to the outside region POLYGONS (its own
                                    // `polyClipFinish`, `PortalStamp::set_view_regions`);
                                    // what follows draws whole.
                                    il.stamp.record_key(&mut pass, *key);
                                    // **Item RW6** — `DrawCells(1)`: the SAME three-pass walk as
                                    // `DrawInside`'s (`world/portals.md` §5.6.2(a)) — every cell's
                                    // walls, then every cell's ONE part list merged across renderers
                                    // (LG4, U61), farthest first, under the frame's ONE stamp (a
                                    // building walk never bumps it, §4.3 (c)) and alpha list; the
                                    // frame's `ctxs` (PF7). Pass 1 (the blank portals) sits inside
                                    // the outside guard, which a building walk never opens (§4.3 (f)).
                                    draw_cells(
                                        &mut pass,
                                        &objs,
                                        &ctxs,
                                        clip,
                                        clip.order(),
                                        false,
                                        &mut stamp,
                                        &mut alpha,
                                        &mut sc.cell_objs,
                                        &mut sc.filled,
                                        &mut sc.opaque,
                                        &mut sc.run,
                                        &mut sc.env,
                                    );
                                    // No second flush before the shell (SC2):
                                    // what the rooms deferred waits for the next
                                    // building's flush or §4.3 (c)'s drain, like
                                    // any other deferred subset. The pre-SC2
                                    // shape, for the gate's sabotage arm only.
                                    if il.shell_flush_pre_sc2 {
                                        flush(&mut pass, &mut alpha, *key, 1, 0.0);
                                    }
                                    // §3.7(j): the shell pass's window — closed
                                    // once the portal pass drew a room
                                    // (`DrawEnvCell` clears `curr_detail_surface` on the
                                    // way out, `DrawPartCell` NULLs it at entry).
                                    let drew_room = !clip.drawn_cells().is_empty();
                                    if let (Some(s), Some(ctx)) = (w.statics, &ctxs[0]) {
                                        s.record_shells(
                                            &mut pass, ctx, *key, 0, &mut stamp, &mut alpha,
                                            !drew_room,
                                        );
                                    }
                                }
                                // **Item TP2 / item LG4 (U61)** — the cell's
                                // objects are ONE list, opaque and deferred alike,
                                // so they are sorted as one.
                                //
                                // `world/portals.md` §4.3.2(j): a cell's objects
                                // live in its own single `CPartCell`, and
                                // `world/envcell.md` §3.13.2.1(j)'s
                                // `CShadowPart::insertion_sort` orders that list
                                // **descending by `CYpt`** — farthest at index 0,
                                // `DrawPartCell` walking ascending, so the NEAREST
                                // part draws LAST. The sort is stable and "an equal
                                // key is inserted BEFORE the existing equal run",
                                // i.e. ties keep the list's own order — which for a
                                // block's statics against an object created later is
                                // the append order this loop already has (statics,
                                // then dynamics).
                                //
                                // Ours is two renderers over that one list. TP2
                                // merged the DEFERRED half (a town portal painted
                                // over the sign in front of it, `2b8835d`); LG4 the
                                // OPAQUE half, whose order decides an exactly
                                // coplanar tie under `material.md` §3.4's strict
                                // `Less` (the part drawn first keeps the pixel).
                                // Item LW1: each renderer's half into its reused
                                // list; the cell's own lists are read in place.
                                //
                                // **Item RR1** — W13: each renderer's list by the slot the
                                // step carries, under the frame's context (no lock, no
                                // lookup per cell). `n_halves` counts the halves that HOLD
                                // a part: W9 sorted each renderer's list in place, so a
                                // cell whose parts are all one renderer's is in order
                                // already, and only two non-empty halves are merged.
                                //
                                // **Item RORD1** — a cell whose parts are filed in BOTH
                                // renderers draws from its ONE list, kept from frame to
                                // frame and re-sorted in place (`envcell.md` §3.13.2.1(j),
                                // `pipeline.md` §3.10.9 W9 / W13): no fresh merge.
                                if let (
                                    [Some(ls), Some(ld)],
                                    [Some(s0), Some(s1)],
                                    [Some(c0), Some(c1)],
                                ) = (*objects, objs, ctxs.as_slice())
                                {
                                    draw_merged_cell(
                                        &mut pass,
                                        [s0, s1],
                                        [c0, c1],
                                        *cell,
                                        [ls, ld],
                                        *in_view,
                                        &mut stamp,
                                        &mut alpha,
                                        sc,
                                    );
                                    flush(&mut pass, &mut alpha, *cell, 2, CELL_FLUSH_FRACTION);
                                    continue;
                                }
                                let mut n_halves = 0usize;
                                for (rid, s) in objs.iter().enumerate() {
                                    sc.filled[rid] = false;
                                    if let (Some(s), Some(ctx)) = (s, &ctxs[rid]) {
                                        let half = &mut sc.cell_objs[rid];
                                        s.land_cell_objects_into(
                                            ctx,
                                            objects[rid],
                                            *cell,
                                            &mut stamp,
                                            half,
                                        );
                                        sc.filled[rid] = true;
                                        if !half.opaque.is_empty() || !half.deferred.is_empty() {
                                            n_halves += 1;
                                        }
                                    }
                                }
                                // §3.13.2.1(f)'s cell arm ties every key past 50 m:
                                // out there the list stands in append order and this
                                // renderer's per-part `CYpt` is not retail's key.
                                // Item LV1: an OUTSIDE cell's pass 1 never ran
                                // (`cells.md` §3.8.2(k)), so its list stands too.
                                // Item RR1: asked only of a cell with two halves to merge.
                                let ties = |c: u32| {
                                    objs.iter()
                                        .zip(&ctxs)
                                        .find_map(|(s, x)| s.zip(x.as_ref()))
                                        .is_some_and(|(s, x)| s.cell_ties(x, c))
                                };
                                let sort = *in_view && n_halves > 1 && !ties(*cell);
                                draw_cell_objects(
                                    &mut pass,
                                    &objs,
                                    &ctxs,
                                    *cell,
                                    &sc.cell_objs,
                                    &sc.filled,
                                    &mut sc.opaque,
                                    &mut sc.run,
                                    sort,
                                    &mut alpha,
                                );
                                // Item RW4 — W10: `DrawBlock`'s `FlushAlphaList(0.75)` after
                                // the cell (`::flush`, 0.75 — `pipeline.md` §3.10.9 (c)): it
                                // draws nothing until a list holds 2,250 entries.
                                flush(&mut pass, &mut alpha, *cell, 2, CELL_FLUSH_FRACTION);
                            }
                        }
                    }
                    // `render/sky.md` §3.2: `LScape::draw`'s third step, the
                    // weather pass, after the landblock list.
                    if let Some(s) = w.sky_after {
                        s.record_sky_cell(&mut pass, w.sky_views);
                    }
                    // **Item RR1** (`render/pipeline.md` §3.10.9 (g), A·R457): no draw of a
                    // part that no cell's list holds — a part reaches the device only through
                    // a cell's lists (+ the building shell + the sky).
                    // §4.3 (c)'s `FlushAlphaList(0.0)` after `LScape::draw`:
                    // every translucent subset, in the order it was submitted.
                    // `material.md` §3.6: the clip list first, then the alpha
                    // list, each in insertion order — one list of each for
                    // every object, so a clip subset submitted by a nearer
                    // cell still draws before a farther cell's alpha subset.
                    // Item RR1: each list was held to its 3,000 cap at the append (W18).
                    draw_alpha_lists(&mut pass, &objs, &ctxs, &mut alpha);
                    drop(ctxs);
                    // Item LW1: the lists back to the scratch for the next frame.
                    sc.stamp = stamp;
                    sc.alpha = alpha;
                }
                // `world/portals.md` §4.3 (c): only the landscape, (g)'s depth
                // clear and the blank-portal loop sit INSIDE the guard; passes 2
                // and 3 (`DrawEnvCell`, `DrawObjCellForDummies`) "sit after the
                // guard and do run every time" `DrawInside` runs. So an INDOOR
                // frame whose guard is CLOSED — nothing drawn above — still falls
                // through to the cells pass below (item BW3: after BW1 gave indoor
                // frames the interleave, this return fired for them too and the
                // room went black). Only an OUTDOOR frame ends here: `DrawInside`
                // never runs for it, and its rooms were drawn through the
                // doorways above (§4.3 (i)).
                if !w.depth_clear_between && w.landscape != LandscapeGuard::Closed {
                    return;
                }
            } else {
                // THE SABOTAGE ARM, never production: the terrain whole, then
                // every doorway stamped at once, then the rooms, then the shells
                // and the rest — `2e7904a`'s shape, which the `world-shot` row's
                // [W4] reads to show that §4.3.2's order is what keeps a farther
                // building's doorway from punching a nearer hill.
                if open {
                    if let Some(s) = w.sky {
                        s.record_sky(&mut pass, w.sky_views);
                    }
                    w.terrain.record(&mut pass);
                    if let Some(s) = w.building_stamp {
                        s.record_all(&mut pass);
                    }
                }
                // Item RW5: the rooms by `DrawCells`' walk, then the landscape group (cell
                // 0), into the ONE clip / alpha list; with no clip armed, every list whole.
                let sc = &mut local_scratch;
                match w.cell_clip {
                    Some(clip) => {
                        sc.stamp.next_frame();
                        // Item RR1: one context set for both walks and the flush.
                        let ctxs = frame_ctxs(&lists);
                        draw_cells(
                            &mut pass,
                            &lists,
                            &ctxs,
                            clip,
                            clip.order(),
                            true,
                            &mut sc.stamp,
                            &mut sc.alpha,
                            &mut sc.cell_objs,
                            &mut sc.filled,
                            &mut sc.opaque,
                            &mut sc.run,
                            &mut sc.env,
                        );
                        if open {
                            draw_cells(
                                &mut pass,
                                &lists,
                                &ctxs,
                                clip,
                                &[0],
                                true,
                                &mut sc.stamp,
                                &mut sc.alpha,
                                &mut sc.cell_objs,
                                &mut sc.filled,
                                &mut sc.opaque,
                                &mut sc.run,
                                &mut sc.env,
                            );
                        }
                        draw_alpha_lists(&mut pass, &lists, &ctxs, &mut sc.alpha);
                    }
                    None if open => {
                        for s in lists.into_iter().flatten() {
                            s.record(&mut pass);
                        }
                        for s in lists.into_iter().flatten() {
                            s.flush_alpha(&mut pass);
                        }
                    }
                    None => {}
                }
                return;
            }
        }
        // The batched indoor arm — only with no interleave planned (no resident
        // square yet); production's indoor look-out runs the interleave above.
        if open && w.interleave.is_none() {
            // §3.3: from inside, the sky is drawn when the walk saw outside —
            // each mesh accepted or rejected by the outside view's regions, like
            // the landscape behind it, and drawn whole (item PV1).
            if let Some(s) = w.sky {
                s.record_sky(&mut pass, w.sky_views);
            }
            w.terrain.record(&mut pass);
            // Item RW5: the landscape group (cell 0) under the walk's outside views, its
            // stamp generation the landscape half's, its deferred subsets into the ONE
            // clip / alpha list.
            let sc = &mut local_scratch;
            sc.stamp.next_frame();
            sc.alpha.clear();
            match w.cell_clip {
                Some(clip) => {
                    for s in lists.into_iter().flatten() {
                        s.mark_group(1);
                    }
                    let ctxs = frame_ctxs(&lists);
                    draw_cells(
                        &mut pass,
                        &lists,
                        &ctxs,
                        clip,
                        &[0],
                        true,
                        &mut sc.stamp,
                        &mut sc.alpha,
                        &mut sc.cell_objs,
                        &mut sc.filled,
                        &mut sc.opaque,
                        &mut sc.run,
                        &mut sc.env,
                    );
                }
                None => {
                    for s in lists.into_iter().flatten() {
                        s.record(&mut pass);
                    }
                }
            }
            // §3.2's pass 1, the end of `LScape::draw` — before `DrawCells`'
            // `FlushAlphaList(0.0)`, under the outside views like pass 0.
            if let Some(s) = w.sky_after {
                s.record_sky_cell(&mut pass, w.sky_views);
            }
            // `world/portals.md` §4.3 (c): `LScape::draw`'s `FlushAlphaList(0.0)`.
            draw_alpha_lists(&mut pass, &lists, &frame_ctxs(&lists), &mut sc.alpha);
            if w.cell_clip.is_none() {
                for s in lists.into_iter().flatten() {
                    s.flush_alpha(&mut pass);
                }
            }
        }
    }
    // §4.3 (g): depth only. The colour attachment LOADS.
    let mut pass = begin(encoder, "world-cells", None);
    arm(&mut pass);
    // §4.3 (h): stamp the doorways over the hole before anything is drawn
    // against the fresh depth buffer. §4.3 (c): the blank-portal loop sits
    // INSIDE the guard — a CLOSED guard (item BW3's fall-through) stamps
    // nothing, as the frame before BW1 stamped nothing.
    if w.depth_clear_between {
        if let (Some(stamp), Some(clip)) = (w.portal_stamp, w.cell_clip) {
            stamp.record(&mut pass, clip);
        }
    }
    let lists = [w.statics, w.cells, w.dynamics];
    // **Item RW5 — W19, `PView::DrawCells`' passes 2 and 3** (`render/pipeline.md` §3.10.9;
    // `world/portals.md` §5.6.2(a), `world/objects.md` §3.8.2(d)): the stamp + 1 after the
    // outdoor half, then the walk's cells farthest first — every renderer's walls, then every
    // cell's ONE part list — each deferred subset into the frame's ONE clip list and ONE alpha
    // list, drained at `RenderNormalMode`'s `FlushAlphaList(0.0)` below (W18: held to 3,000
    // each, clip first, insertion order).
    let mut held = w.interleave.as_ref().map(|il| il.scratch.borrow_mut());
    let sc: &mut RecordScratch = match held.as_deref_mut() {
        Some(sc) => sc,
        None => &mut local_scratch,
    };
    sc.alpha.clear();
    let ctxs = frame_ctxs(&lists);
    if let Some(clip) = w.cell_clip {
        sc.stamp.next_frame();
        for s in lists.into_iter().flatten() {
            s.mark_group(2);
        }
        draw_cells(
            &mut pass,
            &lists,
            &ctxs,
            clip,
            clip.order(),
            true,
            &mut sc.stamp,
            &mut sc.alpha,
            &mut sc.cell_objs,
            &mut sc.filled,
            &mut sc.opaque,
            &mut sc.run,
            &mut sc.env,
        );
    }
    draw_alpha_lists(&mut pass, &lists, &ctxs, &mut sc.alpha);
}

/// Each renderer's [`crate::statics::FrameCtx`] for one walk (items PF7 / RR1: taken once,
/// read by every cell, every record call and the flush). A renderer named twice would take
/// its own context twice — std's `Mutex` is not re-entrant (item FX11) — so that is refused.
fn frame_ctxs<'a>(
    objs: &[Option<&'a StaticsRenderer>],
) -> Vec<Option<crate::statics::FrameCtx<'a>>> {
    for (k, a) in objs.iter().enumerate() {
        if let Some(a) = a {
            assert!(
                !objs[..k].iter().flatten().any(|b| std::ptr::eq(*a, *b)),
                "a renderer named twice in one walk"
            );
        }
    }
    objs.iter().map(|s| s.map(|s| s.frame_ctx())).collect()
}

/// **Item RW5 / RW6 — `PView::DrawCells`' passes 2 and 3 over `cells`**, the ONE walk body for
/// `DrawInside` and for a building's `DrawCells(1)` (`world/portals.md` §5.6.2(a): three passes
/// over `cell_draw_list`, each farthest first, the seed last; pass 1, the blank portals, sits
/// inside the outside guard — the caller's doorway stamp indoors, never on a building walk).
/// Pass 2 is `DrawEnvCell` per cell ([`StaticsRenderer::room_walls`]): a cell's walls once per
/// stamp — `DrawEnvCell`'s cell stamp (`world/objects.md` §3.8.2(e)), so a cell the list names
/// twice draws its walls once. Pass 3 is `DrawObjCellForDummies` per cell, with no such guard:
/// `PortalList` is that cell's views and no others (§5.6.2(a)/(c)); every renderer's half of the
/// cell's ONE part list ([`StaticsRenderer::room_objects`], each part gated by its stamp word,
/// W19) drawn ([`draw_cell_objects`]). Every deferred subset goes to `alpha`, the
/// frame's ONE clip / alpha list; nothing is flushed here. `indoor` names the walk for the trace.
///
/// **Item RORD2** — an EnvCell's list is persistent and sorted in place (`world/envcell.md`
/// §3.13.2.1(j)/(k)): a room whose parts one renderer files reads that renderer's list, which
/// the degrade pass sorted in place; a room whose parts several renderers file draws from its
/// ONE list in `env` ([`EnvHold`], [`draw_room_merged`]). Nothing is merged or sorted afresh.
#[allow(clippy::too_many_arguments)]
fn draw_cells(
    pass: &mut wgpu::RenderPass<'_>,
    objs: &[Option<&StaticsRenderer>],
    ctxs: &[Option<crate::statics::FrameCtx>],
    clip: &crate::statics::CellClip,
    cells: &[u32],
    indoor: bool,
    stamp: &mut crate::statics::Stamp,
    alpha: &mut crate::statics::AlphaLists,
    cell_objs: &mut Vec<crate::statics::CellObjects>,
    filled: &mut Vec<bool>,
    opaque: &mut Vec<(usize, usize)>,
    run: &mut Vec<usize>,
    env: &mut EnvHold,
) {
    cell_objs.resize_with(objs.len(), crate::statics::CellObjects::default);
    filled.clear();
    filled.resize(objs.len(), false);
    for (k, &cell) in cells.iter().enumerate() {
        if cells[..k].contains(&cell) {
            continue;
        }
        for (rid, s) in objs.iter().enumerate() {
            if let (Some(s), Some(ctx)) = (s, &ctxs[rid]) {
                s.room_walls(pass, ctx, clip, cell, rid, indoor, alpha);
            }
        }
    }
    // Item RORD2: a room's list lives while some renderer files parts in its cell; the hold
    // is pruned to that only when it has doubled since the last prune.
    if env.cells.len() > env.prune_at {
        env.cells
            .retain(|&c, _| objs.iter().flatten().any(|s| !s.env_parts(c).is_empty()));
        env.prune_at = (2 * env.cells.len()).max(256);
    }
    for &cell in cells {
        let filers = objs
            .iter()
            .flatten()
            .filter(|s| !s.env_parts(cell).is_empty())
            .count();
        if cell & 0xFFFF >= 0x100 && filers > 1 {
            draw_room_merged(
                pass, objs, ctxs, clip, cell, indoor, stamp, alpha, cell_objs, filled, opaque, run,
                env,
            );
            continue;
        }
        let mut n_halves = 0usize;
        for (rid, s) in objs.iter().enumerate() {
            filled[rid] = false;
            if let (Some(s), Some(ctx)) = (s, &ctxs[rid]) {
                if s.room_objects(ctx, clip, cell, indoor, stamp, &mut cell_objs[rid]) {
                    filled[rid] = true;
                    n_halves += 1;
                }
            }
        }
        // Item RORD2: a room's one filing renderer's list is in order already; only the
        // landscape group drawn from inside (cell 0, no retail list) merges by key.
        draw_cell_objects(
            pass,
            objs,
            ctxs,
            cell,
            cell_objs,
            filled,
            opaque,
            run,
            cell == 0 && n_halves > 1,
            alpha,
        );
    }
}

/// **Item RORD2 — `DrawObjCellForDummies` for a room whose ONE `shadow_part_list` spans
/// renderers** (`world/envcell.md` §3.13.2.1(j)/(k); `render/pipeline.md` §3.10.9 W9, W13,
/// W19): the cell's [`EnvMerged`] patched to the renderers' lists (only after a filing word
/// moved), `insertion_sort`ed IN PLACE (an EnvCell's `GetViewerDistance` is 0.0: never the
/// cell arm), then walked in its order, part by part through its renderer's gates
/// ([`StaticsRenderer::room_part_into`]): the opaque draws run by run of one renderer, the
/// deferred entries onto §3.6's lists in the same order.
#[allow(clippy::too_many_arguments)]
fn draw_room_merged(
    pass: &mut wgpu::RenderPass<'_>,
    objs: &[Option<&StaticsRenderer>],
    ctxs: &[Option<crate::statics::FrameCtx>],
    clip: &crate::statics::CellClip,
    cell: u32,
    indoor: bool,
    stamp: &mut crate::statics::Stamp,
    alpha: &mut crate::statics::AlphaLists,
    halves: &mut [crate::statics::CellObjects],
    filled: &mut [bool],
    opaque: &mut Vec<(usize, usize)>,
    run: &mut Vec<usize>,
    env: &mut EnvHold,
) {
    let mut views = None;
    for (rid, s) in objs.iter().enumerate() {
        filled[rid] = false;
        if let (Some(s), Some(ctx)) = (s, &ctxs[rid]) {
            if let Some(v) = s.room_begin(ctx, clip, cell, indoor, &mut halves[rid]) {
                filled[rid] = true;
                views = Some(v);
            }
        }
    }
    let Some(views) = views else {
        return;
    };
    let EnvHold {
        cells,
        now,
        old,
        seq,
        epoch_rebuilds,
        ..
    } = env;
    let m = cells.entry(cell).or_default();
    let gens: Vec<u32> = objs
        .iter()
        .map(|s| s.map_or(0, |s| s.cell_filing_gen()))
        .collect();
    let epochs: Vec<u32> = objs
        .iter()
        .map(|s| s.map_or(0, |s| s.renumber_epoch()))
        .collect();
    let filed = |rid: usize| objs[rid].map_or(&[][..], |s| s.env_parts(cell));
    // Item CMPFIX1: a compaction renumbered a renderer's parts — every number held is stale.
    let renumbered = !m.order.is_empty() && m.epochs != epochs;
    if renumbered {
        *epoch_rebuilds += 1;
    }
    if m.order.is_empty() || m.gens.len() != gens.len() || renumbered {
        // The list as the filing made it: each renderer's in turn (the room's statics, filed
        // at load, before its dynamics), each in its own order (§3.13.2.1(j): append).
        m.order.clear();
        for rid in 0..objs.len() {
            m.order.extend(filed(rid).iter().map(|&pe| (rid as u8, pe)));
        }
    } else if m.gens != gens {
        // A part left (it goes; the rest keep their places) or entered (appended).
        now.clear();
        for rid in 0..objs.len() {
            now.extend(filed(rid).iter().map(|&pe| (rid as u8, pe)));
        }
        m.order.retain(|e| now.contains(e));
        old.clear();
        old.extend(m.order.iter().copied());
        for rid in 0..objs.len() {
            for &pe in filed(rid) {
                if !old.contains(&(rid as u8, pe)) {
                    m.order.push((rid as u8, pe));
                }
            }
        }
    }
    m.gens = gens;
    m.epochs = epochs;
    // W9 / §3.13.2.1(k): the cell's list sorted in place when it holds more than one part.
    if m.order.len() > 1 {
        crate::statics::insertion_sort(&mut m.order, |&(rid, pe)| {
            objs[rid as usize].map_or(f32::MAX, |s| s.env_sort_key(pe))
        });
    }
    // W13: the list walked in its order, each part through its renderer's gates.
    opaque.clear();
    seq.clear();
    for &(rid, pe) in &m.order {
        let rid = rid as usize;
        let (Some(s), Some(Some(ctx)), true) = (objs[rid], ctxs.get(rid), filled[rid]) else {
            continue;
        };
        let h = &mut halves[rid];
        let (o, d) = (h.opaque.len(), h.deferred.len());
        s.room_part_into(ctx, views, clip.viewer_cell(), pe, cell, stamp, h);
        opaque.extend((o..h.opaque.len()).map(|i| (rid, h.opaque[i])));
        if h.deferred.len() > d {
            seq.push((rid, d, h.deferred.len()));
        }
    }
    let halves = &*halves;
    record_opaque_runs(pass, opaque, run, |rid, run, pass| {
        if let (Some(s), Some(Some(ctx))) = (objs[rid], ctxs.get(rid)) {
            s.record_object_run(pass, ctx, cell, &halves[rid], run);
        }
    });
    let staged = alpha.stage();
    for &(rid, d0, d1) in seq.iter() {
        staged.extend(halves[rid].deferred[d0..d1].iter().map(|a| (rid, *a)));
    }
    alpha.append_staged(|e| objs[e.0].is_some_and(|s| s.is_clip(&e.1)));
}

/// **`D3DPolyRender::FlushAlphaList`'s drain** (`render/pipeline.md` §3.10.9 W18,
/// `render/material.md` §3.6): the frame's held subsets — each list held to its 3,000 entries
/// at the append ([`crate::statics::AlphaLists`]) — drawn the clip list first, then the alpha
/// list, each in insertion order, under the walk's contexts — **item RR3:** one recording call
/// over the whole flush ([`StaticsRenderer::record_alpha_lists`]); both lists then empty.
fn draw_alpha_lists(
    pass: &mut wgpu::RenderPass<'_>,
    objs: &[Option<&StaticsRenderer>],
    ctxs: &[Option<crate::statics::FrameCtx>],
    alpha: &mut crate::statics::AlphaLists,
) {
    StaticsRenderer::record_alpha_lists(pass, objs, ctxs, alpha.drain_order());
    alpha.clear();
}

/// A frame's depth attachment: the texture and its view, together, because
/// `portals.md` §4.3 (i)'s building stamp has to COPY the terrain's depth out
/// of it mid-frame (`WorldPass::building_stamp`), and a view alone cannot be
/// copied from.
#[derive(Clone)]
pub struct DepthTarget {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

/// Create the depth attachment matching a target size. `COPY_SRC` so the
/// terrain's depth can be snapshotted between the landscape pass and the
/// building stamp ([`crate::portalstamp::TerrainDepth`]).
pub fn create_depth_target(device: &wgpu::Device, width: u32, height: u32) -> DepthTarget {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("depth"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    DepthTarget { texture, view }
}

/// Create the depth texture matching a target size — the view alone, for a
/// pass that never needs to copy it.
pub fn create_depth(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    create_depth_target(device, width, height).view
}

fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    img: &RgbaImage,
) -> wgpu::BindGroup {
    // `cells.md` §3.5.3: the composite's CPU copy is ONE level at FULL_RES (`texture.md`
    // §3.6.1 (c), the system copy); **item GS2** — its DEVICE copy is `D3DUSAGE_AUTOGENMIPMAP`
    // (§3.6.1 (c′), A·R462; `world/memory.md` M4), so every upload — the first bake, a re-bake,
    // MM11's flush — goes up with the stated chain (`sampling::autogen_sublevels`) remade from
    // level 0. `pipeline.md` §3.7.1 SRGBTEXTURE 0: sampled as stored, no sRGB decode.
    let subs = crate::sampling::autogen_sublevels(img);
    let levels: Vec<&RgbaImage> = std::iter::once(img).chain(subs.iter()).collect();
    let texture = crate::sampling::upload_world_texture(device, queue, "terrain-base", &levels);
    let view = texture.create_view(&Default::default());
    // Item MM3: the texture alone — the sampler is the renderer's globals group's.
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("terrain-base"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&view),
        }],
    })
}

/// **Item RW4** — `RenderDeviceD3D::DrawBlock`'s `FlushAlphaList` fraction after every cell
/// (`::flush`, 0.75: 2,250 of the 3,000-entry cap; `render/material.md` §3.6).
const CELL_FLUSH_FRACTION: f32 = 0.75;

/// A cell's merged OPAQUE order drawn run by run of one renderer: each maximal run of
/// consecutive `(renderer, draw)` entries handed to `draw` (item LG4; item RORD1 shares it).
fn record_opaque_runs(
    pass: &mut wgpu::RenderPass<'_>,
    opaque: &[(usize, usize)],
    run: &mut Vec<usize>,
    mut draw: impl FnMut(usize, &[usize], &mut wgpu::RenderPass<'_>),
) {
    let mut k = 0;
    while k < opaque.len() {
        let rid = opaque[k].0;
        let mut e = k;
        while e < opaque.len() && opaque[e].0 == rid {
            e += 1;
        }
        run.clear();
        run.extend(opaque[k..e].iter().map(|x| x.1));
        draw(rid, run, pass);
        k = e;
    }
}

/// **Item RORD1 — `DrawBlock`'s W9 + `DrawObjCell`'s W13 for a land cell whose ONE
/// `shadow_part_list` spans both renderers** (`world/envcell.md` §3.13.2.1(j); `render/
/// pipeline.md` §3.10.9 W9, W13, (d)): the cell's [`MergedCell`] patched to the two lists'
/// content (only when a content word moved), `insertion_sort`ed IN PLACE when the cell is in
/// view and takes the near arm (past the (f) cell arm every key ties and the list stands, as
/// [`crate::statics::StaticsRenderer::cell_ties`] says), then walked in its order, part by part
/// through its renderer's gates ([`crate::statics::StaticsRenderer::land_part_into`]): the
/// opaque draws run by run of one renderer, the deferred entries onto §3.6's lists in the same
/// order. Nothing is merged or sorted afresh.
#[allow(clippy::too_many_arguments)]
fn draw_merged_cell(
    pass: &mut wgpu::RenderPass<'_>,
    objs: [&StaticsRenderer; 2],
    ctxs: [&crate::statics::FrameCtx; 2],
    cell: u32,
    slots: [u32; 2],
    in_view: bool,
    stamp: &mut crate::statics::Stamp,
    alpha: &mut crate::statics::AlphaLists,
    sc: &mut RecordScratch,
) {
    let gens = [
        objs[0].land_list_gen(slots[0]),
        objs[1].land_list_gen(slots[1]),
    ];
    let epochs = [objs[0].renumber_epoch(), objs[1].renumber_epoch()];
    let at = slots[1] as usize;
    if sc.merged.len() <= at {
        sc.merged.resize_with(at + 1, MergedCell::default);
    }
    let m = &mut sc.merged[at];
    // Item CMPFIX1: a compaction renumbered a renderer's parts — every number held is stale.
    let renumbered =
        m.cell == cell && m.slots == slots && !m.order.is_empty() && m.epochs != epochs;
    if renumbered {
        sc.epoch_rebuilds += 1;
    }
    if m.cell != cell || m.slots != slots || m.order.is_empty() || renumbered {
        // The list as the filing made it: the statics (filed at block load), then the
        // dynamics, each in its own list's order (§3.13.2.1(j): append, parent first).
        m.cell = cell;
        m.slots = slots;
        m.order.clear();
        for (rid, s) in objs.iter().enumerate() {
            m.order
                .extend(s.land_parts(slots[rid]).iter().map(|&pe| (rid as u8, pe)));
        }
    } else if m.gens != gens {
        // A part left (it goes; the rest keep their places) or entered (appended).
        let (now, old) = (&mut sc.merge_set, &mut sc.merge_old);
        now.clear();
        for (rid, s) in objs.iter().enumerate() {
            now.extend(s.land_parts(slots[rid]).iter().map(|&pe| (rid as u8, pe)));
        }
        m.order.retain(|e| now.contains(e));
        old.clear();
        old.extend(m.order.iter().copied());
        for (rid, s) in objs.iter().enumerate() {
            for &pe in s.land_parts(slots[rid]) {
                if !old.contains(&(rid as u8, pe)) {
                    m.order.push((rid as u8, pe));
                }
            }
        }
    }
    m.gens = gens;
    m.epochs = epochs;
    // W9: `DrawBlock` sorts an in-view cell holding more than one part, in place.
    if in_view && m.order.len() > 1 && !objs[0].cell_ties(ctxs[0], cell) {
        crate::statics::insertion_sort(&mut m.order, |&(rid, pe)| {
            objs[rid as usize].part_cypt_of(pe)
        });
    }
    // W13: the list walked in its order, each part through its renderer's gates.
    let halves = &mut sc.cell_objs;
    halves.resize_with(2, crate::statics::CellObjects::default);
    for (rid, s) in objs.iter().enumerate() {
        s.land_cell_objects_into(ctxs[rid], None, cell, stamp, &mut halves[rid]);
    }
    sc.opaque.clear();
    sc.merge_seq.clear();
    for &(rid, pe) in &m.order {
        let rid = rid as usize;
        let h = &mut halves[rid];
        let (o, d) = (h.opaque.len(), h.deferred.len());
        objs[rid].land_part_into(ctxs[rid], pe, cell, stamp, h);
        sc.opaque
            .extend((o..h.opaque.len()).map(|i| (rid, h.opaque[i])));
        if h.deferred.len() > d {
            sc.merge_seq.push((rid, d, h.deferred.len()));
        }
    }
    let halves = &sc.cell_objs;
    record_opaque_runs(pass, &sc.opaque, &mut sc.run, |rid, run, pass| {
        objs[rid].record_object_run(pass, ctxs[rid], cell, &halves[rid], run);
    });
    let staged = alpha.stage();
    for &(rid, d0, d1) in &sc.merge_seq {
        staged.extend(halves[rid].deferred[d0..d1].iter().map(|a| (rid, *a)));
    }
    alpha.append_staged(|e| objs[e.0].is_clip(&e.1));
}

/// **Item LG4 (U61)** — one cell's ONE shadow-part list across every renderer
/// (`world/portals.md` §4.3.2(j); `world/envcell.md` §3.13.2.1(j)): each
/// renderer's half ([`crate::statics::CellObjects`], already in its own
/// `insertion_sort` order, statics before dynamics) merged — when `sort`, by a
/// STABLE descending `CYpt`, `insertion_sort`'s tie rule exactly — then the
/// OPAQUE list drawn in that order, run by run of one renderer, and the
/// DEFERRED list appended to §3.6's lists in the same order.
#[allow(clippy::too_many_arguments)]
fn draw_cell_objects(
    pass: &mut wgpu::RenderPass<'_>,
    objs: &[Option<&StaticsRenderer>],
    ctxs: &[Option<crate::statics::FrameCtx>],
    cell: u32,
    halves: &[crate::statics::CellObjects],
    filled: &[bool],
    opaque: &mut Vec<(usize, usize)>,
    run: &mut Vec<usize>,
    sort: bool,
    alpha: &mut crate::statics::AlphaLists,
) {
    let desc = |a: f32, b: f32| b.partial_cmp(&a).unwrap_or(std::cmp::Ordering::Equal);
    // Item LW1: the merged order into the reused list.
    opaque.clear();
    for (rid, h) in halves.iter().enumerate() {
        if filled[rid] {
            opaque.extend(h.opaque.iter().map(|&i| (rid, i)));
        }
    }
    if sort {
        let key = |e: &(usize, usize)| objs[e.0].map_or(f32::NAN, |s| s.opaque_key(e.1));
        opaque.sort_by(|a, b| desc(key(a), key(b)));
    }
    record_opaque_runs(pass, opaque, run, |rid, run, pass| {
        if let (Some(s), true, Some(Some(ctx))) = (objs[rid], filled[rid], ctxs.get(rid)) {
            s.record_object_run(pass, ctx, cell, &halves[rid], run);
        }
    });
    // Item RR1: the cell's deferred half, in its order, onto §3.6's two lists — each append
    // refused past its list's 3,000th entry (W18).
    let staged = alpha.stage();
    for (rid, h) in halves.iter().enumerate() {
        if filled[rid] {
            staged.extend(h.deferred.iter().map(|a| (rid, *a)));
        }
    }
    if sort {
        let key = |e: &(usize, crate::statics::AlphaRef)| {
            objs[e.0].map_or(f32::NAN, |s| s.alpha_key(&e.1))
        };
        staged.sort_by(|a, b| desc(key(a), key(b)));
    }
    alpha.append_staged(|e| objs[e.0].is_some_and(|s| s.is_clip(&e.1)));
}

//! Expanding `ac-world`'s CPU terrain build into GPU vertex data.
//!
//! cells.md §3.4: every terrain vertex takes a UV index 0–3 = its corner role
//! (SW, SE, NE, NW at retail's ROT_0), into the shared `land_uvs` table —
//! `{0 SW:(0,1), 1 SE:(1,1), 2 NE:(1,0), 3 NW:(0,0)}` as `CLandBlock::init`
//! writes it (A·R130's CORRECTION: v grows north→south, so texel (0,0) of the
//! composited surface is the cell's NW corner and its last row the SOUTH
//! edge). Because one grid vertex serves up to four cells with different
//! corner roles, the 81-vertex/128-triangle block expands to per-corner
//! vertices (384) instead of staying indexed.
//!
//! Texturing (item WL1): each cell is drawn with the surface its **code
//! word** names — the TexMerge composite `ac_render::texmerge` bakes for that
//! code (cells.md §3.5.2: one bitmap per distinct code, shared by every cell
//! that carries it), so a batch is a code, not a texture DID. Both triangles
//! of a cell take the same surface (§3.4).

use ac_world::terrain::TerrainMesh;
use std::collections::BTreeMap;
use std::ops::Range;

/// `zFightTerrainAdjust` (`world/portals.md` §4.3.1(5), A·R114): **0.01**, a
/// `.data` constant whose five references all sit in the `ACRender` land-poly
/// bodies, and which `ACRender::landPolyDraw` SUBTRACTS from the terrain
/// vertex's world z before submitting it — the ground drawn a centimetre low.
/// Terrain only: not buildings, not cell geometry, not the portal stamp, and
/// not the physics height (`ac_world::terrain::TerrainMesh` is untouched; this
/// is the draw's copy). A block-local z is the world z — a block offset is
/// x/y only.
pub const Z_FIGHT_TERRAIN_ADJUST: f32 = 0.01;

/// cells.md §3.4 (CORRECTED, A·R130): `land_uvs`, index = corner role —
/// `0 SW: (0,1), 1 SE: (1,1), 2 NE: (1,0), 3 NW: (0,0)`. u grows west→east and
/// v north→south: v = 1 at the SOUTH edge. The old unit-quad guess mirrored
/// every cell's surface about the x-axis.
pub const LAND_UVS: [[f32; 2]; 4] = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];

/// One GPU terrain vertex: BLOCK-LOCAL position, unit-quad UV, the row of its
/// landblock in [`TerrainGpu::blocks`], and its light.
///
/// `camera.md` §3.13.1 item 15 / `cells.md` §3.1: `DrawBlock` pushes
/// `positionPush(3, Position{block_id, IDENTITY})`, so a terrain vertex's
/// world offset is the block delta to the viewer plus an identity origin —
/// the vertex stays block-local on the device and the shader adds the delta
/// per frame. The stored `calc_frame` block frame is NOT also applied
/// (§3.13.7 point 4): one route, never both.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TerrainVertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub block: u32,
    /// `render/lighting.md` §3.7: the landscape is drawn with
    /// `SetFFLighting(FALSE)` and its DIFFUSE is `curLandBlockVertexLighting`
    /// — [`crate::lighting::calc_lighting`]'s float RGB, packed per drawn
    /// vertex by `landPolyDraw` (×255, truncated; [`crate::lighting::pack_land_color`])
    /// — which stage 0 MODULATEs with the texture (`material.md` §3.4). The
    /// alpha byte is the detail fade, inert here (retail never details the
    /// landscape, `material.md` §3.7(c)). [`UNLIT`] until a light tick lands.
    pub color: [u8; 4],
}

/// The colour a terrain vertex carries before any `LScape` lighting reached it
/// — opaque white, the MODULATE identity. What a harness that runs no clock (a
/// tool, a probe) draws with; production relights on the first light tick.
pub const UNLIT: [u8; 4] = [255; 4];

/// A contiguous run of vertices drawn with one composited terrain surface —
/// keyed by the cell CODE word (cells.md §3.5.2), which is what the surface
/// cache and the device textures are keyed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerrainBatch {
    pub code: u32,
    pub vertices: Range<u32>,
}

/// The resident blocks' terrain as unindexed GPU vertices, batched by texture
/// ACROSS blocks, every vertex block-local and tagged with its block's row in
/// [`Self::blocks`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TerrainGpu {
    pub vertices: Vec<TerrainVertex>,
    pub batches: Vec<TerrainBatch>,
    /// The landblocks, one `objcell_id` per row, in the order the vertices'
    /// `block` field indexes — the renderer's delta table.
    pub blocks: Vec<u32>,
    /// Per vertex, the block's GRID vertex it came from (`x·9 + y`, 0..81,
    /// `cells.md` §3.2) — where `calc_lighting`'s per-vertex array is read
    /// (`lighting.md` §3.7.1: one colour per land vertex, shared by every
    /// corner that vertex is).
    pub grid: Vec<u8>,
    /// One entry per LAND cell: where its two triangles sit in
    /// [`Self::vertices`] and which batch's texture paints them — what
    /// `world/portals.md` §4.3.2's per-cell draw (`DrawLandCell`) needs to
    /// draw one cell's terrain in the spec's order.
    pub cells: Vec<TerrainCell>,
}

/// One land cell's terrain inside a [`TerrainGpu`] upload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerrainCell {
    /// The row of its landblock in [`TerrainGpu::blocks`].
    pub block: u32,
    /// The cell within the block, `(x, y)` — x east, y north, 0..8.
    pub cx: u8,
    pub cy: u8,
    /// The index of the [`TerrainBatch`] (and so the surface code) it is in.
    pub batch: u32,
    /// **Item GS3** — `stippling` bit 0 of both its triangles: set iff the cell is UNIFORM
    /// ([`ac_world::terrain::CellDesc::uniform`], `world/cells.md` §3.5.1 A·R463), decided at the
    /// cell's build on its LOD-stride corners. The draw samples it WRAP when set, CLAMP when clear.
    pub wrap: bool,
    /// Its six vertices, contiguous inside that batch.
    pub vertices: Range<u32>,
}

impl TerrainGpu {
    /// Light block row `row`: every vertex of it takes its grid vertex's packed
    /// colour from `colors` (one per land vertex, `calc_lighting`'s order).
    pub fn set_block_colors(&mut self, row: u32, colors: &[[u8; 4]]) {
        for (v, g) in self.vertices.iter_mut().zip(&self.grid) {
            if v.block == row {
                if let Some(c) = colors.get(*g as usize) {
                    v.color = *c;
                }
            }
        }
    }

    /// A merged upload taken apart into its blocks — one one-row [`TerrainGpu`]
    /// per row of [`Self::blocks`], in row order, each exactly what
    /// [`build_terrain_gpu`] builds for that block alone (the merge keeps a
    /// block's cells contiguous inside every texture batch, in cell order, and
    /// batches ascend by texture in both). Item HH3c: the per-block pieces the
    /// pooled `TerrainRenderer` takes, so a merged mesh and a set of pieces are
    /// one path.
    pub fn split_blocks(&self) -> Vec<TerrainGpu> {
        let mut out: Vec<TerrainGpu> = self
            .blocks
            .iter()
            .map(|b| TerrainGpu {
                blocks: vec![*b],
                ..Default::default()
            })
            .collect();
        for c in &self.cells {
            let piece = &mut out[c.block as usize];
            let code = self.batches[c.batch as usize].code;
            let start = piece.vertices.len() as u32;
            for i in c.vertices.start as usize..c.vertices.end as usize {
                piece.vertices.push(TerrainVertex {
                    block: 0,
                    ..self.vertices[i]
                });
                piece.grid.push(self.grid[i]);
            }
            let end = piece.vertices.len() as u32;
            match piece.batches.last_mut() {
                Some(b) if b.code == code => b.vertices.end = end,
                _ => piece.batches.push(TerrainBatch {
                    code,
                    vertices: start..end,
                }),
            }
            piece.cells.push(TerrainCell {
                block: 0,
                cx: c.cx,
                cy: c.cy,
                batch: piece.batches.len() as u32 - 1,
                wrap: c.wrap,
                vertices: start..end,
            });
        }
        out
    }
}

/// Expand ONE block's [`TerrainMesh`] for upload, as row 0 of a one-row block
/// table for `cell`'s landblock. Triangle winding is kept exactly as stored
/// (cells.md §3.3 front winding); with the convert-module matrices that front
/// face reaches the device as counter-clockwise (pipeline.md §4).
pub fn build_terrain_gpu(t: &TerrainMesh, cell: u32) -> TerrainGpu {
    build_terrain_gpu_blocks(&[(t, cell)])
}

/// Expand and **merge** several blocks' terrain into one upload — every vertex
/// kept **block-local**, tagged with its block's row — and re-batch by surface
/// code **across** blocks.
///
/// This is what lets more than one landblock draw at once (roadmap B.3 /
/// board defect 35) WITHOUT forming an absolute coordinate: the block's
/// delta to the viewer is added on the device, per frame, from the renderer's
/// table (`camera.md` §3.13.2; `TerrainRenderer::set_view_proj`). Baking the
/// world origin into the vertices — the 2026-09-09 shape — put an f32 at
/// 34,560 m into every Holtburg vertex and rounded it 3.9 mm, which is the
/// vibration the 2026-09-12 audit named.
///
/// Blocks are merged in the order given; within a code, each block's cells
/// stay in cell order, so the output is deterministic for a deterministic
/// input order.
pub fn build_terrain_gpu_blocks(blocks: &[(&TerrainMesh, u32)]) -> TerrainGpu {
    // (code, then block index, then cell index) — BTreeMap on the code word so
    // the batch order is deterministic, and a Vec per code so the per-block
    // cell order inside a batch is the caller's block order.
    let mut by_tex: BTreeMap<u32, Vec<(usize, usize)>> = BTreeMap::new();
    for (bi, (t, _)) in blocks.iter().enumerate() {
        for (ci, c) in t.cells.iter().enumerate() {
            by_tex.entry(c.code).or_default().push((bi, ci));
        }
    }

    let total: usize = blocks.iter().map(|(t, _)| t.tris.len() * 3).sum();
    let mut vertices = Vec::with_capacity(total);
    let mut grid = Vec::with_capacity(total);
    let mut batches = Vec::with_capacity(by_tex.len());
    let mut out_cells = Vec::with_capacity(blocks.iter().map(|(t, _)| t.cells.len()).sum());
    for (code, cells) in by_tex {
        let start = vertices.len() as u32;
        for (bi, ci) in cells {
            let (t, _) = blocks[bi];
            let cell_start = vertices.len() as u32;
            for tri in &t.tris[ci * 2..ci * 2 + 2] {
                for (vi, role) in tri.idx.iter().zip(tri.uv) {
                    let [x, y, z] = t.verts[*vi as usize];
                    vertices.push(TerrainVertex {
                        pos: [x, y, z - Z_FIGHT_TERRAIN_ADJUST],
                        uv: LAND_UVS[role as usize],
                        block: bi as u32,
                        color: UNLIT,
                    });
                    grid.push(*vi as u8);
                }
            }
            out_cells.push(TerrainCell {
                block: bi as u32,
                cx: t.cells[ci].cx,
                cy: t.cells[ci].cy,
                batch: batches.len() as u32,
                wrap: t.cells[ci].uniform,
                vertices: cell_start..vertices.len() as u32,
            });
        }
        batches.push(TerrainBatch {
            code,
            vertices: start..vertices.len() as u32,
        });
    }
    TerrainGpu {
        vertices,
        batches,
        blocks: blocks.iter().map(|(_, cell)| *cell).collect(),
        grid,
        cells: out_cells,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_types::DataId;
    use ac_world::terrain::{CellDesc, TerrainTri};

    /// A tiny synthetic mesh: two cells sharing vertex indices, different
    /// textures — expansion must give each corner its own role UV and batch
    /// the cells apart.
    #[test]
    fn expands_roles_and_batches() {
        let t = TerrainMesh {
            verts: (0..81).map(|i| [i as f32, 0.0, 0.0]).collect(),
            tris: vec![
                TerrainTri {
                    idx: [0, 9, 10],
                    cell: (0, 0),
                    uv: [0, 1, 2],
                    sw_ne: true,
                },
                TerrainTri {
                    idx: [0, 10, 1],
                    cell: (0, 0),
                    uv: [0, 2, 3],
                    sw_ne: true,
                },
                TerrainTri {
                    idx: [1, 10, 2],
                    cell: (0, 1),
                    uv: [0, 1, 3],
                    sw_ne: false,
                },
                TerrainTri {
                    idx: [11, 2, 10],
                    cell: (0, 1),
                    uv: [2, 3, 1],
                    sw_ne: false,
                },
            ],
            cells: vec![cell(0, 0, 0x0500_0001), cell(0, 1, 0x0500_0002)],
        };
        let g = build_terrain_gpu(&t, 0x0102_FFFF);
        assert_eq!(g.blocks, vec![0x0102_FFFF]);
        assert_eq!(g.vertices.len(), 12);
        assert_eq!(g.batches.len(), 2);
        assert_eq!(g.batches[0].vertices, 0..6);
        assert_eq!(g.batches[1].vertices, 6..12);
        // First triangle of cell (0,0): roles 0,1,2 → SW (0,1), SE (1,1),
        // NE (1,0) — v = 1 at the south edge (cells.md §3.4, A·R130).
        assert_eq!(g.vertices[0].uv, [0.0, 1.0]);
        assert_eq!(g.vertices[1].uv, [1.0, 1.0]);
        assert_eq!(g.vertices[2].uv, [1.0, 0.0]);
        // Vertex index 0 appears with role 0 in cell (0,0)'s tris; positions
        // come straight from the shared buffer, z sunk by §4.3.1(5).
        assert_eq!(g.vertices[0].pos, [0.0, 0.0, -Z_FIGHT_TERRAIN_ADJUST]);
        assert_eq!(g.vertices[3].pos, [0.0, 0.0, -Z_FIGHT_TERRAIN_ADJUST]);
    }

    /// A one-cell mesh with a chosen texture, so two "blocks" can share or
    /// not share a texture.
    fn one_cell(tex: u32) -> TerrainMesh {
        TerrainMesh {
            verts: (0..81).map(|i| [i as f32, 0.0, 0.0]).collect(),
            tris: vec![
                TerrainTri {
                    idx: [0, 9, 10],
                    cell: (0, 0),
                    uv: [0, 1, 2],
                    sw_ne: true,
                },
                TerrainTri {
                    idx: [0, 10, 1],
                    cell: (0, 0),
                    uv: [0, 2, 3],
                    sw_ne: true,
                },
            ],
            cells: vec![cell(0, 0, tex)],
        }
    }

    /// The single-block expansion is the multi-block one over one entry: the
    /// same vertices, all block-local, all in row 0. There is no second body.
    #[test]
    fn one_block_is_the_multi_block_path_over_one_entry() {
        let t = one_cell(0x0500_0001);
        let one = build_terrain_gpu(&t, 0x0203_FFFF);
        let many = build_terrain_gpu_blocks(&[(&t, 0x0203_FFFF)]);
        assert_eq!(one, many);
        assert!(one.vertices.iter().all(|v| v.block == 0));
        // Block-local: no origin was added anywhere.
        assert_eq!(one.vertices[0].pos, [0.0, 0.0, -Z_FIGHT_TERRAIN_ADJUST]);
    }

    /// Two blocks sharing a surface code merge into ONE batch — the point of
    /// re-batching across blocks rather than concatenating per-block uploads.
    #[test]
    fn blocks_sharing_a_texture_share_a_batch() {
        let a = one_cell(0x0500_0001);
        let b = one_cell(0x0500_0001);
        let g = build_terrain_gpu_blocks(&[(&a, 0x0102_FFFF), (&b, 0x0202_FFFF)]);
        assert_eq!(g.batches.len(), 1, "one code, one batch, two blocks");
        assert_eq!(g.vertices.len(), 12);
        assert_eq!(g.batches[0].vertices, 0..12);
        // Both blocks stay block-local; what tells them apart is the row —
        // the 192 m between them is the delta table's, computed per frame
        // against the viewer's block (camera.md §3.13.2), never baked here.
        assert_eq!(g.blocks, vec![0x0102_FFFF, 0x0202_FFFF]);
        assert_eq!(g.vertices[0].pos, [0.0, 0.0, -Z_FIGHT_TERRAIN_ADJUST]);
        assert_eq!(g.vertices[0].block, 0);
        assert_eq!(g.vertices[6].pos, [0.0, 0.0, -Z_FIGHT_TERRAIN_ADJUST]);
        assert_eq!(g.vertices[6].block, 1);
    }

    /// Two blocks with different textures keep two batches, and each batch
    /// holds only its own block's vertices.
    #[test]
    fn blocks_with_different_textures_batch_apart() {
        let a = one_cell(0x0500_0002);
        let b = one_cell(0x0500_0001);
        let g = build_terrain_gpu_blocks(&[(&a, 0x0102_FFFF), (&b, 0x0202_FFFF)]);
        assert_eq!(g.batches.len(), 2);
        // BTreeMap on the code word, so 0x...01 batches before 0x...02
        // regardless of the block order handed in.
        assert_eq!(g.batches[0].code, 0x0500_0001);
        assert_eq!(g.batches[1].code, 0x0500_0002);
        assert_eq!(g.vertices[0].block, 1, "block b first");
        assert_eq!(g.vertices[6].block, 0, "then block a");
    }

    /// REGRESSION PIN (ADR 0009 §2), item Y — not parity evidence.
    /// `portals.md` §4.3.1(5): `zFightTerrainAdjust` = 0.01 is subtracted from
    /// the TERRAIN vertex's world z, and from nothing else: x and y are the
    /// stored ones, and the CPU mesh (the physics height) keeps its z.
    #[test]
    fn every_terrain_vertex_is_drawn_one_centimetre_low() {
        assert_eq!(Z_FIGHT_TERRAIN_ADJUST, 0.01);
        let mut t = one_cell(0x0500_0001);
        for (i, v) in t.verts.iter_mut().enumerate() {
            *v = [i as f32, 2.0 * i as f32, 94.0 + i as f32];
        }
        let g = build_terrain_gpu(&t, 0x0102_FFFF);
        for (gv, tri_vi) in g
            .vertices
            .iter()
            .zip(t.tris.iter().flat_map(|tri| tri.idx.iter()))
        {
            let [x, y, z] = t.verts[*tri_vi as usize];
            assert_eq!(gv.pos, [x, y, z - 0.01]);
        }
        assert_eq!(t.verts[0][2], 94.0, "the CPU mesh is not sunk");
    }

    /// HH3c, path against path: a merged upload split back into blocks is
    /// exactly each block's own expansion — the pooled renderer's pieces and
    /// the one-buffer merge describe the same triangles in the same order.
    #[test]
    fn split_blocks_is_each_blocks_own_expansion() {
        let a = one_cell(0x0500_0002);
        let b = one_cell(0x0500_0001);
        let c = one_cell(0x0500_0002);
        let merged =
            build_terrain_gpu_blocks(&[(&a, 0x0102_FFFF), (&b, 0x0202_FFFF), (&c, 0x0302_FFFF)]);
        let pieces = merged.split_blocks();
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0], build_terrain_gpu(&a, 0x0102_FFFF));
        assert_eq!(pieces[1], build_terrain_gpu(&b, 0x0202_FFFF));
        assert_eq!(pieces[2], build_terrain_gpu(&c, 0x0302_FFFF));
    }

    #[test]
    fn merging_nothing_is_an_empty_upload() {
        let g = build_terrain_gpu_blocks(&[]);
        assert!(g.vertices.is_empty());
        assert!(g.batches.is_empty());
        assert!(g.blocks.is_empty());
    }

    /// A cell whose surface CODE is `code` (the tests use small numbers where
    /// a real code would carry the scale nibble — the batching reads the key,
    /// not its fields).
    fn cell(cx: u8, cy: u8, code: u32) -> CellDesc {
        CellDesc {
            cx,
            cy,
            types: [0; 4],
            roads: [0; 4],
            code,
            uniform: true,
            tex: [DataId::new(0x0500_0000); 4],
            tex_hit: [true; 4],
        }
    }
}

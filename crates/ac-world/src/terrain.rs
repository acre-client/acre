//! Outdoor landblock terrain: vertices, triangulation, and per-cell
//! terrain-texture selection (`specs/world/cells.md` §3.1–§3.5).
//!
//! An outdoor block is an 8×8 grid of cells over a 9×9 grid of vertices.
//! Vertices sit at block-local `(x·24, y·24, height_table[height[x·9+y]])`;
//! each cell splits into two triangles whose diagonal is chosen by a
//! deterministic hash of the cell's **global** coordinates (rounded through
//! float32, §3.3) so the split is continuous across block seams; per-vertex
//! UV indices follow the corner roles at the retail ROT_0 rotation (§3.4);
//! and each cell's four corner terrain/road codes pack into its cell code
//! word (§3.5.1, [`crate::texmerge::cell_code`]) and resolve its corner
//! terrain textures from the region's TexMerge table (§3.5). The code word is
//! the key of the composited surface: its layer list is
//! [`crate::texmerge::surface_recipe`] and the bake is `ac_render::texmerge`
//! (item WL1, A·R130).
//!
//! **A block outside the 3 × 3 core is built on a coarser grid** (`cells.md`
//! §3.10, A·R151; item WL8). [`generate`] is `CLandBlock::generate` at a slot's
//! band ([`crate::lscape::BlockDetail`]): `ConstructVertices` point-samples
//! every `divisor`-th height code (§3.10(a)), `TransAdjust` flattens a band
//! edge to its coarser neighbour and clamps a divisor-2 block's inner edge
//! toward the core (§3.10(c)), and — on a new `side_cell_count` —
//! `ConstructPolygons` splits each reduced cell by the hash of its UNSCALED
//! index (§3.10(b)) and `ConstructUVs` reads the four corner words on the
//! divisor stride into a scale-4 code word (§3.10(d)). On the same
//! `side_cell_count` retail runs `AdjPlanes` instead; this client holds no
//! plane array (every reader derives a triangle's plane from its vertices), so
//! that arm is the vertex rewrite alone ([`TerrainMesh::regenerate`]).

use crate::draworder::Direction;
use crate::lscape::BlockDetail;
use ac_dat::landblock::{LandBlock, VERTS_PER_EDGE};
use ac_dat::RegionDesc;
use ac_types::DataId;
use thiserror::Error;

/// §3.1: one cell edge — the vertex spacing.
pub const SQUARE_LENGTH: f32 = 24.0;
/// §3.1: one block edge — 8 · square_length.
pub const BLOCK_LENGTH: f32 = 192.0;
/// §3.1: cells per block side (full detail).
pub const CELLS_PER_EDGE: usize = 8;

#[derive(Debug, Error)]
pub enum TerrainError {
    /// §3.5: base-texture selection needs the region's TexMerge terrain-tex
    /// table; an empty table has no entry-0 fallback to select.
    #[error("the region's TexMerge terrain-tex table is empty")]
    EmptyTerrainTable,
}

/// One terrain triangle: vertex indices in stored winding, the owning cell,
/// and the per-corner UV indices into the shared unit-quad table (§3.3/§3.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerrainTri {
    /// Indices into the block's `side_vertex_count²` vertex buffer (81 at full
    /// detail), front winding (§3.3).
    pub idx: [u16; 3],
    /// Owning cell `(cx, cy)`, both `0..side_cell_count` — the REDUCED index
    /// on a coarse block (§3.10(b)).
    pub cell: (u8, u8),
    /// Corner-role UV indices, 0–3 = SW, SE, NE, NW (retail ROT_0, §3.4).
    pub uv: [u8; 3],
    /// True when the cell's diagonal is SW-NE (hash ≥ 0.5, §3.3).
    pub sw_ne: bool,
}

/// One cell's terrain-texture selection descriptor (§3.5). This is the
/// deterministic content behind the runtime surface intern — hash this, not
/// the intern index (§4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellDesc {
    pub cx: u8,
    pub cy: u8,
    /// 5-bit corner terrain types in code order — T00, T10, T11, T01.
    pub types: [u8; 4],
    /// 2-bit corner road codes, same order.
    pub roads: [u8; 4],
    /// The rotation-invariant packed descriptor (ROT_0 form, §3.5.1) — the
    /// key of the composited surface (§3.5.2). Scale nibble 1 at full detail,
    /// 4 on every reduced band (§3.10(d)): one surface spans the whole reduced
    /// cell, its edge a quarter of the full-detail one (§3.5.3).
    pub code: u32,
    /// §3.5.1 (A·R463): all four road codes equal, and — when R00 = 0 — all
    /// four types equal too, on the code's own LOD-stride corners. `ConstructUVs`
    /// writes `stippling = 3` into both of the cell's triangles iff this holds
    /// (else the constructor's 0 stands): the terrain draw's stage-0 address
    /// mode, WRAP when set, CLAMP when clear (item GS3).
    pub uniform: bool,
    /// Per-corner base terrain-texture DIDs resolved from the region's
    /// TexMerge terrain-tex table (linear match, entry-0 fallback, §3.5).
    pub tex: [DataId; 4],
    /// Whether each corner's lookup matched its type (false = the entry-0
    /// fallback fired — never on retail data, §6).
    pub tex_hit: [bool; 4],
}

/// One block's terrain build at its band's grid (§3.2–§3.5, §3.10).
#[derive(Debug, Clone, PartialEq)]
pub struct TerrainMesh {
    /// `side_vertex_count²` block-local positions in row-major `x·svc + y`
    /// order (§3.2, §3.10(a)) — 81 at full detail, 25 / 9 / 4 reduced.
    pub verts: Vec<[f32; 3]>,
    /// Two triangles per cell, cells in `cx`-major order (§3.3).
    pub tris: Vec<TerrainTri>,
    /// One descriptor per cell, same order.
    pub cells: Vec<CellDesc>,
}

/// One terrain triangle's **plane**, as `CLandCell::find_terrain_poly` hands
/// it to its callers (`world/scenery.md` §3.4 steps 7–9).
///
/// The normal is unit and oriented **upward** (`normal[2] >= 0`), which is
/// what makes `scenery.md`'s `CheckSlope` bounds readable as normal-z values
/// with 1.0 = flat (§4 there). `d` is the `d` of `n·p + d = 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerrainPoly {
    /// The owning cell `(cx, cy)`.
    pub cell: (u8, u8),
    /// Which of the cell's two triangles, 0 or 1, in [`TerrainMesh::tris`]
    /// order.
    pub tri: usize,
    pub normal: [f32; 3],
    pub d: f32,
}

impl TerrainPoly {
    /// `Plane::set_height` (`scenery.md` §3.4 step 9): solve the plane for z
    /// at `(x, y)`. `None` for a vertical plane, which a heightfield triangle
    /// on a 24 m grid cannot be — the arm exists so the type is total.
    pub fn z_at(&self, x: f32, y: f32) -> Option<f32> {
        if self.normal[2].abs() <= ac_types::frame::F_EPSILON {
            return None;
        }
        Some(-(self.normal[0] * x + self.normal[1] * y + self.d) / self.normal[2])
    }
}

impl TerrainMesh {
    /// The `side_cell_count` this mesh was generated at — 8, 4, 2 or 1, and 0
    /// for an empty mesh. Read off the vertex count (`side_vertex_count²`),
    /// which is the one array every build fills.
    pub fn side_cell_count(&self) -> usize {
        let n = self.verts.len();
        let mut svc = 0usize;
        while (svc + 1) * (svc + 1) <= n {
            svc += 1;
        }
        svc.saturating_sub(1)
    }

    /// **Item BC1 — `generate`'s DIRECTION-ONLY arm** (`cells.md` §3.8.1(a)): same
    /// `side_cell_count`, a different `Direction` — `ConstructVertices` writes the
    /// EXISTING vertex array in place, `TransAdjust` re-snaps the seam, and the
    /// polygons and UV indices are reused: it *"allocates nothing and frees
    /// nothing"*. (`AdjPlanes` and `CalcWater` have nothing to rewrite here: this
    /// mesh stores no plane and no water word — see the module docs.) `false`, with
    /// nothing touched, when the mesh is not at `detail`'s band.
    pub fn regenerate_direction_only(
        &mut self,
        block: &LandBlock,
        region: &RegionDesc,
        detail: BlockDetail,
    ) -> bool {
        let divisor = detail.divisor as usize;
        let scc = CELLS_PER_EDGE / divisor;
        if self.tris.is_empty() || self.side_cell_count() != scc {
            return false;
        }
        construct_vertices_into(&mut self.verts, block, region, divisor);
        trans_adjust(&mut self.verts, block, region, scc, detail.dir);
        true
    }

    /// `CLandBlock::generate` on a block that already has a mesh (`cells.md`
    /// §3.10(h) step 2): `ConstructVertices` and `TransAdjust` always; then,
    /// on a NEW `side_cell_count`, `ConstructPolygons` + `ConstructUVs`, or on
    /// the same one retail's `AdjPlanes` — which here is nothing further,
    /// because no plane is stored (see the module docs). A fresh [`generate`]
    /// is this on an empty mesh.
    pub fn regenerate(
        &mut self,
        block: &LandBlock,
        region: &RegionDesc,
        detail: BlockDetail,
    ) -> Result<(), TerrainError> {
        let divisor = detail.divisor as usize;
        let scc = CELLS_PER_EDGE / divisor;
        let same = !self.tris.is_empty() && self.side_cell_count() == scc;
        self.verts = construct_vertices(block, region, divisor);
        trans_adjust(&mut self.verts, block, region, scc, detail.dir);
        if !same {
            let (tris, cells) = construct_polygons(block, region, divisor)?;
            self.tris = tris;
            self.cells = cells;
        }
        Ok(())
    }

    /// `CLandCell::find_terrain_poly` (`world/scenery.md` §3.4 step 7): the
    /// triangle of this block containing a **block-local** `(x, y)`, by the
    /// 2-D XY test, with its plane.
    ///
    /// `None` when the point is outside the block, or — the case the spec's
    /// step 7 names — when the cell's two triangles do not contain it, which
    /// is a degenerate cell rather than a normal miss.
    ///
    /// **The same law lives once more in `ac_physics::collide::LandCell::
    /// terrain_poly`, and that duplication is deliberate**: the two are on
    /// opposite sides of the `ac-world` → `ac-physics` dependency edge and
    /// carry different types (a physics `Poly` holds the contact machinery a
    /// scenery placement has no use for). Merging them would invert the edge.
    pub fn poly_at(&self, x: f32, y: f32) -> Option<TerrainPoly> {
        if !(0.0..BLOCK_LENGTH).contains(&x) || !(0.0..BLOCK_LENGTH).contains(&y) {
            return None;
        }
        let scc = self.side_cell_count();
        if scc == 0 {
            return None;
        }
        // The cell edge on this mesh's grid: 24 m at full detail, `192 / scc`
        // on a reduced one (§3.10(a)'s `L`).
        let l = BLOCK_LENGTH / scc as f32;
        let cx = ((x / l).floor() as usize).min(scc - 1);
        let cy = ((y / l).floor() as usize).min(scc - 1);
        // `generate` emits cells `cx`-major and two triangles per cell in the
        // same order (§3.3), so the cell's triangles are at `i·2`, `i·2+1`.
        let i = cx * scc + cy;
        for k in 0..2 {
            let t = self.tris.get(i * 2 + k)?;
            let v: [[f32; 3]; 3] = [
                self.verts[t.idx[0] as usize],
                self.verts[t.idx[1] as usize],
                self.verts[t.idx[2] as usize],
            ];
            if !contains_xy(&v, x, y) {
                continue;
            }
            let (normal, d) = plane_of(&v)?;
            return Some(TerrainPoly {
                cell: (cx as u8, cy as u8),
                tri: k,
                normal,
                d,
            });
        }
        None
    }
}

/// 2-D containment by the sign of the three edge cross products, with the
/// boundary **included** on every edge — so a point on a cell's shared
/// diagonal belongs to the first triangle tested and never to neither.
fn contains_xy(v: &[[f32; 3]; 3], x: f32, y: f32) -> bool {
    let cross =
        |a: &[f32; 3], b: &[f32; 3]| (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
    let (c0, c1, c2) = (
        cross(&v[0], &v[1]),
        cross(&v[1], &v[2]),
        cross(&v[2], &v[0]),
    );
    (c0 >= 0.0 && c1 >= 0.0 && c2 >= 0.0) || (c0 <= 0.0 && c1 <= 0.0 && c2 <= 0.0)
}

/// The upward-oriented unit plane through three points; `None` if degenerate.
fn plane_of(v: &[[f32; 3]; 3]) -> Option<([f32; 3], f32)> {
    let u = [v[1][0] - v[0][0], v[1][1] - v[0][1], v[1][2] - v[0][2]];
    let w = [v[2][0] - v[0][0], v[2][1] - v[0][1], v[2][2] - v[0][2]];
    let mut n = [
        u[1] * w[2] - u[2] * w[1],
        u[2] * w[0] - u[0] * w[2],
        u[0] * w[1] - u[1] * w[0],
    ];
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if !len.is_finite() || len < 1e-12 {
        return None;
    }
    for c in &mut n {
        *c /= len;
    }
    if n[2] < 0.0 {
        n = [-n[0], -n[1], -n[2]];
    }
    let d = -(n[0] * v[0][0] + n[1] * v[0][1] + n[2] * v[0][2]);
    Some((n, d))
}

/// §3.3: the diagonal hash over **global** cell coordinates, 32-bit wrapping.
pub fn diagonal_hash(gx: u32, gy: u32) -> u32 {
    let a = gx.wrapping_mul(0x0CCA_C033).wrapping_add(0x6C1A_C587);
    a.wrapping_mul(gy)
        .wrapping_add(gx.wrapping_mul(0xBDE4_1C43))
        .wrapping_add(0xAE64_70DB)
}

/// §3.3: SW-NE iff `float32(t) · 2⁻³² ≥ 0.5`. The float32 conversion is
/// load-bearing: values in the top ulp band below 2³¹ round **up** and take
/// the SW-NE branch — this is not `t ≥ 0x80000000` (§4).
pub fn diagonal_sw_ne(t: u32) -> bool {
    (t as f32) >= 2_147_483_648.0
}

/// §3.5: the base terrain texture for one corner type — linear match on the
/// region's TexMerge terrain-tex table, entry-0 fallback.
fn terrain_tex(region: &RegionDesc, terrain_type: u8) -> Result<(DataId, bool), TerrainError> {
    let table = &region.land_surf.terrain_tex;
    match table.iter().find(|d| d.terrain_type == terrain_type as u32) {
        Some(d) => Ok((d.tex.tex, true)),
        None => Ok((
            table
                .first()
                .ok_or(TerrainError::EmptyTerrainTable)?
                .tex
                .tex,
            false,
        )),
    }
}

/// `CLandBlock::generate` (`cells.md` §3.10(h) steps 1–3) at the band
/// `detail` names: block-local coordinates; the world origin is
/// [`crate::block::block_origin`]. `BlockDetail::FULL` is the §3.2–§3.5 build.
pub fn generate(
    block: &LandBlock,
    region: &RegionDesc,
    detail: BlockDetail,
) -> Result<TerrainMesh, TerrainError> {
    let mut m = TerrainMesh {
        verts: Vec::new(),
        tris: Vec::new(),
        cells: Vec::new(),
    };
    m.regenerate(block, region, detail)?;
    Ok(m)
}

/// Build one block's full-detail terrain (§3.2–§3.5) — [`generate`] at the
/// core's band. Every caller that is not the resident square's `update_block`
/// (collision, scenery, the gates over one block) wants this.
pub fn build_terrain(block: &LandBlock, region: &RegionDesc) -> Result<TerrainMesh, TerrainError> {
    generate(block, region, BlockDetail::FULL)
}

/// `ConstructVertices` (§3.2, §3.10(a)): with `scc = 8 / divisor`,
/// `svc = scc + 1` and `L = 192 / scc`, `vertex[x·svc + y] = (x·L, y·L,
/// Land_Height_Table[height[(x·divisor)·9 + y·divisor]])` — a POINT sample of
/// every `divisor`-th height code, no average and no maximum.
pub fn construct_vertices(block: &LandBlock, region: &RegionDesc, divisor: usize) -> Vec<[f32; 3]> {
    let svc = CELLS_PER_EDGE / divisor + 1;
    let mut verts = vec![[0.0f32; 3]; svc * svc];
    construct_vertices_into(&mut verts, block, region, divisor);
    verts
}

/// [`construct_vertices`] into an existing `side_vertex_count²` array — the body
/// itself: `ConstructVertices` *"contains zero rel32 CALL/JMP bytes: it writes the
/// existing vertex array in place"* (`cells.md` §3.8.1(a), item BC1).
fn construct_vertices_into(
    verts: &mut [[f32; 3]],
    block: &LandBlock,
    region: &RegionDesc,
    divisor: usize,
) {
    let scc = CELLS_PER_EDGE / divisor;
    let svc = scc + 1;
    let l = BLOCK_LENGTH / scc as f32;
    for x in 0..svc {
        for y in 0..svc {
            verts[x * svc + y] = [
                x as f32 * l,
                y as f32 * l,
                region.height_table
                    [block.height[(x * divisor) * VERTS_PER_EDGE + y * divisor] as usize],
            ];
        }
    }
}

/// One edge of a block, as `TransAdjust` names it (§3.10(c)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    North,
    South,
    East,
    West,
}

impl Edge {
    /// The reduced vertex `i` along this edge: north `y = scc`, south `y = 0`,
    /// west `x = 0`, east `x = scc`.
    fn vertex(self, i: usize, scc: usize) -> (usize, usize) {
        match self {
            Edge::North => (i, scc),
            Edge::South => (i, 0),
            Edge::West => (0, i),
            Edge::East => (scc, i),
        }
    }

    /// The FULL-resolution vertex `k` along the same edge (0..=8).
    fn full(self, k: usize) -> (usize, usize) {
        self.vertex(k, CELLS_PER_EDGE)
    }
}

/// `TransAdjust` (§3.10(c)): runs iff `dir ≠ IN_VIEWER_BLOCK` and
/// `1 < scc < 8`.
///
/// **Pass 1**, the outer edges: NW/N/NE name the north edge, NW/W/SW the west,
/// SW/S/SE the south and SE/E/NE the east; on each named edge every odd vertex
/// takes `(z(i−1) + z(i+1)) · 0.5f` of its two neighbours along it, corners
/// never moved. **Pass 2**, only at `scc = 4` with an exact N/S/E/W direction,
/// the inner edge facing the core (south for NORTH, north for SOUTH, west for
/// EAST, east for WEST): every odd vertex `i` is LOWERED to
/// `min(z, 2·h(2i−1) − h(2i−2), 2·h(2i+1) − h(2i+2))`, `h(k)` the
/// full-resolution height `k` along that edge. A clamp that only lowers.
pub fn trans_adjust(
    verts: &mut [[f32; 3]],
    block: &LandBlock,
    region: &RegionDesc,
    scc: usize,
    dir: Direction,
) {
    use Direction::*;
    if dir == InViewerBlock || !(1 < scc && scc < CELLS_PER_EDGE) {
        return;
    }
    let svc = scc + 1;
    let at = |(x, y): (usize, usize)| x * svc + y;
    let outer = [
        (Edge::North, matches!(dir, NorthWest | North | NorthEast)),
        (Edge::West, matches!(dir, NorthWest | West | SouthWest)),
        (Edge::South, matches!(dir, SouthWest | South | SouthEast)),
        (Edge::East, matches!(dir, SouthEast | East | NorthEast)),
    ];
    for (edge, named) in outer {
        if !named {
            continue;
        }
        for i in (1..scc).step_by(2) {
            let a = verts[at(edge.vertex(i - 1, scc))][2];
            let b = verts[at(edge.vertex(i + 1, scc))][2];
            verts[at(edge.vertex(i, scc))][2] = (a + b) * 0.5;
        }
    }
    if scc != 4 {
        return;
    }
    let inner = match dir {
        North => Edge::South,
        South => Edge::North,
        East => Edge::West,
        West => Edge::East,
        _ => return,
    };
    let h = |k: usize| {
        let (x, y) = inner.full(k);
        region.height_table[block.height_index_at(x, y) as usize]
    };
    for i in (1..scc).step_by(2) {
        let k = 2 * i;
        let v = at(inner.vertex(i, scc));
        let z = verts[v][2];
        verts[v][2] = z
            .min(2.0 * h(k - 1) - h(k - 2))
            .min(2.0 * h(k + 1) - h(k + 2));
    }
}

/// `ConstructPolygons` + `ConstructUVs` on the grid of `divisor` (§3.3–§3.5,
/// §3.10(b)/(d)): two triangles per reduced cell over `svc`-stride indices,
/// the diagonal hashed on `gx = block_x·8 + cx` with the REDUCED `cx` (not
/// scaled by the divisor), and each cell's four corner terrain words read on
/// the `divisor` stride into a code word whose scale nibble is 4 below full
/// detail.
fn construct_polygons(
    block: &LandBlock,
    region: &RegionDesc,
    divisor: usize,
) -> Result<(Vec<TerrainTri>, Vec<CellDesc>), TerrainError> {
    let bx = ac_dat::did::cell_block_x(block.id) as u32;
    let by = ac_dat::did::cell_block_y(block.id) as u32;
    let scc = CELLS_PER_EDGE / divisor;
    let svc = scc + 1;

    let mut tris = Vec::with_capacity(scc * scc * 2);
    let mut cells = Vec::with_capacity(scc * scc);
    for cx in 0..scc {
        for cy in 0..scc {
            // §3.3: the cell's four corner vertex indices, 9 replaced by svc.
            let c00 = (cx * svc + cy) as u16;
            let c10 = c00 + svc as u16;
            let c01 = c00 + 1;
            let c11 = c10 + 1;

            // §3.3 / §3.10(b): diagonal from global coordinates, the reduced
            // cell index unscaled.
            let t = diagonal_hash(bx * 8 + cx as u32, by * 8 + cy as u32);
            let sw_ne = diagonal_sw_ne(t);
            let cell = (cx as u8, cy as u8);
            // §3.3/§3.4: the two triangles in stored winding; UV indices are
            // the corner roles (c00→0, c10→1, c11→2, c01→3, retail ROT_0).
            if sw_ne {
                tris.push(TerrainTri {
                    idx: [c00, c10, c11],
                    cell,
                    uv: [0, 1, 2],
                    sw_ne,
                });
                tris.push(TerrainTri {
                    idx: [c00, c11, c01],
                    cell,
                    uv: [0, 2, 3],
                    sw_ne,
                });
            } else {
                tris.push(TerrainTri {
                    idx: [c00, c10, c01],
                    cell,
                    uv: [0, 1, 3],
                    sw_ne,
                });
                tris.push(TerrainTri {
                    idx: [c11, c01, c10],
                    cell,
                    uv: [2, 3, 1],
                    sw_ne,
                });
            }

            // §3.5: four corner terrain words → types, roads, packed code.
            // §3.5.1 / §3.10(d): the corner words on the divisor stride — the
            // full-resolution vertices at the reduced cell's own corners.
            let (x0, y0, x1, y1) = (
                cx * divisor,
                cy * divisor,
                (cx + 1) * divisor,
                (cy + 1) * divisor,
            );
            let corners = [
                block.terrain_at(x0, y0),
                block.terrain_at(x1, y0),
                block.terrain_at(x1, y1),
                block.terrain_at(x0, y1),
            ];
            let types = corners.map(|w| w.terrain_type() as u8);
            let roads = corners.map(|w| w.road_code() as u8);
            let code = crate::texmerge::cell_code(types, roads, divisor as u32);
            let roads_equal = roads.iter().all(|&r| r == roads[0]);
            let uniform = roads_equal && (roads[0] != 0 || types.iter().all(|&t| t == types[0]));

            let mut tex = [DataId::new(0); 4];
            let mut tex_hit = [false; 4];
            for i in 0..4 {
                let (did, hit) = terrain_tex(region, types[i])?;
                tex[i] = did;
                tex_hit[i] = hit;
            }
            cells.push(CellDesc {
                cx: cx as u8,
                cy: cy as u8,
                types,
                roads,
                code,
                uniform,
                tex,
                tex_hit,
            });
        }
    }

    Ok((tris, cells))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// cells.md §6 hand-walk: block 0x44B4FFFF cell (0,0) — gx 544, gy 1440
    /// hash to 0xCB19329B (top bit set → SW-NE).
    #[test]
    fn hand_walk_hash() {
        let t = diagonal_hash(544, 1440);
        assert_eq!(t, 0xCB19_329B);
        assert!(diagonal_sw_ne(t));
    }

    /// §3.3: the normative rule is IEEE round-to-nearest-even on the u32 →
    /// f32 conversion. Below 2³¹ the ulp is 128, so 0x7FFFFF80 (= 2³¹ − 128)
    /// is exactly representable and does NOT round up; the round-up band is
    /// [0x7FFFFFC0, 0x7FFFFFFF] (the midpoint ties to the even 2³¹). The §4
    /// prose citing 0x7FFFFF80 as the band start overstates it by half an
    /// ulp — logged to the RE backlog; the conversion rule is what binds.
    #[test]
    fn float32_rounding_band() {
        assert!(diagonal_sw_ne(0x8000_0000));
        assert!(diagonal_sw_ne(0x7FFF_FFFF));
        assert!(diagonal_sw_ne(0x7FFF_FFC0));
        assert!(!diagonal_sw_ne(0x7FFF_FFBF));
        assert!(!diagonal_sw_ne(0x7FFF_FF80));
        assert!(!diagonal_sw_ne(0));
    }

    /// A 2×2-cell corner of a mesh, hand-built: four cells over a 3×3 patch
    /// of the 9×9 grid, with a plane tilted along x so the solved z is
    /// checkable by arithmetic rather than against the code that produced it.
    ///
    /// Only the fields [`TerrainMesh::poly_at`] reads are filled — it walks
    /// `tris` and `verts` and never touches `cells` — so the fixture states
    /// exactly what the function depends on.
    fn tilted_mesh() -> TerrainMesh {
        let verts: Vec<[f32; 3]> = (0..VERTS_PER_EDGE)
            .flat_map(|x| {
                (0..VERTS_PER_EDGE).map(move |y| {
                    [
                        x as f32 * SQUARE_LENGTH,
                        y as f32 * SQUARE_LENGTH,
                        // z = x/2, so every plane's normal leans the same way
                        // and the solve has one right answer everywhere.
                        x as f32 * SQUARE_LENGTH * 0.5,
                    ]
                })
            })
            .collect();
        let mut tris = Vec::new();
        for cx in 0..CELLS_PER_EDGE {
            for cy in 0..CELLS_PER_EDGE {
                let c00 = (cx * VERTS_PER_EDGE + cy) as u16;
                let (c10, c01, c11) = (c00 + 9, c00 + 1, c00 + 10);
                tris.push(TerrainTri {
                    idx: [c00, c10, c11],
                    cell: (cx as u8, cy as u8),
                    uv: [0, 1, 2],
                    sw_ne: true,
                });
                tris.push(TerrainTri {
                    idx: [c00, c11, c01],
                    cell: (cx as u8, cy as u8),
                    uv: [0, 2, 3],
                    sw_ne: true,
                });
            }
        }
        TerrainMesh {
            verts,
            tris,
            cells: Vec::new(),
        }
    }

    /// `find_terrain_poly` lands in the right CELL, and the plane it returns
    /// solves the height the surface actually has there.
    #[test]
    fn poly_at_finds_the_cell_and_solves_its_plane() {
        let m = tilted_mesh();
        for &(x, y, cx, cy) in &[
            (0.0f32, 0.0f32, 0u8, 0u8),
            (23.9, 23.9, 0, 0),
            (24.0, 0.0, 1, 0),
            (50.0, 30.0, 2, 1),
            (191.9, 191.9, 7, 7),
        ] {
            let p = m.poly_at(x, y).expect("inside the block");
            assert_eq!(p.cell, (cx, cy), "at ({x}, {y})");
            let z = p.z_at(x, y).expect("a heightfield plane is never vertical");
            assert!((z - x * 0.5).abs() < 1e-3, "at ({x}, {y}): z = {z}");
            // The normal is UPWARD, which is what makes `CheckSlope`'s bounds
            // readable as normal-z with 1.0 flat (`scenery.md` §4).
            assert!(p.normal[2] > 0.0);
        }
    }

    /// Outside the block there is no polygon — `scenery.md` §3.4 step 4 has
    /// already rejected such a point, so reaching here with one is a skipped
    /// step and must not silently answer with an edge cell.
    #[test]
    fn poly_at_refuses_a_point_outside_the_block() {
        let m = tilted_mesh();
        assert!(m.poly_at(-0.01, 10.0).is_none());
        assert!(m.poly_at(10.0, BLOCK_LENGTH).is_none());
        assert!(m
            .poly_at(BLOCK_LENGTH - 0.01, BLOCK_LENGTH - 0.01)
            .is_some());
    }

    /// **Every point of a cell belongs to one of its two triangles.** The
    /// containment test includes the boundary on all three edges, so a point
    /// exactly on the shared diagonal is claimed by the first triangle tested
    /// and never by neither — which would show up as a scene object silently
    /// dropped at §3.4 step 7 on a line through every cell in the world.
    #[test]
    fn the_two_triangles_of_a_cell_cover_it_with_no_gap() {
        let m = tilted_mesh();
        for i in 0..=24u32 {
            for j in 0..=24u32 {
                let (x, y) = (i as f32, j as f32);
                if x >= SQUARE_LENGTH || y >= SQUARE_LENGTH {
                    continue;
                }
                assert!(m.poly_at(x, y).is_some(), "no triangle at ({x}, {y})");
            }
        }
        // The diagonal itself, sampled between the two corners it joins.
        for k in 1..24u32 {
            let v = k as f32;
            assert!(m.poly_at(v, v).is_some(), "the SW-NE diagonal at {v}");
        }
    }
}

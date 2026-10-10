//! GfxObj → indexed triangle-list mesh (`specs/world/objects.md` §3.1–§3.5).
//!
//! The construction replicates the retail built-mesh pipeline exactly: each
//! **drawing** polygon (never the physics section, §4) becomes a corner-0
//! triangle fan; double-sided polygons also emit a back face (`sides_type` 1
//! reverses the back winding and reuses the pos surface/UVs, `sides_type` 2
//! keeps the front winding and uses the neg surface/UVs — both negate the
//! normal, §3.2); every output vertex is a unique (layer, source-position)
//! pair with `layer = uv_index` on the front and `max_uv + uv_index` on a
//! back face (§3.3); and the index buffer is grouped into per-surface subsets
//! (§3.5). Diffuse and the detail-tiling second UV set are runtime values and
//! are not part of the static geometry (§3.3).

use ac_dat::gfxobj::{GfxObj, Vertex};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Clone, Error)]
pub enum MeshError {
    /// The record has no drawing section — the format allows physics-only
    /// meshes, which simply have nothing to draw (§3.1).
    #[error("no drawing section to build a mesh from")]
    NoDrawing,
    /// A drawing polygon with fewer than 3 corners cannot fan (§3.2).
    #[error("drawing polygon {0} has {1} corners, a fan needs 3")]
    DegeneratePolygon(usize, usize),
    /// The output expansion exceeded the u16 index space.
    #[error("{0} output vertices exceed the u16 index space")]
    TooManyVertices(usize),
}

/// One output vertex — the static fields `copyVert` writes (§3.3): position
/// verbatim, the source normal with the back-face sign applied, and the UV
/// pair chosen by the corner's u8 UV index (clamped to (0,0) when out of
/// range, negative-as-signed, or absent, §3.4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

/// One subset (attribute range): the faces painted with one surface (§3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subset {
    /// The surface index — the id used to pick `curr_surfaces[k]` at draw.
    pub surface: u16,
    pub face_start: u32,
    pub face_count: u32,
    /// Min output-vertex id used by these faces.
    pub vertex_start: u32,
    /// Max used id − min used id + 1.
    pub vertex_count: u32,
    /// `render/material.md` §3.5: true when any polygon feeding this subset
    /// has `stippling > 0` — the per-polygon property promoted to per-subset
    /// at mesh build (the subset-mask bit 0 the binding law reads as WRAP
    /// addressing, §3.4).
    pub stippled: bool,
}

/// The built mesh: surface-grouped triangle list over expanded vertices.
#[derive(Debug, Clone, PartialEq)]
pub struct TriMesh {
    /// The record's own surface DIDs — the *default* surface array; a part
    /// may override it at draw (§3.5).
    pub surfaces: Vec<ac_types::DataId>,
    pub vertices: Vec<MeshVertex>,
    /// 3 indices per face, faces grouped by surface in ascending surface
    /// order, polygon order within a group (§3.5).
    pub indices: Vec<u16>,
    /// One entry per surface with ≥ 1 face, ascending (§3.5).
    pub subsets: Vec<Subset>,
    /// `CGfxObj::drawing_sphere` — the **drawing BSP root node's** sphere as
    /// (centre, radius) in model space (`dat/gfxobj.md` §3.2/§3.6; the same
    /// member `ac_world::pick` reads).
    ///
    /// It is here because `render/lighting.md` §3.6.2 makes it the light
    /// selector's input: `RenderDeviceD3D::DrawMesh` calls
    /// `viewconeCheck(gfxobj->drawing_sphere)` before `DrawMeshInternal`, and
    /// that call is what writes `local_object_center` / `local_object_radius`
    /// — the two globals §3.6.4's acceptance test measures against. A client
    /// that skips the view-cone check must still produce them.
    ///
    /// `None` for a record whose root kind stores no sphere on disk, and `None`
    /// for an **indoor cell's** room mesh: a cell mesh is not an object, takes
    /// no per-mesh light selection (§3.4 burns it instead) and has no
    /// `drawing_sphere` of its own.
    pub drawing_sphere: Option<([f32; 3], f32)>,
}

/// **Item MR1 — `world/memory.md` S7 (d) / S11.1 D1: a mesh record's device copy is freed
/// with the record** (the record's destructor, `world/objects.md` §3.8). A `TriMesh` held in
/// an `Arc` IS the record (the GFXOBJ store's, a cell's room mesh): its last drop is the
/// record's destroy — the cache's `UseTime`, the maximum arm, a cell's `Destroy` — and this
/// hook, installed by the crate that keeps the device copies, frees that record's copy in the
/// same event. It is handed the record's identity (its address, which a holder's `Weak`
/// keeps from reuse) and must neither drop a `TriMesh` nor be called with a lock it takes.
static ON_RECORD_DESTROYED: std::sync::OnceLock<fn(usize)> = std::sync::OnceLock::new();

/// Item MR1: install the destroy hook (the first install wins; every later call is a no-op).
pub fn set_record_destroyed_hook(hook: fn(usize)) {
    let _ = ON_RECORD_DESTROYED.set(hook);
}

impl Drop for TriMesh {
    fn drop(&mut self) {
        if let Some(hook) = ON_RECORD_DESTROYED.get() {
            hook(self as *const TriMesh as usize);
        }
    }
}

/// §3.4: the per-corner UV index — the polygon's list entry, or 0 when the
/// record stores no list (stippling bits 2/3, surfaced as `None` by `ac-dat`).
fn uv_index(list: Option<&Vec<u8>>, corner: usize) -> u8 {
    list.map_or(0, |l| l[corner])
}

/// §3.4: `copyVert`'s UV clamp — out-of-range, negative (u8 read as signed),
/// or no UV list at all → (0, 0).
fn uv_value(v: &Vertex, idx: u8) -> [f32; 2] {
    if idx >= 0x80 {
        return [0.0, 0.0];
    }
    v.uvs.get(idx as usize).copied().unwrap_or([0.0, 0.0])
}

/// The (layer, source-position) output-vertex key (§3.3).
type Key = (u32, u16);

struct Expander<'g> {
    verts: &'g [Vertex],
    max_uv: u32,
    ids: HashMap<Key, u16>,
    out: Vec<MeshVertex>,
}

impl Expander<'_> {
    /// Assign (or reuse) the output id for one polygon-corner use, writing
    /// the vertex data on first sight (§3.3).
    fn id(&mut self, source: u16, layer: u32, sign: f32, uv: [f32; 2]) -> Result<u16, MeshError> {
        if let Some(&id) = self.ids.get(&(layer, source)) {
            return Ok(id);
        }
        let id = self.out.len();
        if id > u16::MAX as usize {
            return Err(MeshError::TooManyVertices(id + 1));
        }
        let sv = &self.verts[source as usize];
        self.out.push(MeshVertex {
            pos: sv.origin,
            normal: [
                sv.normal[0] * sign,
                sv.normal[1] * sign,
                sv.normal[2] * sign,
            ],
            uv,
        });
        self.ids.insert((layer, source), id as u16);
        Ok(id as u16)
    }
}

/// Per polygon: the output ids of its front corners and (when double-sided)
/// its back corners, in corner order.
struct PolyIds {
    front: Vec<u16>,
    back: Vec<u16>,
}

/// A GfxObj's drawing mesh — **every drawing polygon, the doorway polygons a
/// building's `PORT` nodes name included.**
///
/// Until roadmap BB3 this dropped the `PORT`-node polygons from a building's
/// shell, reading `world/portals.md` §4.3 (h)+(i)'s "a hole in the shell" as a
/// mesh rule and measuring that 4 of Holtburg's 50 doorway polygons would
/// otherwise draw opaque. That was this client's own reading of the spec, and A·R116 found the real
/// mechanism one stage later: `world/envcell.md` §3.11.1 — `ConstructMesh`
/// meshes every polygon ("the builder could not do otherwise"; only the
/// polygon array crosses the call), and `D3DPolyRender::DrawMesh` skips, at
/// draw time, every SUBSET whose surface carries no image while a building
/// shell (`ObjBuildingOrBuildingPart`) or a cell (the 4th argument) is
/// drawing. So the mesh holds the doorway polygons, and
/// `ac_render::statics::build_scene` refuses their subsets by the surface
/// rule — which also means a doorway polygon on a TEXTURED surface now draws
/// in the shell, as the spec says it does (§3.11.1: the textured ones survive
/// the filter). The `PORT` pairs themselves are still read for the portal walk
/// (`crate::buildings::port_chain`).
pub fn build_mesh(g: &GfxObj) -> Result<TriMesh, MeshError> {
    let drawing = g.drawing.as_ref().ok_or(MeshError::NoDrawing)?;
    let mut m = build_mesh_from(&g.vertices, &drawing.polygons, g.surfaces.clone())?;
    m.drawing_sphere = drawing.bsp.sphere().map(|s| (s.center, s.radius));
    Ok(m)
}

/// The construction above over a vertex array, a **drawing** polygon list and
/// the surface array those polygons' `pos_surface` indexes.
///
/// It is split out because retail builds an indoor cell's mesh with the *same*
/// function it builds a GfxObj's with: `CEnvCell::UnPack` calls
/// `D3DPolyRender::ConstructMesh(num_surfaces, surfaces, &structure->vertex_array,
/// structure->num_polygons, structure->polygons, 3.0f, 1, &constructed_mesh)`
/// (`world/envcell.md` §3.11), where the GfxObj path passes the same arguments off
/// the record and a detail factor of 1.0. The two differ in **where the surface
/// array comes from** and nowhere else: a GfxObj carries its own, while a cell
/// polygon's `pos_surface` indexes the *EnvCell's* list, which is how one shared
/// `CCellStruct` re-textures per cell (§3.2 field 7 / §3.9 / §4). So the caller
/// supplies it, and the geometry rules stay one implementation.
///
/// The detail factor is NOT a light factor and does not appear here: in retail it
/// picks FVF 0x252 over 0x152 (`render/lighting.md` §3.4), a vertex-format choice
/// this client does not model. The burn-in's own factor is `static_light_factor`
/// = 1.3 and lives in `ac_render::lighting`.
pub fn build_mesh_from(
    vertices: &[Vertex],
    polygons: &[ac_dat::gfxobj::Polygon],
    surfaces: Vec<ac_types::DataId>,
) -> Result<TriMesh, MeshError> {
    // §3.3: max_uv = max(1, max over the vertex array of num_uvs).
    let max_uv = vertices
        .iter()
        .map(|v| v.uvs.len() as u32)
        .max()
        .unwrap_or(0)
        .max(1);

    let mut ex = Expander {
        verts: vertices,
        max_uv,
        ids: HashMap::new(),
        out: Vec::new(),
    };

    // ---- first pass: id assignment, polygons in order, corners in order —
    // front key, then the shared-back key (sides 1), then the neg-back key
    // (sides 2) — creating an id the first time a key is seen (§3.3).
    let mut ids = Vec::with_capacity(polygons.len());
    for (pi, p) in polygons.iter().enumerate() {
        let n = p.vertex_ids.len();
        if n < 3 {
            return Err(MeshError::DegeneratePolygon(pi, n));
        }
        let mut pid = PolyIds {
            front: Vec::with_capacity(n),
            back: Vec::new(),
        };
        for (c, &src) in p.vertex_ids.iter().enumerate() {
            let fidx = uv_index(p.pos_uv_indices.as_ref(), c);
            let sv = &vertices[src as usize];
            pid.front
                .push(ex.id(src, fidx as u32, 1.0, uv_value(sv, fidx))?);
            match p.sides_type {
                // §3.2: shared back — same surface, same (pos) UVs, normal
                // negated; layer offset by max_uv.
                1 => {
                    pid.back
                        .push(ex.id(src, ex.max_uv + fidx as u32, -1.0, uv_value(sv, fidx))?);
                }
                // §3.2: separate back — neg UV list, normal negated.
                2 => {
                    let bidx = uv_index(p.neg_uv_indices.as_ref(), c);
                    pid.back
                        .push(ex.id(src, ex.max_uv + bidx as u32, -1.0, uv_value(sv, bidx))?);
                }
                _ => {}
            }
        }
        ids.push(pid);
    }

    // ---- bucket faces by surface (§3.5): front and shared-back triangles
    // into pos_surface, separate-back triangles into neg_surface.
    let nsurf = surfaces.len();
    let mut counts = vec![0u32; nsurf];
    // material.md §3.5: subset-mask bit 0 — any polygon of the subset with
    // stippling > 0. A polygon marks every surface bucket it feeds.
    let mut stippled = vec![false; nsurf];
    for p in polygons {
        let fan = (p.vertex_ids.len() - 2) as u32;
        counts[p.pos_surface as usize] += fan;
        if p.stippling > 0 {
            stippled[p.pos_surface as usize] = true;
        }
        match p.sides_type {
            1 => counts[p.pos_surface as usize] += fan,
            2 => {
                counts[p.neg_surface as usize] += fan;
                if p.stippling > 0 {
                    stippled[p.neg_surface as usize] = true;
                }
            }
            _ => {}
        }
    }
    let mut starts = vec![0u32; nsurf];
    let mut acc = 0u32;
    for (s, c) in counts.iter().enumerate() {
        starts[s] = acc;
        acc += c;
    }
    let total_faces = acc as usize;

    // ---- emit triangles: polygons in order; per polygon the front fan
    // `[0, t+1, t+2]`, then the back fan — reversed `[t+2, t+1, 0]` for the
    // shared back, front winding for the separate back (§3.2).
    let mut indices = vec![0u16; total_faces * 3];
    let mut cursor = starts.clone();
    let mut place = |surface: u16, tri: [u16; 3], cursor: &mut Vec<u32>| {
        let f = cursor[surface as usize] as usize;
        indices[f * 3..f * 3 + 3].copy_from_slice(&tri);
        cursor[surface as usize] += 1;
    };
    for (p, pid) in polygons.iter().zip(&ids) {
        let n = p.vertex_ids.len();
        for t in 0..n - 2 {
            place(
                p.pos_surface,
                [pid.front[0], pid.front[t + 1], pid.front[t + 2]],
                &mut cursor,
            );
        }
        match p.sides_type {
            1 => {
                for t in 0..n - 2 {
                    place(
                        p.pos_surface,
                        [pid.back[t + 2], pid.back[t + 1], pid.back[0]],
                        &mut cursor,
                    );
                }
            }
            2 => {
                for t in 0..n - 2 {
                    place(
                        p.neg_surface,
                        [pid.back[0], pid.back[t + 1], pid.back[t + 2]],
                        &mut cursor,
                    );
                }
            }
            _ => {}
        }
    }
    debug_assert!(cursor
        .iter()
        .zip(&starts)
        .zip(&counts)
        .all(|((cur, start), count)| cur - start == *count));

    // ---- subset table: one entry per surface with ≥ 1 face, ascending, with
    // the min/max output-vertex id used by its faces (§3.5).
    let mut subsets = Vec::new();
    for s in 0..nsurf {
        if counts[s] == 0 {
            continue;
        }
        let (f0, fc) = (starts[s], counts[s]);
        let used = &indices[f0 as usize * 3..(f0 + fc) as usize * 3];
        let lo = *used.iter().min().expect("non-empty subset");
        let hi = *used.iter().max().expect("non-empty subset");
        subsets.push(Subset {
            surface: s as u16,
            face_start: f0,
            face_count: fc,
            vertex_start: lo as u32,
            vertex_count: (hi - lo + 1) as u32,
            stippled: stippled[s],
        });
    }

    Ok(TriMesh {
        surfaces,
        vertices: ex.out,
        indices,
        subsets,
        drawing_sphere: None,
    })
}

/// Test scaffolding shared with `Polygon` construction. Real records come from
/// `ac-dat`; tests synthesize the same structs from spec examples.
#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::gfxobj::{BspLeaf, BspNode, Polygon, Section};
    use ac_types::DataId;

    fn vert(x: f32, y: f32, z: f32, uvs: &[[f32; 2]]) -> Vertex {
        Vertex {
            vert_id: 0,
            origin: [x, y, z],
            normal: [0.0, 0.0, 1.0],
            uvs: uvs.to_vec(),
        }
    }

    fn poly(
        sides_type: u32,
        verts: &[u16],
        pos_uv: Option<&[u8]>,
        neg_uv: Option<&[u8]>,
    ) -> Polygon {
        Polygon {
            poly_id: 0,
            stippling: 0,
            sides_type,
            pos_surface: 0,
            neg_surface: if sides_type == 2 { 1 } else { 0xFFFF },
            vertex_ids: verts.to_vec(),
            pos_uv_indices: pos_uv.map(<[u8]>::to_vec),
            neg_uv_indices: neg_uv.map(<[u8]>::to_vec),
        }
    }

    fn gfx(vertices: Vec<Vertex>, polygons: Vec<Polygon>, nsurf: usize) -> GfxObj {
        GfxObj {
            id: DataId::new(0x0100_0001),
            flags: 2,
            surfaces: (0..nsurf as u32)
                .map(|i| DataId::new(0x0800_0000 + i))
                .collect(),
            vertices,
            physics: None,
            sort_center: [0.0; 3],
            drawing: Some(Section {
                polygons,
                bsp: BspNode::Leaf(BspLeaf {
                    leaf_index: 0,
                    physics: None,
                }),
            }),
            degrade: None,
        }
    }

    /// objects.md §6 hand-walk (0x010012A7 shape): single-sided, all UV index
    /// 0 → identity vertex map; a 4-gon fans as [0,1,2], [0,2,3] in stored
    /// winding; a following triangle keeps its stored order.
    #[test]
    fn single_sided_fan() {
        let uv = [[0.5, 0.5]];
        let g = gfx(
            vec![
                vert(0.0, 0.0, 0.0, &uv),
                vert(1.0, 0.0, 0.0, &uv),
                vert(1.0, 1.0, 0.0, &uv),
                vert(0.0, 1.0, 0.0, &uv),
                vert(2.0, 0.0, 0.0, &uv),
            ],
            vec![
                poly(0, &[0, 1, 2, 3], Some(&[0, 0, 0, 0]), None),
                poly(0, &[2, 1, 4], Some(&[0, 0, 0]), None),
            ],
            1,
        );
        let m = build_mesh(&g).unwrap();
        assert_eq!(
            m.vertices.len(),
            5,
            "same (layer, pos) keys share output ids"
        );
        assert_eq!(m.indices, vec![0, 1, 2, 0, 2, 3, 2, 1, 4]);
        assert_eq!(m.subsets.len(), 1);
        assert_eq!(
            m.subsets[0],
            Subset {
                surface: 0,
                face_start: 0,
                face_count: 3,
                vertex_start: 0,
                vertex_count: 5,
                stippled: false
            }
        );
        assert_eq!(m.vertices[0].normal, [0.0, 0.0, 1.0]);
        assert_eq!(m.vertices[0].uv, [0.5, 0.5]);
    }

    /// objects.md §6 hand-walk (0x01000F19 shape): one double-sided
    /// (`sides_type` 1) triangle with no UV lists → 6 output vertices, front
    /// ids 0/2/4 with +normal, back ids 1/3/5 with −normal; front `[0,2,4]`,
    /// back `[5,3,1]` (reversed).
    #[test]
    fn double_sided_shared_back() {
        let g = gfx(
            vec![
                vert(0.0, 0.0, 0.0, &[]),
                vert(1.0, 0.0, 0.0, &[]),
                vert(0.0, 1.0, 0.0, &[]),
            ],
            vec![poly(1, &[0, 1, 2], None, None)],
            1,
        );
        let m = build_mesh(&g).unwrap();
        assert_eq!(m.vertices.len(), 6);
        assert_eq!(m.indices, vec![0, 2, 4, 5, 3, 1]);
        assert_eq!(m.vertices[0].normal, [0.0, 0.0, 1.0]);
        assert_eq!(m.vertices[1].normal, [-0.0, -0.0, -1.0]);
        // No UV list → index 0 → no UVs at all → clamp to (0,0) (§3.4).
        assert_eq!(m.vertices[0].uv, [0.0, 0.0]);
    }

    /// §3.2: the `sides_type` 2 back keeps the *front* winding, takes the neg
    /// surface and neg UV list, and negates the normal.
    #[test]
    fn double_sided_separate_back() {
        let uvs = [[0.1, 0.1], [0.9, 0.9]];
        let g = gfx(
            vec![
                vert(0.0, 0.0, 0.0, &uvs),
                vert(1.0, 0.0, 0.0, &uvs),
                vert(0.0, 1.0, 0.0, &uvs),
            ],
            vec![poly(2, &[0, 1, 2], Some(&[0, 0, 0]), Some(&[1, 1, 1]))],
            2,
        );
        let m = build_mesh(&g).unwrap();
        assert_eq!(m.vertices.len(), 6);
        // Front in surface-0's bucket, back (front winding) in surface-1's.
        assert_eq!(m.indices[0..3], [0, 2, 4]);
        assert_eq!(m.indices[3..6], [1, 3, 5]);
        assert_eq!(m.subsets.len(), 2);
        assert_eq!(m.subsets[0].surface, 0);
        assert_eq!(m.subsets[1].surface, 1);
        assert_eq!(m.vertices[1].normal, [-0.0, -0.0, -1.0]);
        assert_eq!(m.vertices[1].uv, [0.9, 0.9]);
    }

    /// §3.3: a position used with two different UV indices splits into two
    /// output vertices; §3.4: an out-of-range or sign-bit index clamps the
    /// value to (0,0) but still keys its own layer.
    #[test]
    fn uv_split_and_clamp() {
        let uvs = [[0.1, 0.2], [0.3, 0.4]];
        let g = gfx(
            vec![
                vert(0.0, 0.0, 0.0, &uvs),
                vert(1.0, 0.0, 0.0, &uvs),
                vert(0.0, 1.0, 0.0, &uvs),
            ],
            vec![
                poly(0, &[0, 1, 2], Some(&[0, 0, 0]), None),
                poly(0, &[0, 1, 2], Some(&[1, 0, 0]), None),
                poly(0, &[0, 1, 2], Some(&[5, 0, 0]), None),
                poly(0, &[0, 1, 2], Some(&[0x80, 0, 0]), None),
            ],
            1,
        );
        let m = build_mesh(&g).unwrap();
        // Corner-0 of the four polygons: layers 0, 1, 5, 0x80 → 4 distinct
        // outputs for source 0; corners 1/2 shared across all.
        assert_eq!(m.vertices.len(), 6);
        assert_eq!(m.vertices[m.indices[3] as usize].uv, [0.3, 0.4]);
        assert_eq!(m.vertices[m.indices[6] as usize].uv, [0.0, 0.0]);
        assert_eq!(m.vertices[m.indices[9] as usize].uv, [0.0, 0.0]);
    }

    /// §3.5: faces are bucketed by surface (ascending), not polygon order,
    /// and the subset table partitions the face list contiguously.
    #[test]
    fn surface_grouping() {
        let uv = [[0.0, 0.0]];
        let mut p0 = poly(0, &[0, 1, 2], Some(&[0, 0, 0]), None);
        p0.pos_surface = 1;
        let p1 = poly(0, &[0, 1, 2], Some(&[0, 0, 0]), None); // surface 0
        let g = gfx(
            vec![
                vert(0.0, 0.0, 0.0, &uv),
                vert(1.0, 0.0, 0.0, &uv),
                vert(0.0, 1.0, 0.0, &uv),
            ],
            vec![p0, p1],
            2,
        );
        let m = build_mesh(&g).unwrap();
        // Surface 0's face (from the *second* polygon) comes first.
        assert_eq!(m.subsets[0].surface, 0);
        assert_eq!(m.subsets[0].face_start, 0);
        assert_eq!(m.subsets[1].surface, 1);
        assert_eq!(m.subsets[1].face_start, 1);
    }

    #[test]
    fn degenerate_polygon_errors() {
        let g = gfx(
            vec![vert(0.0, 0.0, 0.0, &[]), vert(1.0, 0.0, 0.0, &[])],
            vec![poly(0, &[0, 1], None, None)],
            1,
        );
        assert!(matches!(
            build_mesh(&g),
            Err(MeshError::DegeneratePolygon(0, 2))
        ));
    }

    #[test]
    fn physics_only_errors() {
        let mut g = gfx(vec![], vec![], 1);
        g.drawing = None;
        assert!(matches!(build_mesh(&g), Err(MeshError::NoDrawing)));
    }
}

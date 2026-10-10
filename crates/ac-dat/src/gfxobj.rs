//! GfxObj records: one rigid mesh — surface refs, vertex array, physics and
//! drawing polygon sections, and the two embedded BSP trees.
//!
//! Implemented from `specs/dat/gfxobj.md` (§ references below). Scope is
//! parsing the stored bytes to a plain mesh struct: no GPU buffers, no BSP
//! traversal semantics, no load-time reconstruction (planes, bound boxes, and
//! sphere pointers are rebuilt by consumers if they need them, §3.7).
//!
//! Callers hand `GfxObj::parse` the container's stored bytes for one record.
//! Records are tightly packed — serializer alignment is off (§3.1) — so nothing
//! here ever aligns, and the record must be consumed **exactly**: short or
//! surplus bytes are errors (§3.2/§6).
//!
//! Two properties of the format shape this module's contract (§4):
//! - **Uninitialized bytes are part of the format.** Empty physics leaves carry
//!   16 bytes of 0xCD fill where their sphere would be, and childless BSP nodes
//!   (BPOL / BpIn) carry 0xCD-fill planes. The parser stores them as the floats
//!   they decode to; `Plane::is_cd_fill` / `Sphere::is_cd_fill` recognize the
//!   pattern so consumers can treat them as garbage-by-design.
//! - **The client has no bounds checks**, and two retail records ship broken
//!   indices it tolerates. The parser therefore validates *layout only*; index
//!   containment (vertex ids, UV indices, surface indices, BSP poly indices)
//!   is the parity harness's job, where the §4 wart records are exempted by
//!   DID. A reader that hard-failed them would reject retail data.

use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// §3.2 `flags` bits: which optional pieces the record carries.
pub const FLAG_PHYSICS: u32 = 1 << 0;
pub const FLAG_DRAWING: u32 = 1 << 1;
pub const FLAG_DEGRADE: u32 = 1 << 3;

/// Stack-safety guard on BSP recursion. An implementation limit, not a spec
/// claim: no retail tree approaches it (the recipe's full-population runs
/// bound retail depth well below this), but a malformed input must not be able
/// to overflow the stack.
const MAX_BSP_DEPTH: usize = 2048;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GfxError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- records are consumed exactly (§3.2/§6)")]
    Surplus { consumed: usize, have: usize },
    #[error(
        "vertex type {0}: only CSWVertexType (1) carries vertex data in the load path; \
         every retail record is type 1, anything else is unsupported here (§3.4)"
    )]
    UnsupportedVertexType(u32),
    #[error(
        "BSP nested deeper than {max} nodes -- stack-safety guard, far beyond any retail tree"
    )]
    BspTooDeep { max: usize },
}

type Result<T> = std::result::Result<T, GfxError>;

impl From<Short> for GfxError {
    fn from(s: Short) -> Self {
        GfxError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.6: a splitting plane — normal then d, 16 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub normal: [f32; 3],
    pub d: f32,
}

impl Plane {
    /// §3.6/§4: childless nodes (BPOL / BpIn) carry 16 bytes of 0xCD fill here
    /// in every retail instance — garbage-by-design, not corruption.
    pub fn is_cd_fill(&self) -> bool {
        self.normal
            .iter()
            .chain([&self.d])
            .all(|f| f.to_bits() == 0xCDCD_CDCD)
    }
}

/// §3.6: a bounding sphere (CSphere) — center then radius, 16 bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub center: [f32; 3],
    pub radius: f32,
}

impl Sphere {
    /// §3.6/§4: empty physics leaves carry 16 bytes of 0xCD fill here in every
    /// retail instance.
    pub fn is_cd_fill(&self) -> bool {
        self.center
            .iter()
            .chain([&self.radius])
            .all(|f| f.to_bits() == 0xCDCD_CDCD)
    }
}

/// §3.4: one CSWVertex. Per-vertex size on disk is `16 + 8 x uvs.len()`; UV
/// storage is jagged — there is no per-record UV-set count.
#[derive(Debug, Clone, PartialEq)]
pub struct Vertex {
    /// Equals the vertex's position index in every retail record; the client
    /// indexes by position and ignores this (§3.4).
    pub vert_id: i16,
    pub origin: [f32; 3],
    pub normal: [f32; 3],
    /// 0-57 (u, v) pairs; polygons pick per corner via u8 index (§3.5).
    pub uvs: Vec<[f32; 2]>,
}

/// §3.5: one CPolygon, identical layout in both sections. The plane is not
/// stored — the client recomputes it from the vertices at load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Polygon {
    /// Equals the polygon's position index in its section in every retail
    /// record (§3.5).
    pub poly_id: i16,
    /// Bit 2 (0x4): no pos-UV list; bit 3 (0x8): no neg-UV list. Retail values
    /// {0, 1, 4}; bit 0's meaning is unknown (§3.5/§5).
    pub stippling: u8,
    /// 0 = single-sided; 1 = double-sided sharing the pos surface + UVs;
    /// 2 = double-sided with its own neg surface + UV list (§3.5).
    pub sides_type: u32,
    /// Index into the record's surface list. Physics polygons use the 0xFFFF
    /// sentinel; 0xFFFF also sits in the unused neg slot of one-sided drawing
    /// polygons (§3.5/§4).
    pub pos_surface: u16,
    pub neg_surface: u16,
    /// Position indices into the vertex array, winding order as stored (§3.5).
    pub vertex_ids: Vec<u16>,
    /// Per corner, an index into that corner vertex's UV list. `None` iff
    /// stippling bit 2 is set (§3.5).
    pub pos_uv_indices: Option<Vec<u8>>,
    /// `None` unless `sides_type == 2` and stippling bit 3 is clear (§3.5).
    pub neg_uv_indices: Option<Vec<u8>>,
}

/// Which per-tree-type BSP layout applies (§3.6).
///
/// `Physics` and `Drawing` are the two a GfxObj record carries. `Cell` is the
/// third member of the same `BSPTreeType` enum, used only by the EnvCell
/// geometry (`world/envcell.md` §3.10, `crate::envcell`): it reads a plane and
/// its children and **no tail at all** — no sphere, no polygon list. The same
/// node bytes decode differently under each kind, so a reader must thread it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKind {
    Physics,
    Drawing,
    Cell,
}

/// §3.6: one BSP node. The tree is one recursive node stream with no node
/// count; the shape emerges from per-node tags.
#[derive(Debug, Clone, PartialEq)]
pub enum BspNode {
    Interior(BspInterior),
    Leaf(BspLeaf),
    Portal(BspPortal),
}

impl BspNode {
    /// §3.6: the tree's bounding sphere is simply the root node's sphere field
    /// (`BSPTREE::GetSphere`). `None` when the root kind stores no sphere on
    /// disk (a drawing-tree leaf, or a physics-tree PORT).
    pub fn sphere(&self) -> Option<&Sphere> {
        match self {
            BspNode::Interior(n) => n.sphere.as_ref(),
            BspNode::Leaf(l) => l.physics.as_ref().map(|p| &p.sphere),
            BspNode::Portal(p) => p.drawing.as_ref().map(|d| &d.sphere),
        }
    }
}

/// §3.6: an interior node — any tag other than PORT / LEAF. The tag selects
/// the child set; the client accepts *any* unknown tag as a childless node,
/// and so does this parser (retail uses exactly eight spellings).
#[derive(Debug, Clone, PartialEq)]
pub struct BspInterior {
    /// The tag in memory order (e.g. `*b"BPIN"`); disk stores it reversed.
    pub tag: [u8; 4],
    /// 0xCD fill on childless nodes (BPOL / BpIn) in every retail instance.
    pub plane: Plane,
    /// BPIN/BPnN: both; BPIn/BPnn: pos only; BpIN/BpnN: neg only (§3.6).
    pub pos: Option<Box<BspNode>>,
    pub neg: Option<Box<BspNode>>,
    /// `None` **only** under [`TreeKind::Cell`], whose interior nodes carry no
    /// tail at all (`world/envcell.md` §3.10). Always `Some` in a GfxObj.
    pub sphere: Option<Sphere>,
    /// Indices into the section's polygon list; `Some` iff drawing tree.
    pub poly_indices: Option<Vec<u16>>,
}

/// §3.6: a LEAF node. Drawing-tree leaves are just the tag + index (8 bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct BspLeaf {
    /// Stored but unconsumed by the client's load path (§5).
    pub leaf_index: u32,
    /// `Some` iff physics tree.
    pub physics: Option<LeafPhysics>,
}

/// §3.6: the physics-tree leaf payload.
#[derive(Debug, Clone, PartialEq)]
pub struct LeafPhysics {
    /// Retail {0, 1}; always 0 on empty leaves.
    pub solid: u32,
    /// 0xCD fill when `poly_indices` is empty, in every retail instance.
    pub sphere: Sphere,
    pub poly_indices: Vec<u16>,
}

/// §3.6: a PORT node. Retail data has them only in drawing trees; a
/// physics-tree PORT would read plane + children only (unobserved, DERIVED).
#[derive(Debug, Clone, PartialEq)]
pub struct BspPortal {
    pub plane: Plane,
    pub pos: Box<BspNode>,
    pub neg: Box<BspNode>,
    /// `Some` iff drawing tree.
    pub drawing: Option<PortalDrawing>,
}

/// §3.6: the drawing-tree PORT tail.
#[derive(Debug, Clone, PartialEq)]
pub struct PortalDrawing {
    pub sphere: Sphere,
    pub poly_indices: Vec<u16>,
    /// (polygon index, portal_index) pairs; `portal_index`'s referent lives in
    /// the cell/BSP domain, out of scope here (§3.6/§5).
    pub portal_polys: Vec<(u16, u16)>,
}

/// §3.2: one polygon section — collision or render — and its BSP tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub polygons: Vec<Polygon>,
    pub bsp: BspNode,
}

/// §3.2: the whole record.
#[derive(Debug, Clone, PartialEq)]
pub struct GfxObj {
    /// Leading u32; equals the record's DataId in every retail record (§3.1).
    pub id: DataId,
    /// Raw flags word; layout keys off `FLAG_PHYSICS` / `FLAG_DRAWING` /
    /// `FLAG_DEGRADE`. Retail values are {2, 3, 0xA, 0xB} only (§3.2).
    pub flags: u32,
    /// Surface DIDs the mesh paints with; polygons index this list (§3.2).
    pub surfaces: Vec<DataId>,
    /// The vertex array (§3.4). `vertex_type` is validated to be 1
    /// (CSWVertexType) and not stored — it is the only type carrying data.
    pub vertices: Vec<Vertex>,
    /// `Some` iff flags bit 0 (§3.2 items 6-7).
    pub physics: Option<Section>,
    /// Always present, between the two sections (§3.2 item 8).
    pub sort_center: [f32; 3],
    /// `Some` iff flags bit 1 — set on every retail record, but the format
    /// allows physics-only meshes (§3.2/§4).
    pub drawing: Option<Section>,
    /// `Some` iff flags bit 3: a GfxObjDegradeInfo DID (§3.2 item 11).
    pub degrade: Option<DataId>,
}

impl GfxObj {
    /// The record's derived **vertex-array bound box** — `CGfxObj::init_end`'s
    /// `gfx_bound_box`, rebuilt at load and never stored on disk (§3.2).
    ///
    /// Two things about it that a reader gets wrong by reusing the render mesh:
    ///
    /// * it is over **every vertex in the array**, including any that only a
    ///   *physics* polygon indexes and any that nothing indexes at all — §4's
    ///   "the render mesh uses the drawing polygons only" does **not** transfer.
    ///   On 279 of the 15,318 retail records the two genuinely differ;
    /// * it is seeded from `vertex[0]`, **not** from ±`FLT_MAX`, so an empty
    ///   array yields the ZERO box rather than an inverted one.
    ///
    /// Its one consumer is the examine avatar's camera (`world/objects.md`
    /// §3.9); nothing else in retail asks a mesh how big it is this way.
    pub fn bound_box(&self) -> ([f32; 3], [f32; 3]) {
        let Some(first) = self.vertices.first() else {
            return ([0.0; 3], [0.0; 3]);
        };
        let (mut lo, mut hi) = (first.origin, first.origin);
        for v in &self.vertices[1..] {
            for a in 0..3 {
                lo[a] = lo[a].min(v.origin[a]);
                hi[a] = hi[a].max(v.origin[a]);
            }
        }
        (lo, hi)
    }

    /// Parse one stored record (the container's bytes for it, §3.1). The
    /// record must be consumed exactly: short reads and surplus bytes are
    /// errors (§3.2/§6).
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let flags = c.u32()?;

        let num_surfaces = c.packed_u32()? as usize;
        let mut surfaces = Vec::with_capacity(num_surfaces.min(c.left() / 4));
        for _ in 0..num_surfaces {
            surfaces.push(DataId::new(c.u32()?));
        }

        let vertices = parse_vertex_array(&mut c)?;

        let physics = if flags & FLAG_PHYSICS != 0 {
            Some(parse_section(&mut c, TreeKind::Physics)?)
        } else {
            None
        };
        let sort_center = c.vec3()?;
        let drawing = if flags & FLAG_DRAWING != 0 {
            Some(parse_section(&mut c, TreeKind::Drawing)?)
        } else {
            None
        };
        let degrade = if flags & FLAG_DEGRADE != 0 {
            Some(DataId::new(c.u32()?))
        } else {
            None
        };

        if c.off != b.len() {
            return Err(GfxError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id,
            flags,
            surfaces,
            vertices,
            physics,
            sort_center,
            drawing,
            degrade,
        })
    }
}

/// §3.4 (`envcell.md` §3.8): the `CVertexArray` header — the `vertex_type`
/// gate, the count, then jagged `CSWVertex` records. Shared with the EnvCell
/// geometry, which carries the identical array (`crate::envcell`).
pub(crate) fn parse_vertex_array(c: &mut Cur) -> Result<Vec<Vertex>> {
    let vertex_type = c.u32()?;
    if vertex_type != 1 {
        return Err(GfxError::UnsupportedVertexType(vertex_type));
    }
    let num_vertices = c.u32()? as usize;
    let mut vertices = Vec::with_capacity(num_vertices.min(c.left() / 16));
    for _ in 0..num_vertices {
        let vert_id = c.i16()?;
        let num_uvs = c.u16()? as usize;
        let origin = c.vec3()?;
        let normal = c.vec3()?;
        let mut uvs = Vec::with_capacity(num_uvs.min(c.left() / 8));
        for _ in 0..num_uvs {
            uvs.push([c.f32()?, c.f32()?]);
        }
        vertices.push(Vertex {
            vert_id,
            origin,
            normal,
            uvs,
        });
    }
    Ok(vertices)
}

/// §3.2 items 6-7 / 9-10: packed count, polygons, then the BSP node stream.
fn parse_section(c: &mut Cur, kind: TreeKind) -> Result<Section> {
    let n = c.packed_u32()? as usize;
    let mut polygons = Vec::with_capacity(n.min(c.left() / 12));
    for _ in 0..n {
        polygons.push(parse_polygon(c)?);
    }
    let bsp = parse_node(c, kind, 0)?;
    Ok(Section { polygons, bsp })
}

/// §3.5: `12 + 2n` fixed bytes plus 0-2 UV-index lists of n bytes each, keyed
/// off flag/type bits — never off size arithmetic (§4).
pub(crate) fn parse_polygon(c: &mut Cur) -> Result<Polygon> {
    let poly_id = c.i16()?;
    let num_pts = c.u8()? as usize;
    let stippling = c.u8()?;
    let sides_type = c.u32()?;
    let pos_surface = c.u16()?;
    let neg_surface = c.u16()?;
    let mut vertex_ids = Vec::with_capacity(num_pts);
    for _ in 0..num_pts {
        vertex_ids.push(c.u16()?);
    }
    let pos_uv_indices = if stippling & 0x4 == 0 {
        Some(c.take(num_pts)?.to_vec())
    } else {
        None
    };
    let neg_uv_indices = if sides_type == 2 && stippling & 0x8 == 0 {
        Some(c.take(num_pts)?.to_vec())
    } else {
        None
    };
    Ok(Polygon {
        poly_id,
        stippling,
        sides_type,
        pos_surface,
        neg_surface,
        vertex_ids,
        pos_uv_indices,
        neg_uv_indices,
    })
}

/// §3.6: tag dispatch (`BSPNODE::UnPackChild`): PORT → portal node, LEAF →
/// leaf, anything else → interior node whose tag selects its child set.
pub(crate) fn parse_node(c: &mut Cur, kind: TreeKind, depth: usize) -> Result<BspNode> {
    if depth >= MAX_BSP_DEPTH {
        return Err(GfxError::BspTooDeep { max: MAX_BSP_DEPTH });
    }
    // The u32 tag is stored reversed on disk: reading it little-endian yields
    // the memory value, whose big-endian bytes are the conventional spelling.
    let tag = c.u32()?.to_be_bytes();
    match &tag {
        b"PORT" => {
            let plane = c.plane()?;
            let pos = Box::new(parse_node(c, kind, depth + 1)?);
            let neg = Box::new(parse_node(c, kind, depth + 1)?);
            let drawing = if kind == TreeKind::Drawing {
                let sphere = c.sphere()?;
                let num_polys = c.u32()? as usize;
                let num_portals = c.u32()? as usize;
                let poly_indices = c.u16_list(num_polys)?;
                let mut portal_polys = Vec::with_capacity(num_portals.min(c.left() / 4));
                for _ in 0..num_portals {
                    portal_polys.push((c.u16()?, c.u16()?));
                }
                Some(PortalDrawing {
                    sphere,
                    poly_indices,
                    portal_polys,
                })
            } else {
                None
            };
            Ok(BspNode::Portal(BspPortal {
                plane,
                pos,
                neg,
                drawing,
            }))
        }
        b"LEAF" => {
            let leaf_index = c.u32()?;
            let physics = if kind == TreeKind::Physics {
                let solid = c.u32()?;
                let sphere = c.sphere()?;
                let n = c.u32()? as usize;
                let poly_indices = c.u16_list(n)?;
                Some(LeafPhysics {
                    solid,
                    sphere,
                    poly_indices,
                })
            } else {
                None
            };
            Ok(BspNode::Leaf(BspLeaf {
                leaf_index,
                physics,
            }))
        }
        _ => {
            let plane = c.plane()?;
            let (has_pos, has_neg) = match &tag {
                b"BPIN" | b"BPnN" => (true, true),
                b"BPIn" | b"BPnn" => (true, false),
                b"BpIN" | b"BpnN" => (false, true),
                // BPOL, BpIn, and any unknown tag: childless (§3.6).
                _ => (false, false),
            };
            let pos = if has_pos {
                Some(Box::new(parse_node(c, kind, depth + 1)?))
            } else {
                None
            };
            let neg = if has_neg {
                Some(Box::new(parse_node(c, kind, depth + 1)?))
            } else {
                None
            };
            // §3.10 of envcell.md: the per-tree-type tail. DRAWING gets sphere
            // + polygon list, PHYSICS the sphere alone, CELL nothing.
            let sphere = if kind == TreeKind::Cell {
                None
            } else {
                Some(c.sphere()?)
            };
            let poly_indices = if kind == TreeKind::Drawing {
                let n = c.u32()? as usize;
                Some(c.u16_list(n)?)
            } else {
                None
            };
            Ok(BspNode::Interior(BspInterior {
                tag,
                plane,
                pos,
                neg,
                sphere,
                poly_indices,
            }))
        }
    }
}

/// GfxObj-specific reads on the shared crate cursor. `packed_u32` is
/// deliberately private to this module: SetupModel has no packed counts and
/// must not reuse it (`setup.md` §4).
impl Cur<'_> {
    pub(crate) fn plane(&mut self) -> Result<Plane> {
        Ok(Plane {
            normal: self.vec3()?,
            d: self.f32()?,
        })
    }

    pub(crate) fn sphere(&mut self) -> Result<Sphere> {
        Ok(Sphere {
            center: self.vec3()?,
            radius: self.f32()?,
        })
    }

    pub(crate) fn u16_list(&mut self, n: usize) -> Result<Vec<u16>> {
        let mut out = Vec::with_capacity(n.min(self.left() / 2));
        for _ in 0..n {
            out.push(self.u16()?);
        }
        Ok(out)
    }

    /// §3.3 packed u32 (`SB_As32Bit_Compressed`), byte-first then LE u16 tail:
    /// b0 < 0x80 → 1 byte; bit 6 clear → 2 bytes; bit 6 set → 4 bytes.
    fn packed_u32(&mut self) -> Result<u32> {
        let b0 = self.u8()?;
        if b0 < 0x80 {
            return Ok(u32::from(b0));
        }
        let b1 = self.u8()?;
        if b0 & 0x40 == 0 {
            return Ok((u32::from(b0 & 0x7F) << 8) | u32::from(b1));
        }
        let lo = self.u16()?;
        Ok((((u32::from(b0 & 0x3F) << 8) | u32::from(b1)) << 16) | u32::from(lo))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- builders: synthetic records assembled purely from the spec's layout
    // claims (§3.2-§3.6). Nothing here comes from retail data.

    const CD16: [u8; 16] = [0xCD; 16];

    fn tag(t: &[u8; 4]) -> Vec<u8> {
        // Memory-order spelling, stored reversed on disk (§3.6).
        u32::from_be_bytes(*t).to_le_bytes().to_vec()
    }

    fn f32s(vals: &[f32]) -> Vec<u8> {
        vals.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn sphere_bytes(cx: f32, cy: f32, cz: f32, r: f32) -> Vec<u8> {
        f32s(&[cx, cy, cz, r])
    }

    fn vertex_bytes(id: i16, uvs: &[[f32; 2]]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&(uvs.len() as u16).to_le_bytes());
        b.extend(f32s(&[0.0, 1.0, 2.0])); // origin
        b.extend(f32s(&[0.0, 0.0, 1.0])); // normal
        for uv in uvs {
            b.extend(f32s(uv));
        }
        b
    }

    fn poly_bytes(
        id: i16,
        stippling: u8,
        sides_type: u32,
        surfaces: (u16, u16),
        verts: &[u16],
        pos_uv: Option<&[u8]>,
        neg_uv: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&id.to_le_bytes());
        b.push(verts.len() as u8);
        b.push(stippling);
        b.extend_from_slice(&sides_type.to_le_bytes());
        b.extend_from_slice(&surfaces.0.to_le_bytes());
        b.extend_from_slice(&surfaces.1.to_le_bytes());
        for v in verts {
            b.extend_from_slice(&v.to_le_bytes());
        }
        if let Some(l) = pos_uv {
            b.extend_from_slice(l);
        }
        if let Some(l) = neg_uv {
            b.extend_from_slice(l);
        }
        b
    }

    /// The §7 hand-walk shape: flags 2, 1 surface, 3 vertices with 0 UVs, one
    /// three-point polygon, a BPOL-root drawing BSP with a 0xCD plane, a real
    /// sphere, and 1 poly index — 178 bytes exactly.
    fn section7_record() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0x0100_0F19u32.to_le_bytes()); // own DID
        b.extend_from_slice(&2u32.to_le_bytes()); // flags: drawing only
        b.push(1); // packed num_surfaces (1-byte form)
        b.extend_from_slice(&0x0800_0123u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes()); // vertex_type = CSWVertexType
        b.extend_from_slice(&3u32.to_le_bytes()); // num_vertices
        for i in 0..3 {
            b.extend(vertex_bytes(i, &[]));
        }
        b.extend(f32s(&[0.5, -0.5, 0.25])); // sort_center
        b.push(1); // packed drawing poly count
        b.extend(poly_bytes(0, 4, 0, (0, 0xFFFF), &[0, 1, 2], None, None));
        b.extend(tag(b"BPOL"));
        b.extend_from_slice(&CD16); // 0xCD-fill plane (§3.6)
        b.extend(sphere_bytes(0.0, 0.0, 0.0, 1.5));
        b.extend_from_slice(&1u32.to_le_bytes()); // num_polys
        b.extend_from_slice(&0u16.to_le_bytes()); // poly index
        b
    }

    #[test]
    fn section7_shape_is_178_bytes_and_parses() {
        let b = section7_record();
        assert_eq!(b.len(), 178); // §7: the hand-walked record is 178 bytes
        let g = GfxObj::parse(&b).unwrap();
        assert_eq!(g.id, DataId::new(0x0100_0F19));
        assert_eq!(g.flags, 2);
        assert_eq!(g.surfaces, vec![DataId::new(0x0800_0123)]);
        assert_eq!(g.vertices.len(), 3);
        assert_eq!(g.vertices[1].vert_id, 1);
        assert_eq!(g.vertices[1].origin, [0.0, 1.0, 2.0]);
        assert!(g.vertices[1].uvs.is_empty());
        assert_eq!(g.sort_center, [0.5, -0.5, 0.25]);
        assert!(g.physics.is_none());
        assert!(g.degrade.is_none());

        let d = g.drawing.as_ref().unwrap();
        assert_eq!(d.polygons.len(), 1);
        let p = &d.polygons[0];
        assert_eq!((p.poly_id, p.stippling, p.sides_type), (0, 4, 0));
        assert_eq!((p.pos_surface, p.neg_surface), (0, 0xFFFF));
        assert_eq!(p.vertex_ids, vec![0, 1, 2]);
        assert_eq!(p.pos_uv_indices, None); // stippling bit 2 set
        assert_eq!(p.neg_uv_indices, None);

        let BspNode::Interior(root) = &d.bsp else {
            panic!("BPOL parses as an interior node");
        };
        assert_eq!(&root.tag, b"BPOL");
        assert!(root.plane.is_cd_fill());
        assert!(root.pos.is_none() && root.neg.is_none());
        // A GfxObj tree is never TreeKind::Cell, so its interior nodes always
        // carry the sphere (§3.6).
        let root_sphere = root.sphere.expect("a drawing-tree interior node");
        assert!(!root_sphere.is_cd_fill());
        assert_eq!(root_sphere.radius, 1.5);
        assert_eq!(root.poly_indices, Some(vec![0]));
        assert_eq!(d.bsp.sphere().unwrap().radius, 1.5);
    }

    #[test]
    fn record_is_consumed_exactly() {
        let mut b = section7_record();
        b.push(0xCD); // trailing garbage must be rejected, not ignored (§6)
        assert_eq!(
            GfxObj::parse(&b),
            Err(GfxError::Surplus {
                consumed: 178,
                have: 179
            })
        );
        let b = section7_record();
        assert!(matches!(
            GfxObj::parse(&b[..b.len() - 1]),
            Err(GfxError::Truncated { .. })
        ));
        assert!(matches!(
            GfxObj::parse(&b[..30]), // mid-vertex
            Err(GfxError::Truncated { .. })
        ));
    }

    /// §3.2's derived vertex-array bound box, and the two things about it a
    /// reader gets wrong by reusing the render mesh (`world/objects.md` §3.9).
    #[test]
    fn the_bound_box_is_over_every_vertex_and_an_empty_array_is_the_zero_box() {
        let v = |x: f32, y: f32, z: f32| Vertex {
            vert_id: 0,
            origin: [x, y, z],
            normal: [0.0, 0.0, 1.0],
            uvs: Vec::new(),
        };
        let mut g = GfxObj {
            id: DataId::new(0x0100_0001),
            flags: 2,
            surfaces: Vec::new(),
            vertices: Vec::new(),
            physics: None,
            sort_center: [0.0; 3],
            drawing: None,
            degrade: None,
        };
        // Seeded from vertex[0], NOT ±FLT_MAX — so an empty array is the ZERO
        // box rather than an inverted one.
        assert_eq!(g.bound_box(), ([0.0; 3], [0.0; 3]));
        // …and the box spans EVERY vertex, including one that no polygon of
        // either section indexes. That third vertex is the whole point: it is
        // what makes this box differ from the drawn mesh's on 279 records.
        g.vertices = vec![v(1.0, 1.0, 1.0), v(-1.0, 0.0, 2.0), v(0.0, 9.0, -5.0)];
        assert_eq!(g.bound_box(), ([-1.0, 0.0, -5.0], [1.0, 9.0, 2.0]));
    }

    #[test]
    fn vertex_type_other_than_cswvertex_is_rejected() {
        let mut b = section7_record();
        b[13] = 0; // vertex_type sits right after the 13-byte prefix
        assert_eq!(GfxObj::parse(&b), Err(GfxError::UnsupportedVertexType(0)));
    }

    #[test]
    fn packed_u32_forms_decode_per_the_pack_thresholds() {
        // §3.3: 1-byte below 0x80, 2-byte below 0x4000 (big-endian-ish pair),
        // else 4-byte with a trailing LE u16.
        let mut c = Cur { b: &[0x7F], off: 0 };
        assert_eq!(c.packed_u32().unwrap(), 0x7F);
        let mut c = Cur {
            b: &[0x80, 0x01],
            off: 0,
        };
        assert_eq!(c.packed_u32().unwrap(), 0x01);
        let mut c = Cur {
            b: &[0xBF, 0xFF],
            off: 0,
        };
        assert_eq!(c.packed_u32().unwrap(), 0x3FFF);
        // 4-byte form: value 0x12345678 packs as b0 = 0xC0|0x12, b1 = 0x34,
        // then 0x5678 little-endian.
        let mut c = Cur {
            b: &[0xD2, 0x34, 0x78, 0x56],
            off: 0,
        };
        assert_eq!(c.packed_u32().unwrap(), 0x1234_5678);
        // Truncated multi-byte forms fail cleanly.
        let mut c = Cur { b: &[0x80], off: 0 };
        assert!(matches!(c.packed_u32(), Err(GfxError::Truncated { .. })));
        let mut c = Cur {
            b: &[0xC0, 0x00, 0x01],
            off: 0,
        };
        assert!(matches!(c.packed_u32(), Err(GfxError::Truncated { .. })));
    }

    /// Full-featured record: flags 0xB — physics section (leaf-only BSP),
    /// sort_center between the sections, drawing section, degrade DID.
    fn full_record() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&0x0100_0001u32.to_le_bytes());
        b.extend_from_slice(&0xBu32.to_le_bytes());
        b.push(2); // 2 surfaces
        b.extend_from_slice(&0x0800_0001u32.to_le_bytes());
        b.extend_from_slice(&0x0800_0002u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend(vertex_bytes(0, &[[0.0, 0.0]]));
        b.extend(vertex_bytes(1, &[[0.5, 0.5], [1.0, 1.0]]));
        b.extend(vertex_bytes(2, &[[1.0, 0.0]]));
        // Physics section: 1 polygon (0xFFFF sentinel surfaces, no UV lists),
        // LEAF root with solid + sphere + 1 poly index.
        b.push(1);
        b.extend(poly_bytes(
            0,
            4,
            0,
            (0xFFFF, 0xFFFF),
            &[0, 1, 2],
            None,
            None,
        ));
        b.extend(tag(b"LEAF"));
        b.extend_from_slice(&7u32.to_le_bytes()); // leaf_index
        b.extend_from_slice(&1u32.to_le_bytes()); // solid
        b.extend(sphere_bytes(0.0, 0.0, 0.0, 2.0));
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend(f32s(&[9.0, 8.0, 7.0])); // sort_center
                                          // Drawing section: 1 double-sided polygon with both UV lists, BPIn-root
                                          // (pos child only) over a LEAF.
        b.push(1);
        b.extend(poly_bytes(
            0,
            0,
            2,
            (0, 1),
            &[0, 1, 2],
            Some(&[0, 1, 0]),
            Some(&[0, 0, 0]),
        ));
        b.extend(tag(b"BPIn"));
        b.extend(f32s(&[0.0, 0.0, 1.0, 0.25])); // real splitting plane
        b.extend(tag(b"LEAF"));
        b.extend_from_slice(&0u32.to_le_bytes()); // drawing leaf: 8 bytes total
        b.extend(sphere_bytes(0.0, 0.0, 0.0, 3.0));
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u16.to_le_bytes());
        b.extend_from_slice(&0x1100_0042u32.to_le_bytes()); // degrade DID
        b
    }

    #[test]
    fn full_record_orders_sections_around_sort_center() {
        let g = GfxObj::parse(&full_record()).unwrap();
        assert_eq!(g.flags, 0xB);
        assert_eq!(g.surfaces.len(), 2);
        assert_eq!(g.sort_center, [9.0, 8.0, 7.0]);
        assert_eq!(g.degrade, Some(DataId::new(0x1100_0042)));

        let ph = g.physics.as_ref().unwrap();
        assert_eq!(ph.polygons[0].pos_surface, 0xFFFF);
        let BspNode::Leaf(leaf) = &ph.bsp else {
            panic!("physics root is a leaf");
        };
        assert_eq!(leaf.leaf_index, 7);
        let lp = leaf.physics.as_ref().unwrap();
        assert_eq!(lp.solid, 1);
        assert_eq!(lp.poly_indices, vec![0]);
        assert_eq!(ph.bsp.sphere().unwrap().radius, 2.0);

        let d = g.drawing.as_ref().unwrap();
        let p = &d.polygons[0];
        assert_eq!(p.pos_uv_indices, Some(vec![0, 1, 0]));
        assert_eq!(p.neg_uv_indices, Some(vec![0, 0, 0]));
        let BspNode::Interior(root) = &d.bsp else {
            panic!("BPIn root");
        };
        assert_eq!(&root.tag, b"BPIn");
        assert!(!root.plane.is_cd_fill());
        assert!(root.pos.is_some() && root.neg.is_none());
        // The drawing-tree leaf child carries no physics payload (§3.6).
        let BspNode::Leaf(child) = root.pos.as_deref().unwrap() else {
            panic!("leaf child");
        };
        assert!(child.physics.is_none());
    }

    #[test]
    fn uv_list_presence_keys_off_stippling_and_sides_type() {
        // stippling bit 3 set with sides_type 2: pos list only.
        let b = poly_bytes(0, 8, 2, (0, 1), &[0, 1, 2], Some(&[0, 0, 0]), None);
        let mut c = Cur { b: &b, off: 0 };
        let p = parse_polygon(&mut c).unwrap();
        assert_eq!(c.off, b.len());
        assert!(p.pos_uv_indices.is_some() && p.neg_uv_indices.is_none());
        // sides_type 1 (shared neg side): no neg list even with bit 3 clear.
        let b = poly_bytes(0, 0, 1, (0, 0), &[0, 1, 2], Some(&[0, 0, 0]), None);
        let mut c = Cur { b: &b, off: 0 };
        let p = parse_polygon(&mut c).unwrap();
        assert_eq!(c.off, b.len());
        assert!(p.pos_uv_indices.is_some() && p.neg_uv_indices.is_none());
    }

    #[test]
    fn unknown_bsp_tag_is_a_childless_node() {
        // §3.6: the client accepts *any* non-PORT/LEAF tag; unknown spellings
        // read as childless nodes. Physics tree: plane + sphere, no tail.
        let mut b = tag(b"XYZW");
        b.extend_from_slice(&CD16);
        b.extend(sphere_bytes(0.0, 0.0, 0.0, 1.0));
        let mut c = Cur { b: &b, off: 0 };
        let node = parse_node(&mut c, TreeKind::Physics, 0).unwrap();
        assert_eq!(c.off, b.len());
        let BspNode::Interior(n) = node else {
            panic!("interior");
        };
        assert_eq!(&n.tag, b"XYZW");
        assert!(n.pos.is_none() && n.neg.is_none());
        assert!(n.poly_indices.is_none()); // physics: no poly list tail
    }

    #[test]
    fn portal_node_tail_is_drawing_only() {
        // Drawing PORT: plane, two leaf children, sphere, polys, portal pairs.
        let mut b = tag(b"PORT");
        b.extend(f32s(&[1.0, 0.0, 0.0, 0.0]));
        b.extend(tag(b"LEAF"));
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend(tag(b"LEAF"));
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend(sphere_bytes(0.0, 0.0, 0.0, 4.0));
        b.extend_from_slice(&2u32.to_le_bytes()); // num_polys
        b.extend_from_slice(&1u32.to_le_bytes()); // num_portals
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&5u16.to_le_bytes()); // pair: poly index
        b.extend_from_slice(&45u16.to_le_bytes()); // pair: portal_index
        let mut c = Cur { b: &b, off: 0 };
        let BspNode::Portal(p) = parse_node(&mut c, TreeKind::Drawing, 0).unwrap() else {
            panic!("portal");
        };
        assert_eq!(c.off, b.len());
        let d = p.drawing.unwrap();
        assert_eq!(d.poly_indices, vec![3, 4]);
        assert_eq!(d.portal_polys, vec![(5, 45)]);

        // Physics PORT (unobserved in retail, DERIVED layout): plane + children
        // only — the same bytes minus the tail parse exactly.
        let mut b = tag(b"PORT");
        b.extend(f32s(&[1.0, 0.0, 0.0, 0.0]));
        b.extend(tag(b"LEAF"));
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // solid
        b.extend_from_slice(&CD16); // empty leaf: 0xCD sphere
        b.extend_from_slice(&0u32.to_le_bytes()); // num_polys 0
        b.extend(tag(b"LEAF"));
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&CD16);
        b.extend_from_slice(&0u32.to_le_bytes());
        let mut c = Cur { b: &b, off: 0 };
        let BspNode::Portal(p) = parse_node(&mut c, TreeKind::Physics, 0).unwrap() else {
            panic!("portal");
        };
        assert_eq!(c.off, b.len());
        assert!(p.drawing.is_none());
        let BspNode::Leaf(l) = p.pos.as_ref() else {
            panic!("leaf");
        };
        let lp = l.physics.as_ref().unwrap();
        assert!(lp.sphere.is_cd_fill());
        assert!(lp.poly_indices.is_empty());
    }

    #[test]
    fn cd_fill_detection_is_exact_bits() {
        let mut c = Cur { b: &CD16, off: 0 };
        assert!(c.sphere().unwrap().is_cd_fill());
        let real = f32s(&[0.0, 0.0, 0.0, 1.0]);
        let mut c = Cur { b: &real, off: 0 };
        assert!(!c.sphere().unwrap().is_cd_fill());
        // -4.3e8 is *near* the 0xCD float but not bit-identical: not CD fill.
        let near = f32s(&[-4.3e8, -4.3e8, -4.3e8, -4.3e8]);
        let mut c = Cur { b: &near, off: 0 };
        assert!(!c.sphere().unwrap().is_cd_fill());
    }

    #[test]
    fn bsp_recursion_is_depth_guarded() {
        // A degenerate BPIn chain far past any retail tree must error out, not
        // overflow the stack.
        let mut b = Vec::new();
        for _ in 0..MAX_BSP_DEPTH + 10 {
            b.extend(tag(b"BPIn"));
            b.extend(f32s(&[0.0, 0.0, 1.0, 0.0]));
        }
        let mut c = Cur { b: &b, off: 0 };
        assert_eq!(
            parse_node(&mut c, TreeKind::Physics, 0),
            Err(GfxError::BspTooDeep { max: MAX_BSP_DEPTH })
        );
    }

    #[test]
    fn counts_larger_than_the_record_fail_fast() {
        // A malicious vertex count must not allocate wildly; it dies on the
        // first short read.
        let mut b = Vec::new();
        b.extend_from_slice(&0x0100_0001u32.to_le_bytes());
        b.extend_from_slice(&2u32.to_le_bytes());
        b.push(1);
        b.extend_from_slice(&0x0800_0001u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // num_vertices
        assert!(matches!(GfxObj::parse(&b), Err(GfxError::Truncated { .. })));
    }
}

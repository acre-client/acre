//! Indoor cells: the **EnvCell** record and the **Environment** record whose
//! `CCellStruct`s carry the geometry it draws.
//!
//! Implemented from `specs/world/envcell.md` (§ references below). Scope is the
//! two record layouts and nothing else: no drawing (§3.11 is B.1b's), no
//! collision or BSP *walks* (§3.10 gives the bytes and the node algebra; the
//! meaning is B.2's, `physics/bsp.md`), no lighting (B.R4's).
//!
//! Four things about this format that a reader gets wrong by analogy, each one
//! §4's and each one load-bearing here:
//!
//! * **The EnvCell record has no padding anywhere; a `CCellStruct` has two
//!   align-4 pads.** Aligning the one or skipping the other desynchronises
//!   immediately (§4).
//! * **`CCellPortal` is not `CBldPortal`** (`landblock.md` §3.6). Eight bytes,
//!   four fields, no stab list, no odd-count pad — and a third flag bit the
//!   building portal has no equivalent for: `0x4` means the portal opens to
//!   nowhere, and the stored low word is *discarded* (§3.4).
//! * **`get_cellstruct` is an array index; `get_portal` is a search.** The
//!   EnvCell's `cell_struct` field indexes the environment's array
//!   ([`Environment::cellstruct`]), while a portal's `polygon_id` is looked up
//!   by `poly_id` over the portal polygons ([`CellStruct::portal_polygon`]).
//!   On retail data `poly_id == array index` everywhere, so the wrong rule
//!   passes — it is still the wrong rule (§3.4/§3.7/§4).
//! * **The three BSP trees are the same bytes under three different rules.**
//!   `CCellStruct::UnPack` sets the tree type and the polygon array before each
//!   one; the type is threaded as [`TreeKind`], never inferred (§3.10/§4).
//!
//! And one that shapes the struct definitions: **`sides_type == 1` destroys the
//! disk `neg_surface` in the client's own memory** (§3.9/§4), so this reader
//! keeps what the *disk* said. That is what makes the re-encode byte-exact for
//! those polygons, and it means the parsed model is deliberately not a copy of
//! the client's post-`UnPack` state.
//!
//! The geometry primitives are shared with the GfxObj reader — they are the
//! same serialized classes (`CSWVertex`, `CPolygon`, `BSPTREE`/`NODE`/`LEAF`/
//! `PORTAL`), read here through [`crate::gfxobj`]'s types with
//! [`TreeKind::Cell`] added for the cell tree's tail-less nodes.

use crate::cursor::{Cur, Short};
use crate::gfxobj::{self, BspNode, GfxError, Polygon, TreeKind, Vertex};
use crate::setup::Frame;
use ac_types::DataId;

/// §3.3: `flags` bit 1 — the static-object list is present.
pub const FLAG_STATIC_OBJECTS: u32 = 1 << 1;
/// §3.3: `flags` bit 3 — `restriction_obj` is present.
pub const FLAG_RESTRICTION: u32 = 1 << 3;
/// §3.3: bit 0 is stored verbatim (`CObjCell::seen_outside`) and `UnPack`
/// never branches on it.
///
/// **Its consumer is `CellManager::ChangePosition`** — `world/portals.md` §4.2
/// answered `envcell.md` §5's question, twice over, and they are the two most
/// visible things about standing indoors: a cell that can see out keeps the
/// landscape resident (load point re-anchored on the outdoor cell beneath) and
/// is lit by the region's sun and ambient, and a sealed one releases every
/// landblock and is lit by a flat `DUNGEON_LIGHT_MINIMUM` 0.2 / `0xFFFFFFFF`.
pub const FLAG_SEEN_OUTSIDE: u32 = 1 << 0;
/// §3.3: the only bits either retail set ever sets.
pub const FLAGS_DEFINED: u32 = FLAG_SEEN_OUTSIDE | FLAG_STATIC_OBJECTS | FLAG_RESTRICTION;

/// §3.4: portal flag bits. Bit 1 is **inverted** into `portal_side`, exactly as
/// `CBldPortal`'s is.
pub const PORTAL_EXACT_MATCH: u16 = 1 << 0;
pub const PORTAL_SIDE: u16 = 1 << 1;
/// §3.4: the portal opens to nowhere — `other_cell_id` is forced to
/// `0xFFFF_FFFF` and the stored low word is discarded.
pub const PORTAL_NOWHERE: u16 = 1 << 2;
/// §3.4/§6: retail portal flags are a subset of these three bits.
pub const PORTAL_FLAGS_DEFINED: u16 = PORTAL_EXACT_MATCH | PORTAL_SIDE | PORTAL_NOWHERE;

/// §3.2: the fixed part of an EnvCell record after the leading DID — flags 4 +
/// cell_id 4 + three counts (1 + 1 + 2) + environment 2 + cell_struct 2 +
/// Frame 28. `CEnvCell::pack_size`'s `0x2C`.
pub const ENVCELL_FIXED: usize = 0x2C;
/// §3.6: one static-object entry — a u32 DID and a 28-byte Frame.
pub const STATIC_ENTRY: usize = 0x20;
/// §3.1: an EnvCell's within-block selector lies in this range; below it are
/// the 64 runtime outside-cell ids, above it LandBlockInfo and LandBlock.
pub const ENVCELL_SELECTOR: std::ops::RangeInclusive<u16> = 0x0100..=0xFFFD;
/// §3.2 field 7 / §3.7: the DID spaces the record's 16-bit references live in.
pub const SURFACE_DID_BASE: u32 = 0x0800_0000;
pub const ENVIRONMENT_DID_BASE: u32 = 0x0D00_0000;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum EnvError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- records are consumed exactly (§6)")]
    Surplus { consumed: usize, have: usize },
    #[error(
        "flags 0x{0:X} sets a bit outside {{0, 1, 3}} -- no retail record does, and an \
         undefined bit would change the layout if it were ever read (§3.3)"
    )]
    UndefinedFlag(u32),
    #[error(
        "portal flags 0x{0:X} sets a bit above 0x7 -- bits 3-15 are unused and zero in \
         retail (§3.4)"
    )]
    UndefinedPortalFlag(u16),
    #[error("align-4 pad at offset {off} is 0x{byte:02X}, retail pads are zero (§3.7/§4)")]
    NonZeroPad { off: usize, byte: u8 },
    #[error("has_drawing_bsp is {0}, retail stores only 0 or 1 (§3.7)")]
    BadDrawingBspFlag(u32),
    #[error("geometry: {0}")]
    Geom(#[from] GfxError),
}

type Result<T> = std::result::Result<T, EnvError>;

impl From<Short> for EnvError {
    fn from(s: Short) -> Self {
        EnvError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.4: one `CCellPortal` — 8 bytes, the hole between two cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellPortal {
    /// Raw flags word; see [`Self::exact_match`], [`Self::portal_side`] and
    /// [`Self::opens_to_nowhere`].
    pub flags: u16,
    /// The polygon **id** of the hole, resolved through
    /// [`CellStruct::portal_polygon`] — a search by `poly_id`, not an index
    /// (§3.4).
    pub polygon_id: u16,
    /// The stored low word of the neighbouring cell. **Meaningless when
    /// [`Self::opens_to_nowhere`]** — the client discards it — but kept here
    /// because the re-encode has to put it back (§3.4).
    pub other_cell_low: u16,
    /// Index of the matching portal in the other cell.
    pub other_portal_id: i16,
}

impl CellPortal {
    /// §3.4: flag bit 0.
    pub fn exact_match(&self) -> bool {
        self.flags & PORTAL_EXACT_MATCH != 0
    }

    /// §3.4: bit 1 **inverted** — `((~flags) >> 1) & 1`.
    pub fn portal_side(&self) -> bool {
        (!self.flags) & PORTAL_SIDE != 0
    }

    /// §3.4: bit 2 — the portal opens to nowhere.
    pub fn opens_to_nowhere(&self) -> bool {
        self.flags & PORTAL_NOWHERE != 0
    }

    /// §3.4: the neighbouring cell's full DID, `block | low` — or
    /// `0xFFFF_FFFF` when the portal opens to nowhere, which is what the client
    /// stores in `other_cell_id`. `block` is the high word of the cell's own
    /// `cell_id` **field** (§4: trust the field, not the DataId).
    pub fn other_cell_id(&self, block: u32) -> u32 {
        if self.opens_to_nowhere() {
            0xFFFF_FFFF
        } else {
            block | u32::from(self.other_cell_low)
        }
    }
}

/// §3.6: one static object placed in the cell — byte-for-byte the
/// LandBlockInfo static shape. The frame is **cell-local**: it composes with
/// the cell's own [`EnvCell::position`], not with a block origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticObject {
    /// A Setup or a GfxObj — `makeObject` divines which from the DID range,
    /// exactly as outdoors (§3.6).
    pub id: DataId,
    pub frame: Frame,
}

/// §3.2: one EnvCell record.
#[derive(Debug, Clone, PartialEq)]
pub struct EnvCell {
    /// Leading u32; equals the record's DataId on every retail record (§3.2).
    pub id: DataId,
    /// Raw flags word (§3.3).
    pub flags: u32,
    /// Field 3. Equal to the DataId on every retail record — but the client
    /// keeps *this* field's high word as the block word that expands every
    /// 16-bit reference below, so [`Self::block`] reads it and not the DataId
    /// (§4).
    pub cell_id: u32,
    /// **Low words** of Surface DIDs (`0x0800_0000 | v`). The order is
    /// load-bearing: a drawing polygon's `pos_surface` indexes *this* array,
    /// which is how two cells sharing one `CCellStruct` draw the same room with
    /// different textures (§3.2 field 7 / §4).
    pub surfaces: Vec<u16>,
    /// Low word of the Environment DID (`0x0D00_0000 | v`).
    pub environment_id: u16,
    /// An **index** into that environment's cellstruct array (§3.7).
    pub cell_struct: u16,
    /// Field 10 — the cell's placement frame, and the model transform the draw
    /// path pushes (§3.11 step 4). Block-local.
    pub position: Frame,
    pub portals: Vec<CellPortal>,
    /// Field 12, `CObjCell::stab_list` — **low words** of the cell's
    /// potentially-visible set, expanded `block | low` (§3.5).
    pub visible_cells: Vec<u16>,
    /// `Some` iff `flags & 2`. Kept as an `Option` rather than a possibly-empty
    /// `Vec` so the re-encode can reproduce the count word's presence; retail
    /// never stores a present-but-empty list, which is exactly what bit 1
    /// asserts (§3.3).
    pub static_objects: Option<Vec<StaticObject>>,
    /// `Some` iff `flags & 8` — an object-instance IID for the housing-access
    /// check, never 0 when present (§3.2 field 15 / §3.12).
    pub restriction_obj: Option<u32>,
}

impl EnvCell {
    /// §3.4/§3.5: the block word every 16-bit cell reference is expanded with —
    /// the high word of the `cell_id` **field** (§4).
    pub fn block(&self) -> u32 {
        self.cell_id & 0xFFFF_0000
    }

    /// §3.2 field 7: the full Surface DID at `i` in the cell's own array — what
    /// a drawing polygon's `pos_surface` selects.
    pub fn surface_did(&self, i: usize) -> Option<DataId> {
        self.surfaces
            .get(i)
            .map(|&v| DataId::new(SURFACE_DID_BASE | u32::from(v)))
    }

    /// §3.2 field 8: the full Environment DID.
    pub fn environment_did(&self) -> DataId {
        DataId::new(ENVIRONMENT_DID_BASE | u32::from(self.environment_id))
    }

    /// §3.5: the visible-cell DID at `i`, expanded `block | low`.
    pub fn visible_cell_did(&self, i: usize) -> Option<DataId> {
        self.visible_cells
            .get(i)
            .map(|&v| DataId::new(self.block() | u32::from(v)))
    }

    /// §3.2: `CEnvCell::pack_size` as the spec writes it — the arithmetic form
    /// of the field table, **including** the leading DID's 4 bytes.
    ///
    /// Note the two optional terms are keyed off the *values* being non-empty /
    /// non-zero, which is how `pack_size` reads: on retail data that is the
    /// same thing as the flag bits, because bit 1 agrees with "the static list
    /// is non-empty" and bit 3 with "`restriction_obj != 0`" on every record of
    /// both sets (§3.3). [`Self::encode`] writes the field table, so where the
    /// two could disagree the encode — not this — is the oracle.
    pub fn pack_size(&self) -> usize {
        let statics = self.static_objects.as_deref().unwrap_or(&[]);
        4 + ENVCELL_FIXED
            + 2 * self.surfaces.len()
            + 8 * self.portals.len()
            + 2 * self.visible_cells.len()
            + if statics.is_empty() {
                0
            } else {
                4 + STATIC_ENTRY * statics.len()
            }
            + if self.restriction_obj.unwrap_or(0) != 0 {
                4
            } else {
                0
            }
    }

    /// Parse one stored record (the container's bytes for it). No alignment
    /// anywhere, and the record must be consumed **exactly** (§3.2/§4/§6).
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let flags = c.u32()?;
        if flags & !FLAGS_DEFINED != 0 {
            return Err(EnvError::UndefinedFlag(flags));
        }
        let cell_id = c.u32()?;
        let num_surfaces = c.u8()? as usize;
        let num_portals = c.u8()? as usize;
        let num_visible = c.u16()? as usize;
        let surfaces = read_u16s(&mut c, num_surfaces)?;
        let environment_id = c.u16()?;
        let cell_struct = c.u16()?;
        let position = read_frame(&mut c)?;
        let mut portals = Vec::with_capacity(num_portals.min(c.left() / 8));
        for _ in 0..num_portals {
            let flags = c.u16()?;
            if flags & !PORTAL_FLAGS_DEFINED != 0 {
                return Err(EnvError::UndefinedPortalFlag(flags));
            }
            portals.push(CellPortal {
                flags,
                polygon_id: c.u16()?,
                other_cell_low: c.u16()?,
                other_portal_id: c.i16()?,
            });
        }
        let visible_cells = read_u16s(&mut c, num_visible)?;
        let static_objects = if flags & FLAG_STATIC_OBJECTS != 0 {
            let n = c.u32()? as usize;
            let mut v = Vec::with_capacity(n.min(c.left() / STATIC_ENTRY));
            for _ in 0..n {
                v.push(StaticObject {
                    id: DataId::new(c.u32()?),
                    frame: read_frame(&mut c)?,
                });
            }
            Some(v)
        } else {
            None
        };
        let restriction_obj = if flags & FLAG_RESTRICTION != 0 {
            Some(c.u32()?)
        } else {
            None
        };
        if c.off != b.len() {
            return Err(EnvError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id,
            flags,
            cell_id,
            surfaces,
            environment_id,
            cell_struct,
            position,
            portals,
            visible_cells,
            static_objects,
            restriction_obj,
        })
    }

    /// Re-encode from the parsed model alone — the gate's primary oracle
    /// (§6: parse and re-encode every record and compare with the bytes on
    /// disk). Byte-exact on every retail record of both sets.
    ///
    /// The counts and the flag bits are written from the model's own arrays,
    /// not carried, so a writer cannot emit a `flags` that disagrees with the
    /// lists it describes (§3.3: "a writer must derive it rather than carry
    /// it") — except for bit 0, which is data and is passed through.
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(self.pack_size());
        o.extend_from_slice(&self.id.raw().to_le_bytes());
        let mut flags = self.flags & FLAG_SEEN_OUTSIDE;
        if self.static_objects.is_some() {
            flags |= FLAG_STATIC_OBJECTS;
        }
        if self.restriction_obj.is_some() {
            flags |= FLAG_RESTRICTION;
        }
        o.extend_from_slice(&flags.to_le_bytes());
        o.extend_from_slice(&self.cell_id.to_le_bytes());
        o.push(self.surfaces.len() as u8);
        o.push(self.portals.len() as u8);
        o.extend_from_slice(&(self.visible_cells.len() as u16).to_le_bytes());
        for &s in &self.surfaces {
            o.extend_from_slice(&s.to_le_bytes());
        }
        o.extend_from_slice(&self.environment_id.to_le_bytes());
        o.extend_from_slice(&self.cell_struct.to_le_bytes());
        write_frame(&mut o, &self.position);
        for p in &self.portals {
            o.extend_from_slice(&p.flags.to_le_bytes());
            o.extend_from_slice(&p.polygon_id.to_le_bytes());
            o.extend_from_slice(&p.other_cell_low.to_le_bytes());
            o.extend_from_slice(&p.other_portal_id.to_le_bytes());
        }
        for &v in &self.visible_cells {
            o.extend_from_slice(&v.to_le_bytes());
        }
        if let Some(statics) = &self.static_objects {
            o.extend_from_slice(&(statics.len() as u32).to_le_bytes());
            for s in statics {
                o.extend_from_slice(&s.id.raw().to_le_bytes());
                write_frame(&mut o, &s.frame);
            }
        }
        if let Some(r) = self.restriction_obj {
            o.extend_from_slice(&r.to_le_bytes());
        }
        o
    }
}

/// §3.7: one `CCellStruct` — the shape an EnvCell draws. Shared by many cells;
/// 734,976 EnvCells reference 3,168 of these on the 2015 set (§3.12).
#[derive(Debug, Clone, PartialEq)]
pub struct CellStruct {
    /// Equal to its own array index on every retail cellstruct — but it is the
    /// index, not this field, that selects one (§3.7).
    pub cellstruct_id: u32,
    /// The vertex array, shared by both polygon sets (§3.8).
    pub vertices: Vec<Vertex>,
    /// The **drawing** polygon set (§3.9).
    pub polygons: Vec<Polygon>,
    /// Field 7: portal-polygon **ids**, used here as `polygons + id` — an index,
    /// unlike [`Self::portal_polygon`]'s search (§3.7).
    pub portal_polygon_ids: Vec<u16>,
    /// Field 9, read under [`TreeKind::Cell`]: plane + children, no tail.
    pub cell_bsp: BspNode,
    /// The **collision** polygon set — B.2's input, not drawn (§3.7).
    pub physics_polygons: Vec<Polygon>,
    /// Field 11, read under [`TreeKind::Physics`].
    pub physics_bsp: BspNode,
    /// Field 13, read under [`TreeKind::Drawing`]. `None` on three retail
    /// cellstructs (referenced by 8,236 cells on the 2015 set) — and
    /// `PView::DrawCells` refuses to draw a cell whose drawing BSP is null, in
    /// all three passes. Reproduce that skip; do not make the draw tolerant
    /// (§3.11/§4).
    pub drawing_bsp: Option<BspNode>,
}

impl CellStruct {
    /// §3.4: `CCellStruct::get_portal` — a **search** of the portal polygons
    /// for the one whose `poly_id` equals `id`, and `None` if there is none.
    ///
    /// Not `polygons[id]`. The two agree on retail data because `poly_id`
    /// equals the array index everywhere, which is precisely why the wrong rule
    /// survives testing (§4).
    pub fn portal_polygon(&self, id: u16) -> Option<&Polygon> {
        self.portal_polygon_ids
            .iter()
            .filter_map(|&i| self.polygons.get(i as usize))
            .find(|p| p.poly_id == id as i16)
    }
}

/// §3.7: one Environment record — a count and an array, nothing else.
#[derive(Debug, Clone, PartialEq)]
pub struct Environment {
    /// Leading u32; equals the record's DataId on every retail record.
    pub id: DataId,
    pub cellstructs: Vec<CellStruct>,
}

impl Environment {
    /// §3.7: `CEnvironment::get_cellstruct(i)` is `cells + i` — a bare array
    /// index, no bounds check and no lookup by id. This is the bounds check the
    /// client does not do.
    pub fn cellstruct(&self, i: u16) -> Option<&CellStruct> {
        self.cellstructs.get(i as usize)
    }

    /// Parse one stored record. The two align-4 pads inside each cellstruct
    /// align the **absolute** read pointer; the record starts 4-aligned and its
    /// header is two u32s, so a record-relative offset reproduces the file
    /// exactly — which is what the byte-exact re-encode of all 772 records
    /// proves (§3.7).
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let num_cells = c.u32()? as usize;
        let mut cellstructs = Vec::with_capacity(num_cells.min(c.left() / 4));
        for _ in 0..num_cells {
            cellstructs.push(parse_cellstruct(&mut c)?);
        }
        if c.off != b.len() {
            return Err(EnvError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self { id, cellstructs })
    }

    /// Re-encode from the parsed model alone; byte-exact on every retail
    /// record of both sets (§6). The pads are written as zeros, which is what
    /// every retail record holds (§3.7/§4).
    pub fn encode(&self) -> Vec<u8> {
        let mut o = Vec::new();
        o.extend_from_slice(&self.id.raw().to_le_bytes());
        o.extend_from_slice(&(self.cellstructs.len() as u32).to_le_bytes());
        for cs in &self.cellstructs {
            encode_cellstruct(&mut o, cs);
        }
        o
    }
}

/// §3.7: the cellstruct field order, pads included.
fn parse_cellstruct(c: &mut Cur) -> Result<CellStruct> {
    let cellstruct_id = c.u32()?;
    let num_polygons = c.u32()? as usize;
    let num_physics_polygons = c.u32()? as usize;
    let num_portals = c.u32()? as usize;
    let vertices = gfxobj::parse_vertex_array(c)?;
    let polygons = read_polygons(c, num_polygons)?;
    let portal_polygon_ids = read_u16s(c, num_portals)?;
    align4(c)?;
    let cell_bsp = gfxobj::parse_node(c, TreeKind::Cell, 0)?;
    let physics_polygons = read_polygons(c, num_physics_polygons)?;
    let physics_bsp = gfxobj::parse_node(c, TreeKind::Physics, 0)?;
    let has_drawing_bsp = c.u32()?;
    let drawing_bsp = match has_drawing_bsp {
        0 => None,
        1 => Some(gfxobj::parse_node(c, TreeKind::Drawing, 0)?),
        n => return Err(EnvError::BadDrawingBspFlag(n)),
    };
    align4(c)?;
    Ok(CellStruct {
        cellstruct_id,
        vertices,
        polygons,
        portal_polygon_ids,
        cell_bsp,
        physics_polygons,
        physics_bsp,
        drawing_bsp,
    })
}

fn encode_cellstruct(o: &mut Vec<u8>, cs: &CellStruct) {
    o.extend_from_slice(&cs.cellstruct_id.to_le_bytes());
    o.extend_from_slice(&(cs.polygons.len() as u32).to_le_bytes());
    o.extend_from_slice(&(cs.physics_polygons.len() as u32).to_le_bytes());
    o.extend_from_slice(&(cs.portal_polygon_ids.len() as u32).to_le_bytes());
    // §3.8: the array header is the type word (always 1, CSWVertexType) then
    // the count; the vertices themselves are jagged.
    o.extend_from_slice(&1u32.to_le_bytes());
    o.extend_from_slice(&(cs.vertices.len() as u32).to_le_bytes());
    for v in &cs.vertices {
        encode_vertex(o, v);
    }
    for p in &cs.polygons {
        encode_polygon(o, p);
    }
    for &id in &cs.portal_polygon_ids {
        o.extend_from_slice(&id.to_le_bytes());
    }
    pad4(o);
    encode_node(o, &cs.cell_bsp);
    for p in &cs.physics_polygons {
        encode_polygon(o, p);
    }
    encode_node(o, &cs.physics_bsp);
    o.extend_from_slice(&u32::from(cs.drawing_bsp.is_some()).to_le_bytes());
    if let Some(bsp) = &cs.drawing_bsp {
        encode_node(o, bsp);
    }
    pad4(o);
}

/// §3.8: one `CSWVertex`. `num_uvs` is the jagged list's length.
fn encode_vertex(o: &mut Vec<u8>, v: &Vertex) {
    o.extend_from_slice(&v.vert_id.to_le_bytes());
    o.extend_from_slice(&(v.uvs.len() as u16).to_le_bytes());
    for f in v.origin.iter().chain(&v.normal) {
        o.extend_from_slice(&f.to_le_bytes());
    }
    for uv in &v.uvs {
        o.extend_from_slice(&uv[0].to_le_bytes());
        o.extend_from_slice(&uv[1].to_le_bytes());
    }
}

/// §3.9: one `CPolygon`. `neg_surface` is written from the **disk** value the
/// parse kept, which is what makes the round trip exact for the 664 polygons
/// whose `sides_type == 1` (§4).
fn encode_polygon(o: &mut Vec<u8>, p: &Polygon) {
    o.extend_from_slice(&p.poly_id.to_le_bytes());
    o.push(p.vertex_ids.len() as u8);
    o.push(p.stippling);
    o.extend_from_slice(&p.sides_type.to_le_bytes());
    o.extend_from_slice(&p.pos_surface.to_le_bytes());
    o.extend_from_slice(&p.neg_surface.to_le_bytes());
    for &v in &p.vertex_ids {
        o.extend_from_slice(&v.to_le_bytes());
    }
    for list in [&p.pos_uv_indices, &p.neg_uv_indices].into_iter().flatten() {
        o.extend_from_slice(list);
    }
}

/// §3.10: the node stream. The tag is stored **reversed** — the u32 read
/// little-endian is the memory value, whose big-endian bytes spell it.
///
/// It takes **no tree type**, and that is not an oversight: the per-tree tails
/// the type selects on the way in are exactly the `Option` fields the parse
/// filled, so writing what the model holds reproduces them. Threading a type
/// here would give the encoder a second, independent opinion about the same
/// bytes — the disagreement `dat-envcell` asserts against instead
/// (`walk_bsp`'s "sphere presence disagrees with the tree type").
fn encode_node(o: &mut Vec<u8>, node: &BspNode) {
    match node {
        BspNode::Interior(n) => {
            o.extend_from_slice(&u32::from_be_bytes(n.tag).to_le_bytes());
            encode_plane(o, &n.plane);
            for child in [&n.pos, &n.neg].into_iter().flatten() {
                encode_node(o, child);
            }
            if let Some(s) = &n.sphere {
                encode_sphere(o, s);
            }
            if let Some(list) = &n.poly_indices {
                o.extend_from_slice(&(list.len() as u32).to_le_bytes());
                for &i in list {
                    o.extend_from_slice(&i.to_le_bytes());
                }
            }
        }
        BspNode::Leaf(l) => {
            o.extend_from_slice(&u32::from_be_bytes(*b"LEAF").to_le_bytes());
            o.extend_from_slice(&l.leaf_index.to_le_bytes());
            if let Some(p) = &l.physics {
                o.extend_from_slice(&p.solid.to_le_bytes());
                encode_sphere(o, &p.sphere);
                o.extend_from_slice(&(p.poly_indices.len() as u32).to_le_bytes());
                for &i in &p.poly_indices {
                    o.extend_from_slice(&i.to_le_bytes());
                }
            }
        }
        BspNode::Portal(p) => {
            o.extend_from_slice(&u32::from_be_bytes(*b"PORT").to_le_bytes());
            encode_plane(o, &p.plane);
            encode_node(o, &p.pos);
            encode_node(o, &p.neg);
            if let Some(d) = &p.drawing {
                encode_sphere(o, &d.sphere);
                o.extend_from_slice(&(d.poly_indices.len() as u32).to_le_bytes());
                o.extend_from_slice(&(d.portal_polys.len() as u32).to_le_bytes());
                for &i in &d.poly_indices {
                    o.extend_from_slice(&i.to_le_bytes());
                }
                for &(poly, portal) in &d.portal_polys {
                    o.extend_from_slice(&poly.to_le_bytes());
                    o.extend_from_slice(&portal.to_le_bytes());
                }
            }
        }
    }
}

fn encode_plane(o: &mut Vec<u8>, p: &crate::gfxobj::Plane) {
    for f in p.normal.iter().chain([&p.d]) {
        o.extend_from_slice(&f.to_le_bytes());
    }
}

fn encode_sphere(o: &mut Vec<u8>, s: &crate::gfxobj::Sphere) {
    for f in s.center.iter().chain([&s.radius]) {
        o.extend_from_slice(&f.to_le_bytes());
    }
}

/// §3.7 fields 8 and 14: skip to the next multiple of 4, refusing a non-zero
/// pad byte. The read side writes zeros into the source buffer while skipping,
/// exactly as `landblock.md` §4 records for the LandBlock pad — so a non-zero
/// pad has never been observed and would mean the layout is not what we think.
fn align4(c: &mut Cur) -> Result<()> {
    while c.off % 4 != 0 {
        let off = c.off;
        let byte = c.u8()?;
        if byte != 0 {
            return Err(EnvError::NonZeroPad { off, byte });
        }
    }
    Ok(())
}

fn pad4(o: &mut Vec<u8>) {
    while o.len() % 4 != 0 {
        o.push(0);
    }
}

fn read_u16s(c: &mut Cur, n: usize) -> Result<Vec<u16>> {
    let mut v = Vec::with_capacity(n.min(c.left() / 2));
    for _ in 0..n {
        v.push(c.u16()?);
    }
    Ok(v)
}

fn read_polygons(c: &mut Cur, n: usize) -> Result<Vec<Polygon>> {
    let mut v = Vec::with_capacity(n.min(c.left() / 12));
    for _ in 0..n {
        v.push(gfxobj::parse_polygon(c)?);
    }
    Ok(v)
}

/// §3.2 field 10 / §3.6: `Frame::UnPack` — origin 3xf32 then quaternion
/// (w, x, y, z), 28 bytes. The same wire format `setup.md` §3.3 gives.
fn read_frame(c: &mut Cur) -> Result<Frame> {
    Ok(Frame {
        origin: c.vec3()?,
        quat: [c.f32()?, c.f32()?, c.f32()?, c.f32()?],
    })
}

fn write_frame(o: &mut Vec<u8>, f: &Frame) {
    for v in f.origin.iter().chain(&f.quat) {
        o.extend_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests;

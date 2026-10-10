//! LandBlock + LandBlockInfo records: the per-landblock terrain grid (9x9
//! vertex terrain words and height-table indices) and the companion record
//! carrying the EnvCell count, hand-placed statics, buildings with their
//! portal/stab lists, and the cell-restriction table.
//!
//! Implemented from `specs/dat/landblock.md` (§ references below). Scope is
//! parsing the stored bytes to plain structs: no mesh generation, no scenery
//! synthesis, no sub-record loading.
//!
//! Callers hand `parse` the container's stored bytes for one record; the
//! record must be consumed **exactly** — short or surplus bytes are errors
//! (§6). Format properties that shape this module's contract:
//! - **LandBlock is fixed-size**: 252 bytes — flag word, 81 u16 terrain words,
//!   81 u8 height indices, one align-4 pad byte (§3.2). The parser skips the
//!   pad but stores it; retail is always 0 (§4), asserted by the parity check,
//!   not here.
//! - **`lbi_exists` is a u32 bool**: retail is strictly {0, 1} but the client
//!   only tests `!= 0`, so `has_info` treats any nonzero as true (§4).
//! - **Both 81-entry arrays are indexed `x * 9 + y`** (§3.4); disk order is
//!   memory order. Any u8 height is structurally a valid table index (§3.4).
//! - **Building portals are u16-packed with an odd-count pad** — the only
//!   sub-word fields in either record (§3.6/§4). The stab and other-cell
//!   words are low halves, expanded with the record's own block word.
//! - **`portal_side` is inverted on disk**: flag bit 1 *set* means side 0
//!   (§3.6/§4). The accessor does the inversion; `flags` stays raw.
//! - **The restriction-table header packs two counts in one u32** — bucket
//!   count high, entry count low (§3.7/§4). The client's load rejects a
//!   nonzero entry count with zero buckets and duplicate keys; this parser
//!   does the same. Entries are stored in disk (bucket) order — a reader must
//!   not assume key order (§3.7).
//! - **Packed-word bits 17-31 are ignored on load** (the client masks; retail
//!   is always 0, §3.5) — the raw word is stored for verification.
//! - The client gates every frame's quaternion with |q·q − 1| ≤ 0.001 but the
//!   parser does not enforce it; the parity harness asserts it over retail
//!   data (as for `setup`, whose §3.3 Frame wire format is reused, §3.5).

use crate::cursor::{Cur, Short};
use crate::setup::{frame, Frame};
use ac_types::DataId;

/// §3.2: the fixed LandBlock record size — exactly one 0x100 cell-file block's
/// 252-byte payload.
pub const LANDBLOCK_SIZE: usize = 252;
/// §3.4: a block covers 8x8 cells = 9x9 vertices.
pub const VERTS_PER_EDGE: usize = 9;
/// §3.2: one terrain word and one height index per vertex.
pub const VERTS: usize = VERTS_PER_EDGE * VERTS_PER_EDGE;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum LbError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error("parse consumed {consumed} of {have} bytes -- records are consumed exactly (§6)")]
    Surplus { consumed: usize, have: usize },
    #[error("restriction table: {count} entries with a zero bucket count -- the client rejects this (§3.7)")]
    RestrictionZeroBuckets { count: u16 },
    #[error(
        "restriction table: duplicate key 0x{key:08X} -- the client rejects duplicates (§3.7)"
    )]
    RestrictionDuplicateKey { key: u32 },
}

type Result<T> = std::result::Result<T, LbError>;

impl From<Short> for LbError {
    fn from(s: Short) -> Self {
        LbError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.3: one per-vertex terrain word's bit fields. The word drives *runtime*
/// scenery/texture selection — nothing beyond these bits is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerrainWord(pub u16);

impl TerrainWord {
    /// Bits 0-1: nonzero = road at this vertex (the client only distinguishes
    /// zero/nonzero).
    pub fn road_code(self) -> u16 {
        self.0 & 3
    }
    /// Bits 2-6: index into the region's terrain table (0-31).
    pub fn terrain_type(self) -> u16 {
        (self.0 >> 2) & 0x1F
    }
    /// Bits 7-10: dead — 0 in every retail word, read by nothing (§3.3/§4).
    pub fn dead_bits(self) -> u16 {
        (self.0 >> 7) & 0xF
    }
    /// Bits 11-15: index into the region's per-terrain-type scene list (0-31).
    pub fn scene_index(self) -> u16 {
        self.0 >> 11
    }
}

/// §3.2: the fixed 252-byte LandBlock record (`0xXXYYFFFF`).
#[derive(Debug, Clone, PartialEq)]
pub struct LandBlock {
    /// Leading u32; equals the record's DataId in every retail record (§3.1).
    pub id: DataId,
    /// Raw u32 bool: nonzero ⇒ a `0xXXYYFFFE` LandBlockInfo exists. Retail is
    /// strictly {0, 1} (§3.2/§4).
    pub lbi_exists: u32,
    /// One word per vertex, indexed `x * 9 + y` (§3.4).
    pub terrain: [u16; VERTS],
    /// Per-vertex indices into the region's 256-float height table; any u8 is
    /// structurally in range, retail uses 0-253 (§3.4).
    pub height: [u8; VERTS],
    /// The align-4 filler byte; 0 in every retail record (§3.2/§4).
    pub pad: u8,
}

impl LandBlock {
    /// Parse one stored record (the container's bytes for it, §3.1). The
    /// record is fixed-size: anything but exactly 252 bytes is an error.
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let lbi_exists = c.u32()?;
        let mut terrain = [0u16; VERTS];
        for t in &mut terrain {
            *t = c.u16()?;
        }
        let mut height = [0u8; VERTS];
        for h in &mut height {
            *h = c.u8()?;
        }
        let pad = c.u8()?;
        if c.off != b.len() {
            return Err(LbError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id,
            lbi_exists,
            terrain,
            height,
            pad,
        })
    }

    /// §3.2/§4: the client tests `lbi_exists != 0` — any nonzero is true.
    pub fn has_info(&self) -> bool {
        self.lbi_exists != 0
    }

    /// §3.8: the companion LandBlockInfo DID, `(own & 0xFFFFFFFE)`.
    pub fn info_did(&self) -> DataId {
        DataId::new(self.id.raw() & 0xFFFF_FFFE)
    }

    /// §3.4: terrain word at block-local vertex (x, y), both 0-8.
    pub fn terrain_at(&self, x: usize, y: usize) -> TerrainWord {
        TerrainWord(self.terrain[x * VERTS_PER_EDGE + y])
    }

    /// §3.4: height-table index at block-local vertex (x, y), both 0-8.
    pub fn height_index_at(&self, x: usize, y: usize) -> u8 {
        self.height[x * VERTS_PER_EDGE + y]
    }
}

/// §3.5 item 4: one hand-placed static — Setup or GfxObj DID + placement frame
/// in block-local coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticObject {
    pub id: DataId,
    pub frame: Frame,
}

/// §3.6: one building portal entry — the record's only u16-packed fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BldPortal {
    /// Raw flag word; only bits 0-1 are ever written. Retail values are
    /// exactly {1, 3} (§3.6).
    pub flags: u16,
    /// Low word of the EnvCell this portal opens into; never 0 in retail.
    /// Expand with [`LandBlockInfo::cell_did`].
    pub other_cell_low: u16,
    /// Portal index within the other cell (retail 0-26).
    pub other_portal_id: i16,
    /// EnvCell low words visible through this portal, same expansion.
    pub stabs: Vec<u16>,
    /// Present iff the stab count is odd; written 0, 0 in every retail record
    /// (§3.6). Stored so verifiers can assert it.
    pub stab_pad: Option<u16>,
}

impl BldPortal {
    /// Flag bit 0 (§3.6).
    pub fn exact_match(&self) -> bool {
        self.flags & 1 != 0
    }
    /// §3.6/§4: **inverted on disk** — bit 1 clear means side 1 (true), set
    /// means side 0 (false). Copying the bit straight flips every portal.
    pub fn portal_side(&self) -> bool {
        self.flags & 2 == 0
    }
}

/// §3.6: one `BuildInfo` entry — 40 bytes plus its portals.
#[derive(Debug, Clone, PartialEq)]
pub struct Building {
    /// Model DID; every retail building is a GfxObj (§3.6).
    pub id: DataId,
    /// Placement in block-local coordinates.
    pub frame: Frame,
    /// Building-BSP leaf count (physics-era consumption, §3.6).
    pub num_leaves: u32,
    pub portals: Vec<BldPortal>,
}

/// §3.7: the cell-restriction table (`PackableHashTable<ulong,ulong>` wire
/// format): (buckets << 16 | count) header, then (key, value) pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestrictionTable {
    /// In-memory bucket count (`_table_size`); every retail table is 8.
    pub buckets: u16,
    /// (cell DID or 0, object-instance IID) pairs in disk (bucket) order —
    /// not key order (§3.7). Keys are unique (a duplicate is a parse error).
    pub entries: Vec<(u32, u32)>,
}

/// §3.5: the variable-size LandBlockInfo record (`0xXXYYFFFE`).
#[derive(Debug, Clone, PartialEq)]
pub struct LandBlockInfo {
    /// Leading u32; equals the record's DataId in every retail record (§3.1).
    pub id: DataId,
    /// EnvCell count: records `0xXXYY0100 ..= 0xXXYY0100+n-1` all exist; the
    /// client instantiates exactly n — EnvCells beyond are orphans (§3.5/§4).
    pub num_cells: u32,
    pub objects: Vec<StaticObject>,
    /// Raw §3.5 item 5 word: low 16 = building count, bit 16 = table present,
    /// bits 17-31 ignored on load (0 in every retail record). `buildings` and
    /// `restrictions` are decoded from it.
    pub packed: u32,
    pub buildings: Vec<Building>,
    /// `Some` iff packed bit 16.
    pub restrictions: Option<RestrictionTable>,
}

impl LandBlockInfo {
    /// Parse one stored record (the container's bytes for it, §3.1). The
    /// record must be consumed exactly: short reads and surplus bytes are
    /// errors (§6).
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let num_cells = c.u32()?;

        let n = c.u32()? as usize;
        let mut objects = Vec::with_capacity(n.min(c.left() / 32));
        for _ in 0..n {
            objects.push(StaticObject {
                id: DataId::new(c.u32()?),
                frame: frame(&mut c)?,
            });
        }

        // §3.5 item 5: the read side masks with 0xFFFF and tests only bit 16,
        // so bits 17-31 are ignored here; the raw word is kept for verifiers.
        let packed = c.u32()?;
        let num_buildings = (packed & 0xFFFF) as usize;
        let mut buildings = Vec::with_capacity(num_buildings.min(c.left() / 40));
        for _ in 0..num_buildings {
            buildings.push(parse_building(&mut c)?);
        }

        let restrictions = if packed & (1 << 16) != 0 {
            Some(parse_restrictions(&mut c)?)
        } else {
            None
        };

        if c.off != b.len() {
            return Err(LbError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id,
            num_cells,
            objects,
            packed,
            buildings,
            restrictions,
        })
    }

    /// The record's own high word — the block both cell-low-word expansions
    /// OR into (§3.6).
    pub fn block_word(&self) -> u32 {
        self.id.raw() & 0xFFFF_0000
    }

    /// §3.6: expand a stab / other-cell low word to a full cell DID,
    /// `(block << 16) | low`.
    pub fn cell_did(&self, low: u16) -> DataId {
        DataId::new(self.block_word() | u32::from(low))
    }

    /// §3.5: the DIDs of this block's `num_cells` EnvCell records,
    /// `0xXXYY0100` onward.
    pub fn env_cell_dids(&self) -> impl Iterator<Item = DataId> + '_ {
        (0..self.num_cells).map(|i| DataId::new(self.block_word() | (0x100 + i)))
    }
}

/// §3.6: id + frame + leaf count + portal list.
fn parse_building(c: &mut Cur) -> Result<Building> {
    let id = DataId::new(c.u32()?);
    let bframe = frame(c)?;
    let num_leaves = c.u32()?;
    let n = c.u32()? as usize;
    let mut portals = Vec::with_capacity(n.min(c.left() / 8));
    for _ in 0..n {
        portals.push(parse_portal(c)?);
    }
    Ok(Building {
        id,
        frame: bframe,
        num_leaves,
        portals,
    })
}

/// §3.6: the u16-packed portal entry — flags, other-cell low word, portal
/// index, stab list, and the odd-count pad.
fn parse_portal(c: &mut Cur) -> Result<BldPortal> {
    let flags = c.u16()?;
    let other_cell_low = c.u16()?;
    let other_portal_id = c.i16()?;
    let num_stabs = c.u16()? as usize;
    let mut stabs = Vec::with_capacity(num_stabs.min(c.left() / 2));
    for _ in 0..num_stabs {
        stabs.push(c.u16()?);
    }
    // §3.6: a pad u16 exists iff the stab count is odd (2n + 8 aligned to 4).
    let stab_pad = if num_stabs % 2 == 1 {
        Some(c.u16()?)
    } else {
        None
    };
    Ok(BldPortal {
        flags,
        other_cell_low,
        other_portal_id,
        stabs,
        stab_pad,
    })
}

/// §3.7: header (buckets << 16 | count) then count x (key, value) pairs, with
/// the client's own rejects — nonzero count with zero buckets, duplicate keys.
fn parse_restrictions(c: &mut Cur) -> Result<RestrictionTable> {
    let header = c.u32()?;
    let buckets = (header >> 16) as u16;
    let count = (header & 0xFFFF) as u16;
    if buckets == 0 && count != 0 {
        return Err(LbError::RestrictionZeroBuckets { count });
    }
    let mut entries = Vec::with_capacity(usize::from(count).min(c.left() / 8));
    for _ in 0..count {
        let key = c.u32()?;
        let value = c.u32()?;
        if entries.iter().any(|&(k, _)| k == key) {
            return Err(LbError::RestrictionDuplicateKey { key });
        }
        entries.push((key, value));
    }
    Ok(RestrictionTable { buckets, entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- builders: synthetic records assembled purely from the spec's layout
    // claims (§3.2-§3.7). Nothing here comes from retail data.

    fn w(b: &mut Vec<u8>, v: u32) {
        b.extend_from_slice(&v.to_le_bytes());
    }

    fn h(b: &mut Vec<u8>, v: u16) {
        b.extend_from_slice(&v.to_le_bytes());
    }

    fn identity_frame(b: &mut Vec<u8>) {
        for v in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
    }

    /// §3.2: a synthetic 252-byte LandBlock — distinctive terrain word at
    /// vertex (2, 5) and height at (8, 0) to pin the x*9+y indexing.
    fn landblock_record() -> Vec<u8> {
        let mut b = Vec::new();
        w(&mut b, 0x1234_FFFF); // own DID
        w(&mut b, 1); // lbi_exists
        for i in 0..VERTS as u16 {
            // vertex 2*9+5 = 23 gets road 2, type 3, scene 11 = 0x580E.
            h(&mut b, if i == 23 { 0x580E } else { 0 });
        }
        for i in 0..VERTS as u8 {
            b.push(if i == 72 { 0xFD } else { 0x10 }); // vertex 8*9+0 = 72
        }
        b.push(0); // align-4 pad
        b
    }

    #[test]
    fn landblock_is_252_bytes_and_indexes_x9_plus_y() {
        let b = landblock_record();
        assert_eq!(b.len(), LANDBLOCK_SIZE);
        let lb = LandBlock::parse(&b).unwrap();
        assert_eq!(lb.id, DataId::new(0x1234_FFFF));
        assert_eq!(lb.lbi_exists, 1);
        assert!(lb.has_info());
        assert_eq!(lb.info_did(), DataId::new(0x1234_FFFE));
        assert_eq!(lb.pad, 0);
        // §3.4: terrain[x * 9 + y] — the word planted at index 23 is (2, 5).
        let t = lb.terrain_at(2, 5);
        assert_eq!(t.0, 0x580E);
        assert_eq!(t.road_code(), 2);
        assert_eq!(t.terrain_type(), 3);
        assert_eq!(t.dead_bits(), 0);
        assert_eq!(t.scene_index(), 11);
        assert_eq!(lb.terrain_at(5, 2).0, 0); // transposed vertex is untouched
        assert_eq!(lb.height_index_at(8, 0), 0xFD); // any u8 is in range (§3.4)
        assert_eq!(lb.height_index_at(0, 8), 0x10);
    }

    #[test]
    fn landblock_wrong_sizes_are_rejected() {
        let b = landblock_record();
        // 251 bytes: the pad byte is missing — truncated, not tolerated.
        assert!(matches!(
            LandBlock::parse(&b[..LANDBLOCK_SIZE - 1]),
            Err(LbError::Truncated { .. })
        ));
        // 253 bytes: surplus is an error, not ignored (§6).
        let mut long = b.clone();
        long.push(0);
        assert_eq!(
            LandBlock::parse(&long),
            Err(LbError::Surplus {
                consumed: 252,
                have: 253
            })
        );
        assert!(matches!(
            LandBlock::parse(&b[..7]), // mid-flag-word
            Err(LbError::Truncated { .. })
        ));
    }

    #[test]
    fn lbi_exists_any_nonzero_reads_true() {
        // §4: retail is {0, 1} but the client only tests != 0.
        let mut b = landblock_record();
        b[4..8].copy_from_slice(&7u32.to_le_bytes());
        assert!(LandBlock::parse(&b).unwrap().has_info());
        b[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert!(!LandBlock::parse(&b).unwrap().has_info());
    }

    #[test]
    fn dead_bits_extract_bits_7_to_10() {
        let t = TerrainWord(0b0000_0111_1000_0000);
        assert_eq!(t.dead_bits(), 0xF);
        assert_eq!(t.road_code(), 0);
        assert_eq!(t.terrain_type(), 0);
        assert_eq!(t.scene_index(), 0);
    }

    /// §3.5: the minimum record — both counts 0, packed word 0, 16 bytes.
    fn minimal_lbi() -> Vec<u8> {
        let mut b = Vec::new();
        w(&mut b, 0x2073_FFFE);
        w(&mut b, 0); // num_cells
        w(&mut b, 0); // num_objects
        w(&mut b, 0); // packed
        b
    }

    #[test]
    fn lbi_minimum_is_16_bytes() {
        let b = minimal_lbi();
        assert_eq!(b.len(), 16); // §3.5: retail example 0x2073FFFE
        let lbi = LandBlockInfo::parse(&b).unwrap();
        assert_eq!(lbi.id, DataId::new(0x2073_FFFE));
        assert_eq!(lbi.num_cells, 0);
        assert!(lbi.objects.is_empty() && lbi.buildings.is_empty());
        assert_eq!(lbi.restrictions, None);
        assert_eq!(lbi.block_word(), 0x2073_0000);
    }

    /// A full synthetic LBI: 2 cells, 1 object, 1 building with two portals
    /// (odd and even stab counts), and a 2-entry restriction table.
    fn full_lbi() -> Vec<u8> {
        let mut b = Vec::new();
        w(&mut b, 0x44B4_FFFE);
        w(&mut b, 2); // num_cells
        w(&mut b, 1); // num_objects
        w(&mut b, 0x0200_0123); // a Setup static
        identity_frame(&mut b);
        w(&mut b, 0x0001_0001); // packed: 1 building + table present
        w(&mut b, 0x0100_2228); // building GfxObj
        identity_frame(&mut b);
        w(&mut b, 200); // num_leaves
        w(&mut b, 2); // num_portals
        h(&mut b, 0x0001); // portal 0: exact_match, bit 1 clear
        h(&mut b, 0x0102); // other cell low word
        h(&mut b, 3); // other_portal_id
        h(&mut b, 3); // num_stabs (odd -> pad follows)
        for s in [0x0100u16, 0x0101, 0x0102] {
            h(&mut b, s);
        }
        h(&mut b, 0); // odd-count pad
        h(&mut b, 0x0003); // portal 1: bit 1 set -> portal_side 0
        h(&mut b, 0x0101);
        h(&mut b, 0);
        h(&mut b, 2); // num_stabs (even -> no pad)
        for s in [0x0100u16, 0x0101] {
            h(&mut b, s);
        }
        w(&mut b, 0x0008_0002); // table header: 8 buckets, 2 entries
        w(&mut b, 0x44B4_001B); // key: an outside cell of this block
        w(&mut b, 0x744B_4034); // IID value
        w(&mut b, 0); // key 0 occurs in retail (§3.7/§4)
        w(&mut b, 0x7000_0001);
        b
    }

    #[test]
    fn lbi_full_record_parses_field_exact() {
        let lbi = LandBlockInfo::parse(&full_lbi()).unwrap();
        assert_eq!(lbi.num_cells, 2);
        assert_eq!(
            lbi.env_cell_dids().collect::<Vec<_>>(),
            vec![DataId::new(0x44B4_0100), DataId::new(0x44B4_0101)]
        );
        let [o] = &lbi.objects[..] else {
            panic!("one object")
        };
        assert_eq!(o.id, DataId::new(0x0200_0123));
        assert_eq!(o.frame, Frame::IDENTITY);
        assert_eq!(lbi.packed, 0x0001_0001);
        let [bld] = &lbi.buildings[..] else {
            panic!("one building")
        };
        assert_eq!(bld.id, DataId::new(0x0100_2228));
        assert_eq!(bld.num_leaves, 200);
        let [p0, p1] = &bld.portals[..] else {
            panic!("two portals")
        };
        assert_eq!(p0.stabs, vec![0x0100, 0x0101, 0x0102]);
        assert_eq!(p0.stab_pad, Some(0)); // odd count consumed a pad
        assert_eq!(p0.other_portal_id, 3);
        assert_eq!(p1.stabs, vec![0x0100, 0x0101]);
        assert_eq!(p1.stab_pad, None); // even count has none
                                       // §3.6: low words expand with the record's own block word.
        assert_eq!(lbi.cell_did(p0.other_cell_low), DataId::new(0x44B4_0102));
        let t = lbi.restrictions.as_ref().unwrap();
        assert_eq!(t.buckets, 8);
        assert_eq!(
            t.entries,
            vec![(0x44B4_001B, 0x744B_4034), (0, 0x7000_0001)]
        );
    }

    #[test]
    fn portal_side_bit_is_inverted_on_disk() {
        // §3.6/§4: bit 1 clear -> side 1; set -> side 0. Both retail values.
        let lbi = LandBlockInfo::parse(&full_lbi()).unwrap();
        let [p0, p1] = &lbi.buildings[0].portals[..] else {
            panic!("two portals")
        };
        assert_eq!(p0.flags, 0x0001);
        assert!(p0.exact_match() && p0.portal_side());
        assert_eq!(p1.flags, 0x0003);
        assert!(p1.exact_match() && !p1.portal_side());
    }

    #[test]
    fn odd_stab_pad_is_structural() {
        // §4: portals are u16-packed; dropping the odd-count pad desyncs the
        // whole record — everything after shifts by 2 bytes.
        let good = full_lbi();
        let mut b = good.clone();
        // The pad sits after portal 0's 3 stabs: offset of portal 0 is
        // 12 (fixed head) + 32 (object) + 4 (packed) + 40 (building head) = 88;
        // pad at 88 + 8 + 6 = 102.
        assert_eq!(&good[102..104], &[0, 0]);
        b.drain(102..104);
        assert_ne!(LandBlockInfo::parse(&b), LandBlockInfo::parse(&good));
        assert!(LandBlockInfo::parse(&b).is_err());
    }

    #[test]
    fn parsing_portals_as_u32_would_desync() {
        // §4 guard from the other side: a record whose portal fields only work
        // at u16 width. num_stabs 1 (odd) -> entry is 8 + 2 + 2 = 12 bytes; a
        // u32 reader would need 20 and run off the record.
        let mut b = Vec::new();
        w(&mut b, 0x0001_FFFE);
        w(&mut b, 1); // num_cells
        w(&mut b, 0); // num_objects
        w(&mut b, 1); // packed: one building, no table
        w(&mut b, 0x0100_0001);
        identity_frame(&mut b);
        w(&mut b, 4); // num_leaves
        w(&mut b, 1); // num_portals
        h(&mut b, 0x0003);
        h(&mut b, 0x0100);
        h(&mut b, 0);
        h(&mut b, 1); // one stab
        h(&mut b, 0x0100);
        h(&mut b, 0); // odd pad
        let lbi = LandBlockInfo::parse(&b).unwrap();
        assert_eq!(lbi.buildings[0].portals[0].stabs, vec![0x0100]);
    }

    #[test]
    fn restriction_header_is_buckets_high_count_low() {
        // §3.7/§4: the reverse reading swaps the always-8 for the entry count
        // and breaks closure on every non-8-entry table. This synthetic table
        // has 2 entries: read the halves backwards and the parse cannot close.
        let b = full_lbi();
        let lbi = LandBlockInfo::parse(&b).unwrap();
        let t = lbi.restrictions.unwrap();
        assert_eq!((t.buckets, t.entries.len()), (8, 2));
        // Swap the header halves on disk: 0x00020008 = 2 buckets, 8 entries —
        // the record now claims 8 pairs but holds 2, so it cannot close.
        let hdr = b.len() - 20;
        let mut swapped = b.clone();
        swapped[hdr..hdr + 4].copy_from_slice(&0x0002_0008u32.to_le_bytes());
        assert!(matches!(
            LandBlockInfo::parse(&swapped),
            Err(LbError::Truncated { .. })
        ));
    }

    #[test]
    fn restriction_client_rejects_are_parse_errors() {
        // Zero bucket count with a nonzero entry count (§3.7).
        let mut b = minimal_lbi();
        b[12..16].copy_from_slice(&(1u32 << 16).to_le_bytes()); // table, 0 buildings
        w(&mut b, 0x0000_0001); // header: 0 buckets, 1 entry
        w(&mut b, 0x0001_0001);
        w(&mut b, 0x7000_0000);
        assert_eq!(
            LandBlockInfo::parse(&b),
            Err(LbError::RestrictionZeroBuckets { count: 1 })
        );
        // Duplicate keys (§3.7).
        let mut b = minimal_lbi();
        b[12..16].copy_from_slice(&(1u32 << 16).to_le_bytes());
        w(&mut b, 0x0008_0002);
        for _ in 0..2 {
            w(&mut b, 0x0001_0005);
            w(&mut b, 0x7000_0000);
        }
        assert_eq!(
            LandBlockInfo::parse(&b),
            Err(LbError::RestrictionDuplicateKey { key: 0x0001_0005 })
        );
    }

    #[test]
    fn packed_bits_17_plus_are_ignored_on_load() {
        // §3.5: the client masks with 0xFFFF and tests only bit 16; bits 17+
        // must not change the layout. The raw word is kept for verifiers.
        let mut b = full_lbi();
        let off = 12 + 32; // fixed head + one object
        b[off..off + 4].copy_from_slice(&0x0011_0001u32.to_le_bytes());
        let lbi = LandBlockInfo::parse(&b).unwrap();
        assert_eq!(lbi.packed, 0x0011_0001);
        assert_eq!(lbi.buildings.len(), 1);
        assert!(lbi.restrictions.is_some());
    }

    #[test]
    fn lbi_is_consumed_exactly() {
        let mut b = full_lbi();
        let want = b.len();
        b.push(0xCD); // trailing garbage must be rejected, not ignored (§6)
        assert_eq!(
            LandBlockInfo::parse(&b),
            Err(LbError::Surplus {
                consumed: want,
                have: want + 1
            })
        );
        let b = full_lbi();
        assert!(matches!(
            LandBlockInfo::parse(&b[..30]), // mid-object-frame
            Err(LbError::Truncated { .. })
        ));
        assert!(matches!(
            LandBlockInfo::parse(&b[..b.len() - 3]), // mid-table-pair
            Err(LbError::Truncated { .. })
        ));
    }
}

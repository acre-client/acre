//! DataId space and file routing — implemented from `specs/dat/dataid.md`.
//!
//! Scope matches the spec's: how a DID's value determines its object type
//! (`divine_type`, the §3.2 `DBTypeDef` tables) and which DAT file serves it
//! (`route` / `route_with_highres`, §3.3), plus the cell-DID coordinate algebra (§3.4)
//! and the per-file metadata DIDs (§3.5). Record contents are out of scope.
//!
//! This module owns no I/O: the §3.3 highres decision is a *membership probe* against
//! an open file, so `route_with_highres` takes the probe as a closure and the caller
//! (who owns the open containers) supplies it.

use ac_types::DataId;

// --- §3.2: DB_TYPE_* key constants (engine block, then game block) -------------------

pub const DB_TYPE_LAND_BLOCK: u32 = 0x01;
pub const DB_TYPE_LBI: u32 = 0x02;
pub const DB_TYPE_CELL: u32 = 0x03;
pub const DB_TYPE_LBO: u32 = 0x04;
pub const DB_TYPE_INSTANTIATION: u32 = 0x05;
pub const DB_TYPE_GFXOBJ: u32 = 0x06;
pub const DB_TYPE_SETUP: u32 = 0x07;
pub const DB_TYPE_ANIM: u32 = 0x08;
pub const DB_TYPE_ANIMATION_HOOK: u32 = 0x09;
pub const DB_TYPE_PALETTE: u32 = 0x0A;
pub const DB_TYPE_SURFACETEXTURE: u32 = 0x0B;
pub const DB_TYPE_RENDERSURFACE: u32 = 0x0C;
pub const DB_TYPE_SURFACE: u32 = 0x0D;
pub const DB_TYPE_MTABLE: u32 = 0x0E;
pub const DB_TYPE_WAVE: u32 = 0x0F;
pub const DB_TYPE_ENVIRONMENT: u32 = 0x10;
pub const DB_TYPE_CHAT_POSE_TABLE: u32 = 0x11;
pub const DB_TYPE_OBJECT_HIERARCHY: u32 = 0x12;
pub const DB_TYPE_BADDATA: u32 = 0x13;
pub const DB_TYPE_TABOO_TABLE: u32 = 0x14;
pub const DB_TYPE_FILE2ID_TABLE: u32 = 0x15;
pub const DB_TYPE_NAME_FILTER_TABLE: u32 = 0x16;
pub const DB_TYPE_MONITOREDPROPERTIES: u32 = 0x17;
pub const DB_TYPE_PAL_SET: u32 = 0x18;
pub const DB_TYPE_CLOTHING: u32 = 0x19;
pub const DB_TYPE_DEGRADEINFO: u32 = 0x1A;
pub const DB_TYPE_SCENE: u32 = 0x1B;
pub const DB_TYPE_REGION: u32 = 0x1C;
pub const DB_TYPE_KEYMAP: u32 = 0x1D;
pub const DB_TYPE_RENDERTEXTURE: u32 = 0x1E;
pub const DB_TYPE_RENDERMATERIAL: u32 = 0x1F;
pub const DB_TYPE_MATERIALMODIFIER: u32 = 0x20;
pub const DB_TYPE_MATERIALINSTANCE: u32 = 0x21;
pub const DB_TYPE_STABLE: u32 = 0x22;
pub const DB_TYPE_UI_LAYOUT: u32 = 0x23;
pub const DB_TYPE_ENUM_MAPPER: u32 = 0x24;
pub const DB_TYPE_STRING_TABLE: u32 = 0x25;
pub const DB_TYPE_DID_MAPPER: u32 = 0x26;
pub const DB_TYPE_ACTIONMAP: u32 = 0x27;
pub const DB_TYPE_DUAL_DID_MAPPER: u32 = 0x28;
pub const DB_TYPE_STRING: u32 = 0x29;
pub const DB_TYPE_PARTICLE_EMITTER: u32 = 0x2A;
pub const DB_TYPE_PHYSICS_SCRIPT: u32 = 0x2B;
pub const DB_TYPE_PHYSICS_SCRIPT_TABLE: u32 = 0x2C;
pub const DB_TYPE_MASTER_PROPERTY: u32 = 0x2D;
pub const DB_TYPE_FONT: u32 = 0x2E;
pub const DB_TYPE_FONT_LOCAL: u32 = 0x2F;
pub const DB_TYPE_STRING_STATE: u32 = 0x30;
pub const DB_TYPE_DBPROPERTIES: u32 = 0x31;
/// Key jumps to 0x43 — a late addition; id constants are append-ordered (§4).
pub const DB_TYPE_RENDER_MESH: u32 = 0x43;

pub const DB_TYPE_WEENIE_DEF: u32 = 0x1000_0001;
pub const DB_TYPE_CHAR_GEN: u32 = 0x1000_0002;
pub const DB_TYPE_ATTRIBUTE_2ND_TABLE: u32 = 0x1000_0003;
pub const DB_TYPE_SKILL_TABLE: u32 = 0x1000_0004;
pub const DB_TYPE_SPELL_TABLE: u32 = 0x1000_0005;
pub const DB_TYPE_SPELLCOMPONENT_TABLE: u32 = 0x1000_0006;
pub const DB_TYPE_W_TREASURE_SYSTEM: u32 = 0x1000_0007;
pub const DB_TYPE_W_CRAFT_TABLE: u32 = 0x1000_0008;
pub const DB_TYPE_XP_TABLE: u32 = 0x1000_0009;
pub const DB_TYPE_QUEST_DEF_DB: u32 = 0x1000_000A;
pub const DB_TYPE_GAME_EVENT_DB: u32 = 0x1000_000B;
pub const DB_TYPE_QUALITY_FILTER: u32 = 0x1000_000C;
pub const DB_TYPE_COMBAT_TABLE: u32 = 0x1000_000D;
pub const DB_TYPE_MUTATE_FILTER: u32 = 0x1000_000E;
/// Key 0x1000000F is unused (§4); CONTRACT_TABLE is 0x10000010.
pub const DB_TYPE_CONTRACT_TABLE: u32 = 0x1000_0010;

// --- §3.5: per-file metadata DIDs (`.rdata` constants) -------------------------------

pub const DAT_FILE_DID_FIRST: u32 = 0xFFFF_0000;
pub const DAT_FILE_DID_ITERATION_LIST: u32 = 0xFFFF_0001;
pub const DAT_FILE_DID_PACK_VER_LIST: u32 = 0xFFFF_0002;

// --- §3.2: the DBTypeDef tables ------------------------------------------------------

/// Which physical file kind a type's routing flag selects. Exactly one flag is set per
/// registered routable type; `None` marks engine tool types with no flag set.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Portal,
    Cell,
    Local,
    None,
}

/// One `DBTypeDef` registration, transcribed from the spec's §3.2 tables.
#[derive(Debug)]
pub struct DbTypeDef {
    pub type_id: u32,
    pub name: &'static str,
    /// Inclusive range. `base == top == 0` marks a range-less type (the three cell
    /// types and the engine tool types): never divinable from a bare DID.
    pub base: u32,
    pub top: u32,
    pub route: Route,
    /// `m_bIsClientType` — `false` marks server-only types, registered on the client
    /// but never present in client DATs.
    pub client_type: bool,
}

const fn def(
    type_id: u32,
    name: &'static str,
    base: u32,
    top: u32,
    route: Route,
    client_type: bool,
) -> DbTypeDef {
    DbTypeDef {
        type_id,
        name,
        base,
        top,
        route,
        client_type,
    }
}

/// Engine table (`MasterDBMap::InitDBTypeDef_Internal`), in registration order.
pub const ENGINE_TYPES: &[DbTypeDef] = &[
    def(DB_TYPE_LAND_BLOCK, "LAND_BLOCK", 0, 0, Route::Cell, true),
    def(DB_TYPE_LBI, "LBI", 0, 0, Route::Cell, true),
    def(DB_TYPE_CELL, "CELL", 0, 0, Route::Cell, true),
    def(DB_TYPE_LBO, "LBO", 0, 0, Route::None, true),
    def(
        DB_TYPE_INSTANTIATION,
        "INSTANTIATION",
        0,
        0,
        Route::None,
        true,
    ),
    def(
        DB_TYPE_GFXOBJ,
        "GFXOBJ",
        0x0100_0000,
        0x0100_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SETUP,
        "SETUP",
        0x0200_0000,
        0x0200_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_ANIM,
        "ANIM",
        0x0300_0000,
        0x0300_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_ANIMATION_HOOK,
        "ANIMATION_HOOK",
        0,
        0,
        Route::None,
        true,
    ),
    def(
        DB_TYPE_PALETTE,
        "PALETTE",
        0x0400_0000,
        0x0400_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SURFACETEXTURE,
        "SURFACETEXTURE",
        0x0500_0000,
        0x05FF_FFFF,
        Route::Portal,
        true,
    ),
    // Spans two high bytes (§4); the highres DAT holds only this type.
    def(
        DB_TYPE_RENDERSURFACE,
        "RENDERSURFACE",
        0x0600_0000,
        0x07FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SURFACE,
        "SURFACE",
        0x0800_0000,
        0x0800_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_MTABLE,
        "MTABLE",
        0x0900_0000,
        0x0900_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_WAVE,
        "WAVE",
        0x0A00_0000,
        0x0A00_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_ENVIRONMENT,
        "ENVIRONMENT",
        0x0D00_0000,
        0x0D00_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_CHAT_POSE_TABLE,
        "CHAT_POSE_TABLE",
        0x0E00_0007,
        0x0E00_0007,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_OBJECT_HIERARCHY,
        "OBJECT_HIERARCHY",
        0x0E00_000D,
        0x0E00_000D,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_BADDATA,
        "BADDATA",
        0x0E00_001A,
        0x0E00_001A,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_TABOO_TABLE,
        "TABOO_TABLE",
        0x0E00_001E,
        0x0E00_001E,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_FILE2ID_TABLE,
        "FILE2ID_TABLE",
        0x0E00_001F,
        0x0E00_001F,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_NAME_FILTER_TABLE,
        "NAME_FILTER_TABLE",
        0x0E00_0020,
        0x0E00_0020,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_MONITOREDPROPERTIES,
        "MONITOREDPROPERTIES",
        0x0E02_0000,
        0x0E02_FFFF,
        Route::Portal,
        false,
    ),
    def(
        DB_TYPE_PAL_SET,
        "PAL_SET",
        0x0F00_0000,
        0x0F00_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_CLOTHING,
        "CLOTHING",
        0x1000_0000,
        0x1000_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_DEGRADEINFO,
        "DEGRADEINFO",
        0x1100_0000,
        0x1100_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SCENE,
        "SCENE",
        0x1200_0000,
        0x1200_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_REGION,
        "REGION",
        0x1300_0000,
        0x1300_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_KEYMAP,
        "KEYMAP",
        0x1400_0000,
        0x1400_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_RENDERTEXTURE,
        "RENDERTEXTURE",
        0x1500_0000,
        0x15FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_RENDERMATERIAL,
        "RENDERMATERIAL",
        0x1600_0000,
        0x16FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_MATERIALMODIFIER,
        "MATERIALMODIFIER",
        0x1700_0000,
        0x17FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_MATERIALINSTANCE,
        "MATERIALINSTANCE",
        0x1800_0000,
        0x18FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_RENDER_MESH,
        "RENDER_MESH",
        0x1900_0000,
        0x19FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_STABLE,
        "STABLE",
        0x2000_0000,
        0x2000_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_UI_LAYOUT,
        "UI_LAYOUT",
        0x2100_0000,
        0x21FF_FFFF,
        Route::Local,
        true,
    ),
    def(
        DB_TYPE_ENUM_MAPPER,
        "ENUM_MAPPER",
        0x2200_0000,
        0x22FF_FFFF,
        Route::Portal,
        true,
    ),
    // Spans two high bytes (§4).
    def(
        DB_TYPE_STRING_TABLE,
        "STRING_TABLE",
        0x2300_0000,
        0x24FF_FFFF,
        Route::Local,
        true,
    ),
    def(
        DB_TYPE_DID_MAPPER,
        "DID_MAPPER",
        0x2500_0000,
        0x25FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_ACTIONMAP,
        "ACTIONMAP",
        0x2600_0000,
        0x2600_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_DUAL_DID_MAPPER,
        "DUAL_DID_MAPPER",
        0x2700_0000,
        0x27FF_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_STRING,
        "STRING",
        0x3100_0000,
        0x3100_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_PARTICLE_EMITTER,
        "PARTICLE_EMITTER",
        0x3200_0000,
        0x3200_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_PHYSICS_SCRIPT,
        "PHYSICS_SCRIPT",
        0x3300_0000,
        0x3300_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_PHYSICS_SCRIPT_TABLE,
        "PHYSICS_SCRIPT_TABLE",
        0x3400_0000,
        0x3400_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_MASTER_PROPERTY,
        "MASTER_PROPERTY",
        0x3900_0000,
        0x39FF_FFFF,
        Route::Portal,
        true,
    ),
    // High byte 0x40 is split at 0x1000: FONT below, FONT_LOCAL (local file!) above (§4).
    def(
        DB_TYPE_FONT,
        "FONT",
        0x4000_0000,
        0x4000_0FFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_FONT_LOCAL,
        "FONT_LOCAL",
        0x4000_1000,
        0x40FF_FFFF,
        Route::Local,
        true,
    ),
    def(
        DB_TYPE_STRING_STATE,
        "STRING_STATE",
        0x4100_0000,
        0x41FF_FFFF,
        Route::Local,
        true,
    ),
    def(
        DB_TYPE_DBPROPERTIES,
        "DBPROPERTIES",
        0x7800_0000,
        0x7FFF_FFFF,
        Route::Portal,
        true,
    ),
];

/// Game table (`gmMasterDBMap::InitDBTypeDef_Internal`), consulted **before** the
/// engine table (§4: "the game table wins"); all portal-flagged.
pub const GAME_TYPES: &[DbTypeDef] = &[
    // Overlaps low cell-coordinate space (§4) — cell DIDs are never divined by range.
    def(
        DB_TYPE_WEENIE_DEF,
        "WEENIE_DEF",
        0x0000_0001,
        0x0000_FFFF,
        Route::Portal,
        false,
    ),
    def(
        DB_TYPE_CHAR_GEN,
        "CHAR_GEN",
        0x0E00_0002,
        0x0E00_0002,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_ATTRIBUTE_2ND_TABLE,
        "ATTRIBUTE_2ND_TABLE",
        0x0E00_0003,
        0x0E00_0003,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SKILL_TABLE,
        "SKILL_TABLE",
        0x0E00_0004,
        0x0E00_0004,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SPELL_TABLE,
        "SPELL_TABLE",
        0x0E00_000E,
        0x0E00_000E,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_SPELLCOMPONENT_TABLE,
        "SPELLCOMPONENT_TABLE",
        0x0E00_000F,
        0x0E00_000F,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_W_TREASURE_SYSTEM,
        "W_TREASURE_SYSTEM",
        0x0E00_0011,
        0x0E00_0011,
        Route::Portal,
        false,
    ),
    def(
        DB_TYPE_W_CRAFT_TABLE,
        "W_CRAFT_TABLE",
        0x0E00_0019,
        0x0E00_0019,
        Route::Portal,
        false,
    ),
    def(
        DB_TYPE_XP_TABLE,
        "XP_TABLE",
        0x0E00_0018,
        0x0E00_0018,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_QUEST_DEF_DB,
        "QUEST_DEF_DB",
        0x0E00_001B,
        0x0E00_001B,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_GAME_EVENT_DB,
        "GAME_EVENT_DB",
        0x0E00_001C,
        0x0E00_001C,
        Route::Portal,
        false,
    ),
    def(
        DB_TYPE_QUALITY_FILTER,
        "QUALITY_FILTER",
        0x0E01_0000,
        0x0E01_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_COMBAT_TABLE,
        "COMBAT_TABLE",
        0x3000_0000,
        0x3000_FFFF,
        Route::Portal,
        true,
    ),
    def(
        DB_TYPE_MUTATE_FILTER,
        "MUTATE_FILTER",
        0x3800_0000,
        0x3800_FFFF,
        Route::Portal,
        false,
    ),
    def(
        DB_TYPE_CONTRACT_TABLE,
        "CONTRACT_TABLE",
        0x0E00_001D,
        0x0E00_001D,
        Route::Portal,
        true,
    ),
];

/// Type id → registered `DBTypeDef`. Unknown ids (including 0) return `None`, the
/// spec's `INVALID_DBTypeDef` (all routing flags false) — never an error (§4).
pub fn get_type_def(type_id: u32) -> Option<&'static DbTypeDef> {
    GAME_TYPES
        .iter()
        .chain(ENGINE_TYPES.iter())
        .find(|d| d.type_id == type_id)
}

/// A registered type's inclusive DID range, off the table (item DP2: the one
/// spelling of e.g. UI_LAYOUT's `0x21000000..=0x21FFFFFF`). An unknown or
/// range-less type gives the empty range, which contains nothing.
#[allow(clippy::reversed_empty_ranges)]
pub fn range_of(type_id: u32) -> std::ops::RangeInclusive<u32> {
    match get_type_def(type_id) {
        Some(d) if !(d.base == 0 && d.top == 0) => d.base..=d.top,
        _ => 1..=0,
    }
}

/// `MasterDBMap::DivineType`: bare DID → type id by range lookup, game table first
/// (§3.2, §4). Range-less types (base == top == 0) never match; DIDs in no range —
/// gaps, cell DIDs above 0x0001FFFF, metadata DIDs — divine to 0 (undefined).
pub fn divine_type(id: DataId) -> u32 {
    let v = id.raw();
    GAME_TYPES
        .iter()
        .chain(ENGINE_TYPES.iter())
        .find(|d| !(d.base == 0 && d.top == 0) && d.base <= v && v <= d.top)
        .map_or(0, |d| d.type_id)
}

pub fn is_portal_type(type_id: u32) -> bool {
    get_type_def(type_id).is_some_and(|d| d.route == Route::Portal)
}

pub fn is_cell_type(type_id: u32) -> bool {
    get_type_def(type_id).is_some_and(|d| d.route == Route::Cell)
}

pub fn is_local_type(type_id: u32) -> bool {
    get_type_def(type_id).is_some_and(|d| d.route == Route::Local)
}

// --- §3.1 / §3.3: qualified ids, file identity, routing ------------------------------

/// `QualifiedDataID` (§3.1): a DID plus the DB_TYPE it should be treated as.
/// `type_id == 0` means "divine it from the DID".
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct QualifiedDataId {
    pub type_id: u32,
    pub id: DataId,
}

impl QualifiedDataId {
    pub const fn new(type_id: u32, id: DataId) -> Self {
        Self { type_id, id }
    }
    /// A bare DID: type divined from the value. Cell DIDs must never be passed bare (§4).
    pub const fn bare(id: DataId) -> Self {
        Self { type_id: 0, id }
    }
    /// The effective type id: the explicit one, or the divined one when 0.
    pub fn resolve_type(self) -> u32 {
        if self.type_id != 0 {
            self.type_id
        } else {
            divine_type(self.id)
        }
    }
}

/// `DATFILE_TYPE` (§3.1): a DAT header's `data_set_lm` value.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DatFileType {
    Undef = 0,
    Portal = 1,
    Cell = 2,
    Local = 3,
}

/// `DiskConBase::GetDatFileID` (§3.1): u64 file identity from the header fields.
pub fn dat_file_id(data_set: u32, data_subset: u32) -> u64 {
    (u64::from(data_set) << 32) | u64::from(data_subset)
}

/// The file kind a routable type's flag selects. `Portal` is the portal *pool*:
/// `client_portal.dat` plus the optional `client_highres.dat` side pool, separated
/// only by the §3.3 membership probe (`route_with_highres`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FileKind {
    Portal,
    Cell,
    Local,
}

/// `CLCache::m_DatFiles` slots (PDB enum `CLCache::DatFileIndex`, §3.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DatFileIndex {
    Portal = 0,
    Local = 1,
    Cell = 2,
    Highres = 3,
}

/// `CLCache::GetDiskController` without the highres probe (§3.3): which file kind
/// serves this request. `None` = unroutable (undivinable DID, or a type with no
/// routing flag). Flag order portal → cell → local is the code's order.
pub fn route(qdid: QualifiedDataId) -> Option<FileKind> {
    let ty = qdid.resolve_type();
    if is_portal_type(ty) {
        Some(FileKind::Portal)
    } else if is_cell_type(ty) {
        Some(FileKind::Cell)
    } else if is_local_type(ty) {
        Some(FileKind::Local)
    } else {
        None
    }
}

/// The full §3.3 decision: portal-flagged types probe highres membership first and
/// fall back to portal. `is_highres_member` is `DiskController::IsMember` on the
/// highres file — a directory lookup, not a range test; pass `|_| false` when
/// `client_highres.dat` is not loaded (the probe then simply fails, §3.3).
pub fn route_with_highres(
    qdid: QualifiedDataId,
    is_highres_member: impl FnOnce(DataId) -> bool,
) -> Option<DatFileIndex> {
    match route(qdid)? {
        FileKind::Portal => {
            if is_highres_member(qdid.id) {
                Some(DatFileIndex::Highres)
            } else {
                Some(DatFileIndex::Portal)
            }
        }
        FileKind::Cell => Some(DatFileIndex::Cell),
        FileKind::Local => Some(DatFileIndex::Local),
    }
}

// --- §3.4: cell DID coordinate algebra ----------------------------------------------

/// Cell DID = `(block_x << 8 | block_y) << 16 | selector`; block bytes 0x00..=0xFE.
pub const fn cell_block_x(id: DataId) -> u8 {
    (id.raw() >> 24) as u8
}

pub const fn cell_block_y(id: DataId) -> u8 {
    ((id.raw() >> 16) & 0xFF) as u8
}

pub const fn cell_selector(id: DataId) -> u16 {
    (id.raw() & 0xFFFF) as u16
}

pub const CELL_SELECTOR_LAND_BLOCK: u16 = 0xFFFF;
pub const CELL_SELECTOR_LBI: u16 = 0xFFFE;

/// The on-disk object a cell selector denotes, or the runtime-only outdoor cell ids.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CellKind {
    /// 0xFFFF — terrain (`DB_TYPE_LAND_BLOCK`).
    LandBlock,
    /// 0xFFFE — statics/buildings (`DB_TYPE_LBI`).
    LandBlockInfo,
    /// 0x0100..=0xFFFD — interior cells (`DB_TYPE_CELL`).
    EnvCell,
    /// 0x0001..=0x0040 — synthesized at runtime by `outdoor_cell_id`, never stored.
    OutdoorCell,
}

/// Classify a cell-space DID's selector. `None` for selectors outside every §3.4 set
/// (0x0000, 0x0041..=0x00FF).
pub fn cell_kind(id: DataId) -> Option<CellKind> {
    match cell_selector(id) {
        CELL_SELECTOR_LAND_BLOCK => Some(CellKind::LandBlock),
        CELL_SELECTOR_LBI => Some(CellKind::LandBlockInfo),
        0x0100..=0xFFFD => Some(CellKind::EnvCell),
        0x0001..=0x0040 => Some(CellKind::OutdoorCell),
        _ => None,
    }
}

/// `LandDefs::get_block_did` (§3.4): landcell coordinates (0..=0x7F7 each) → the
/// containing landblock's LandBlock DID. Block index pair is `(x/8, y/8)`.
pub const fn get_block_did(x: u32, y: u32) -> DataId {
    DataId::new((((x & !7) << 5) | (y >> 3)) << 16 | 0xFFFF)
}

/// `LandDefs::lcoord_to_gid`'s selector arithmetic (§3.4): landcell coordinates →
/// outdoor cell id 0x01..=0x40. Never stored in the cell DAT.
pub const fn outdoor_cell_id(x: u32, y: u32) -> u16 {
    ((x & 7) * 8 + (y & 7) + 1) as u16
}

/// `LandDefs::inbound_valid_cellid` (§3.4): accepts outdoor cells, EnvCells, and
/// LandBlock — not LBI (an LBI is not a cell).
pub fn inbound_valid_cellid(id: DataId) -> bool {
    matches!(
        cell_kind(id),
        Some(CellKind::OutdoorCell | CellKind::EnvCell | CellKind::LandBlock)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ledger currency is the type id; a duplicate registration would make lookups
    /// ambiguous where the originals used two distinct hashes.
    #[test]
    fn type_ids_are_unique_and_ranges_ordered() {
        let all: Vec<&DbTypeDef> = GAME_TYPES.iter().chain(ENGINE_TYPES.iter()).collect();
        for (i, a) in all.iter().enumerate() {
            assert!(
                all[i + 1..].iter().all(|b| b.type_id != a.type_id),
                "duplicate type id 0x{:X}",
                a.type_id
            );
            assert!(a.base <= a.top, "{}: base above top", a.name);
        }
    }

    /// No two *ranged* registrations overlap — which is also why game-first
    /// precedence is unobservable on retail tables (§4).
    #[test]
    fn ranges_are_disjoint() {
        let ranged: Vec<&DbTypeDef> = GAME_TYPES
            .iter()
            .chain(ENGINE_TYPES.iter())
            .filter(|d| !(d.base == 0 && d.top == 0))
            .collect();
        for (i, a) in ranged.iter().enumerate() {
            for b in &ranged[i + 1..] {
                assert!(
                    a.top < b.base || b.top < a.base,
                    "{} and {} overlap",
                    a.name,
                    b.name
                );
            }
        }
    }

    #[test]
    fn divine_hits_spec_examples() {
        // §4: 0x0000FFFF (LandBlock of block 0,0 by value) divines to WEENIE_DEF...
        assert_eq!(divine_type(DataId::new(0x0000_FFFF)), DB_TYPE_WEENIE_DEF);
        // ...and 0x0001FFFF+ divines to 0 (gap).
        assert_eq!(divine_type(DataId::new(0x0001_FFFF)), 0);
        // Game singles inside the 0x0E block, next to engine singles.
        assert_eq!(divine_type(DataId::new(0x0E00_0002)), DB_TYPE_CHAR_GEN);
        assert_eq!(
            divine_type(DataId::new(0x0E00_0007)),
            DB_TYPE_CHAT_POSE_TABLE
        );
        assert_eq!(
            divine_type(DataId::new(0x0E00_001D)),
            DB_TYPE_CONTRACT_TABLE
        );
        assert_eq!(divine_type(DataId::new(0x3000_0000)), DB_TYPE_COMBAT_TABLE);
        // Portal's own master map id (§3.2 DID_MAPPER note).
        assert_eq!(divine_type(DataId::new(0x2500_0000)), DB_TYPE_DID_MAPPER);
    }

    #[test]
    fn divine_respects_split_and_spanning_ranges() {
        // §4: high byte 0x40 splits at 0x1000; FONT_LOCAL is a *local* type.
        assert_eq!(divine_type(DataId::new(0x4000_0FFF)), DB_TYPE_FONT);
        assert_eq!(divine_type(DataId::new(0x4000_1000)), DB_TYPE_FONT_LOCAL);
        assert!(is_portal_type(DB_TYPE_FONT));
        assert!(is_local_type(DB_TYPE_FONT_LOCAL));
        // §4: RENDERSURFACE spans 0x06-0x07, STRING_TABLE spans 0x23-0x24.
        assert_eq!(divine_type(DataId::new(0x0600_0000)), DB_TYPE_RENDERSURFACE);
        assert_eq!(divine_type(DataId::new(0x07FF_FFFF)), DB_TYPE_RENDERSURFACE);
        assert_eq!(divine_type(DataId::new(0x2400_0000)), DB_TYPE_STRING_TABLE);
        assert!(is_local_type(DB_TYPE_STRING_TABLE));
    }

    #[test]
    fn divine_gaps_and_metadata_are_undefined() {
        // §3.2's example gaps, INVALID_DID, and the §3.5 metadata space.
        for v in [
            0u32,
            0x0101_0000,
            0x0B00_0000,
            0x0C00_0000,
            0x2800_0000,
            0x3500_0000,
            0x3A00_0000,
            0x4200_0000,
            0x8000_0000,
            DAT_FILE_DID_ITERATION_LIST,
        ] {
            assert_eq!(divine_type(DataId::new(v)), 0, "0x{v:08X} must not divine");
        }
        // Unknown type id → INVALID_DBTypeDef: all flags false, never an error (§4).
        assert!(get_type_def(0).is_none());
        assert!(!is_portal_type(0) && !is_cell_type(0) && !is_local_type(0));
    }

    #[test]
    fn routing_follows_flags() {
        // Bare portal and local DIDs route by divined type.
        assert_eq!(
            route(QualifiedDataId::bare(DataId::new(0x0100_0001))),
            Some(FileKind::Portal)
        );
        assert_eq!(
            route(QualifiedDataId::bare(DataId::new(0x2100_0000))),
            Some(FileKind::Local)
        );
        // Cell types reach the cell file only via an explicit QDID type (§3.4/§4)...
        let lb = DataId::new(0x0000_FFFF);
        assert_eq!(
            route(QualifiedDataId::new(DB_TYPE_LAND_BLOCK, lb)),
            Some(FileKind::Cell)
        );
        // ...the same DID bare divines to WEENIE_DEF, a portal-flagged type.
        assert_eq!(route(QualifiedDataId::bare(lb)), Some(FileKind::Portal));
        // Undivinable and unflagged types are unroutable.
        assert_eq!(route(QualifiedDataId::bare(DataId::new(0x4200_0000))), None);
        assert_eq!(
            route(QualifiedDataId::new(DB_TYPE_LBO, DataId::new(1))),
            None
        );
    }

    #[test]
    fn highres_probe_decides_the_portal_pool() {
        let q = QualifiedDataId::bare(DataId::new(0x0600_3797));
        assert_eq!(route_with_highres(q, |_| true), Some(DatFileIndex::Highres));
        assert_eq!(route_with_highres(q, |_| false), Some(DatFileIndex::Portal));
        // Cell and local never consult the probe.
        let c = QualifiedDataId::new(DB_TYPE_CELL, DataId::new(0x0001_0100));
        assert_eq!(route_with_highres(c, |_| true), Some(DatFileIndex::Cell));
    }

    #[test]
    fn file_identities_match_retail_values() {
        // §3.1 table.
        assert_eq!(dat_file_id(1, 0), 0x1_0000_0000);
        assert_eq!(dat_file_id(3, 1), 0x3_0000_0001);
        assert_eq!(dat_file_id(2, 1), 0x2_0000_0001);
        assert_eq!(dat_file_id(1, 0x6946_6948), 0x1_6946_6948);
    }

    #[test]
    fn cell_algebra_matches_spec() {
        // get_block_did over the coordinate corners: block (x/8, y/8), one byte each.
        assert_eq!(get_block_did(0, 0).raw(), 0x0000_FFFF);
        assert_eq!(get_block_did(0x7F7, 0x7F7).raw(), 0xFEFE_FFFF);
        assert_eq!(get_block_did(8, 0).raw(), 0x0100_FFFF);
        // Outdoor cell ids cover exactly 0x01..=0x40 over one block.
        assert_eq!(outdoor_cell_id(0, 0), 0x01);
        assert_eq!(outdoor_cell_id(7, 7), 0x40);
        // Selector classification and the split of a DID.
        let d = DataId::new(0xAB_CD_01_00);
        assert_eq!((cell_block_x(d), cell_block_y(d)), (0xAB, 0xCD));
        assert_eq!(cell_selector(d), 0x0100);
        assert_eq!(cell_kind(d), Some(CellKind::EnvCell));
        assert_eq!(
            cell_kind(DataId::new(0x0000_FFFE)),
            Some(CellKind::LandBlockInfo)
        );
        assert_eq!(cell_kind(DataId::new(0x0000_0041)), None);
        // inbound_valid_cellid: outdoor + EnvCell + LandBlock, not LBI (§3.4).
        assert!(inbound_valid_cellid(DataId::new(0x0000_FFFF)));
        assert!(inbound_valid_cellid(DataId::new(0x0000_0001)));
        assert!(!inbound_valid_cellid(DataId::new(0x0000_FFFE)));
        assert!(!inbound_valid_cellid(DataId::new(0x0000_0000)));
    }
}

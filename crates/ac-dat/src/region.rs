//! RegionDesc record: the single per-region descriptor — header, discarded
//! world-geometry constants, the 256-entry height lookup table, the game-time
//! calendar, and the mask-gated sky / sound / scene-type / terrain / misc
//! sections.
//!
//! Implemented from `specs/dat/region.md` (§ references below). Scope is
//! parsing the stored bytes to plain structs: no rendering, no scenery
//! instantiation, no day/night simulation, no sub-record loading.
//!
//! Callers hand `RegionDesc::parse` the container's stored bytes for the
//! record. It must be consumed **exactly** — short or surplus bytes are errors
//! (§3.3/§6). Format properties that shape this module's contract:
//! - **The record is one long sequential parse** (§4): nothing is
//!   offset-addressed, so even a single-field consumer parses every section in
//!   order. Do not hardcode offsets past the region name.
//! - **PStrings** are u16-length-prefixed (0xFFFF escapes to a u32 length),
//!   unterminated, zero-padded to a 4-byte boundary; a trailing NUL on the
//!   wire is stripped on load (§3.2). Region is the first string-bearing
//!   record type covered.
//! - **`version` must be 3**: the client hard-fails on anything else, and the
//!   layout below is only specced for v3 — any other version is a parse error.
//! - **The eight land constants are read and discarded by the client** (§4);
//!   they are stored here for verification but must never override the real
//!   constants.
//! - **The terrain section is mandatory-in-v3** — the client parses it
//!   unconditionally; only the write side's `pack_size` consults mask bit 0x4
//!   (§4). Mask bits actually gating sections: 0x10 sky, 0x1 sound, 0x2
//!   scenes, 0x200 misc.
//! - **The land-surface branch word must be 0 (TexMerge)**: the nonzero
//!   PalShift branch exists in the client but its wire format is unspecced and
//!   no retail data exercises it (§3.6/§5) — an unparseable tail, so a
//!   nonzero branch is a loud error, as for setup's frame hooks.
//! - **Sky wire order is objects-then-times** — the reverse of the client's
//!   member order (§4).
//! - **Three load-time index resolutions are bounds-unchecked in the client**
//!   (scene `stb_index`, terrain `scene_indices`, sky replacement
//!   `object_index`, §4). The parser stores them raw; the accessors here and
//!   the parity harness bounds-check.

use crate::cursor::{Cur, Short};
use ac_types::DataId;

/// §3.6: the sanctioned "none" for scene `stb_index` and terrain scene slots.
pub const SCENE_INDEX_NONE: u32 = 0xFFFF_FFFF;

// §3.3 item 8: the mask bits the read side consumes. Bit 0x4 (terrain) is
// write-side-only; bit 0x8 is set in retail but consumed by nothing (§4).
pub const PART_SOUND: u32 = 0x1;
pub const PART_SCENES: u32 = 0x2;
pub const PART_SKY: u32 = 0x10;
pub const PART_MISC: u32 = 0x200;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RegionError {
    #[error("record truncated: need {need} bytes at offset {off}, record is {have}")]
    Truncated {
        off: usize,
        need: usize,
        have: usize,
    },
    #[error(
        "parse consumed {consumed} of {have} bytes -- the record is consumed exactly (§3.3/§6)"
    )]
    Surplus { consumed: usize, have: usize },
    #[error("version {version}, the layout is specced for 3 only and the client hard-fails otherwise (§3.3)")]
    VersionUnsupported { version: u32 },
    #[error(
        "land-surface branch word {branch}: PalShift wire format is unspecced and \
         no retail data exercises it (§3.6/§5)"
    )]
    PalShiftUnsupported { branch: u32 },
    #[error("string at offset {off} is not UTF-8")]
    BadString { off: usize },
}

type Result<T> = std::result::Result<T, RegionError>;

impl From<Short> for RegionError {
    fn from(s: Short) -> Self {
        RegionError::Truncated {
            off: s.off,
            need: s.need,
            have: s.have,
        }
    }
}

/// §3.3 item 5: the eight on-wire world-geometry constants. **Dead on the
/// wire** — the client reads and discards them, using its own `.rdata` copies;
/// never let these override the real constants (§4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LandConstants {
    pub grid_side_x: u32,
    pub grid_side_y: u32,
    pub square_length: f32,
    pub cells_per_block_side: u32,
    pub verts_per_cell: u32,
    pub max_object_height: f32,
    pub sky_height: f32,
    pub road_width: f32,
}

/// §3.4: one time-of-day calendar entry.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeOfDay {
    /// Fraction of the day, ascending across the table, [0, 1).
    pub begin: f32,
    /// 0 or 1 in retail.
    pub is_night: i32,
    pub name: String,
}

/// §3.4: one season entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Season {
    /// Day of year the season begins.
    pub begin: i32,
    pub name: String,
}

/// §3.4: the calendar. The client recomputes `year_length` as
/// `day_length * days_per_year` — it is not on the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct GameTime {
    pub zero_time_of_year: f64,
    pub zero_year: i32,
    pub day_length: f32,
    pub days_per_year: i32,
    pub year_spec: String,
    pub times_of_day: Vec<TimeOfDay>,
    /// WeekDay entries carry only a name.
    pub week_days: Vec<String>,
    pub seasons: Vec<Season>,
}

/// §3.5: one sky object (36 wire bytes). `tex_velocity` has no z on the wire
/// (the client forces it to 0).
#[derive(Debug, Clone, PartialEq)]
pub struct SkyObject {
    pub begin_time: f32,
    pub end_time: f32,
    pub begin_angle: f32,
    pub end_angle: f32,
    pub tex_velocity: [f32; 2],
    /// GfxObj (0x01) or Setup (0x02) — divined by range, as for landblock
    /// statics (§3.5); `None` when the stored word is 0.
    pub default_gfx_object: Option<DataId>,
    /// PHYSICS_SCRIPT DID (0x33); `None` when 0.
    pub default_pes_object: Option<DataId>,
    pub properties: u32,
}

/// §3.5: one sky-object replacement (24 wire bytes).
#[derive(Debug, Clone, PartialEq)]
pub struct SkyObjectReplace {
    /// Index into the **enclosing day group's** sky-object list; the client
    /// resolves it with no bounds check (§4) — verifiers must.
    pub object_index: u32,
    /// `None` when the stored word is 0.
    pub gfx_obj_id: Option<DataId>,
    pub rotate: f32,
    pub transparent: f32,
    pub luminosity: f32,
    pub max_bright: f32,
}

/// §3.5: one sky time-of-day entry with its replacement list.
#[derive(Debug, Clone, PartialEq)]
pub struct SkyTimeOfDay {
    /// Fraction of the day, [0, 1).
    pub begin: f32,
    pub dir_bright: f32,
    pub dir_heading: f32,
    pub dir_pitch: f32,
    /// Color words: RGBA byte order is INFERRED, not decoded here (§3.5/§5).
    pub dir_color: u32,
    pub amb_bright: f32,
    pub amb_color: u32,
    pub min_world_fog: f32,
    pub max_world_fog: f32,
    pub world_fog_color: u32,
    pub world_fog: i32,
    pub replacements: Vec<SkyObjectReplace>,
}

/// §3.5: one day group. Wire order is objects **then** times — the reverse of
/// the client's member order (§4).
#[derive(Debug, Clone, PartialEq)]
pub struct DayGroup {
    pub chance_of_occur: f32,
    pub day_name: String,
    pub sky_objects: Vec<SkyObject>,
    pub sky_times: Vec<SkyTimeOfDay>,
}

/// §3.5: the sky section.
#[derive(Debug, Clone, PartialEq)]
pub struct SkyDesc {
    pub tick_size: f64,
    pub light_tick_size: f64,
    pub day_groups: Vec<DayGroup>,
}

/// §3.5: one ambient sound desc (20 wire bytes). `is_continuous` is not on
/// the wire — the client derives it as `base_chance == 0`.
#[derive(Debug, Clone, PartialEq)]
pub struct AmbientSound {
    pub sound_type: u32,
    pub volume: f32,
    pub base_chance: f32,
    pub min_rate: f32,
    pub max_rate: f32,
}

impl AmbientSound {
    /// §3.5: the client's derivation.
    pub fn is_continuous(&self) -> bool {
        self.base_chance == 0.0
    }
}

/// §3.5: one ambient sound-table entry.
#[derive(Debug, Clone, PartialEq)]
pub struct AmbientStb {
    /// Sound-table DID (0x20).
    pub stb_id: DataId,
    pub sounds: Vec<AmbientSound>,
}

/// §3.6: one scene type — an ambient-sound-table index and its Scene DIDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneType {
    /// Index into the sound-table array, `None` = 0xFFFFFFFF. Resolved
    /// unchecked by the client (§4) — verifiers bounds-check.
    pub stb_index: Option<u32>,
    /// Scene DIDs (0x12); may be empty.
    pub scenes: Vec<DataId>,
}

/// §3.6: one terrain type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerrainType {
    pub name: String,
    /// 0xAARRGGBB map color (value confirmed; use INFERRED, §3.6).
    pub color: u32,
    /// Raw indices into the scene-type table; [`SCENE_INDEX_NONE`] = null
    /// slot. Retail: exactly 32 per type, none null. Resolved unchecked by
    /// the client (§4) — use [`RegionDesc::scene_type_index`].
    pub scene_indices: Vec<u32>,
}

/// §3.6: one terrain alpha map — a corner/side/road code plus a
/// SurfaceTexture DID (code semantics are render-era, INFERRED).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlphaMap {
    pub code: u32,
    pub tex: DataId,
}

/// §3.6: one 40-byte TerrainTex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerrainTex {
    pub tex: DataId,
    pub tex_tiling: u32,
    pub max_vert_bright: u32,
    pub min_vert_bright: u32,
    pub max_vert_saturate: u32,
    pub min_vert_saturate: u32,
    pub max_vert_hue: u32,
    pub min_vert_hue: u32,
    pub detail_tex_tiling: u32,
    pub detail_tex: DataId,
}

/// §3.6: one TMTerrainDesc — a terrain type (0-32 in retail; 32 is the extra
/// entry unreachable from the corner-code path, §5) plus its texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmTerrainDesc {
    pub terrain_type: u32,
    pub tex: TerrainTex,
}

/// §3.6: the TexMerge land-surface data (the only branch retail exercises).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TexMerge {
    /// 1024 in retail (texture edge length, DERIVED).
    pub base_tex_size: u32,
    pub corner_maps: Vec<AlphaMap>,
    pub side_maps: Vec<AlphaMap>,
    pub road_maps: Vec<AlphaMap>,
    /// Looked up linearly by `terrain_type` with an entry-0 fallback (§3.6),
    /// so order beyond entry 0 is not load-bearing.
    pub terrain_tex: Vec<TmTerrainDesc>,
}

/// §3.8: the misc trailer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionMisc {
    pub version: u32,
    /// RenderSurface DID, resolves.
    pub game_map: DataId,
    /// RenderSurface DID, resolves.
    pub autotest_map: DataId,
    pub autotest_map_size: u32,
    /// Dangles in both retail portals; never prefetched — do not resolve
    /// eagerly (§4).
    pub clear_cell: DataId,
    /// Dangles likewise (§4).
    pub clear_monster: DataId,
}

/// §3.3: the whole record.
#[derive(Debug, Clone, PartialEq)]
pub struct RegionDesc {
    /// Leading u32; equals the record's DataId (§3.1).
    pub id: DataId,
    pub region_number: u32,
    /// Always 3 (the parser rejects anything else).
    pub version: u32,
    pub region_name: String,
    pub land_constants: LandConstants,
    /// **The** height lookup table: LandBlock height bytes index this array
    /// (`landblock.md` §3.4). 256 entries is structural, so any u8 index is
    /// in range.
    pub height_table: [f32; 256],
    pub game_time: GameTime,
    /// Raw mask; 0x21F in retail. Bit 0x8 is set but consumed by nothing (§4).
    pub parts_mask: u32,
    /// `Some` iff bit 0x10.
    pub sky: Option<SkyDesc>,
    /// `Some` iff bit 0x1.
    pub sounds: Option<Vec<AmbientStb>>,
    /// `Some` iff bit 0x2.
    pub scene_types: Option<Vec<SceneType>>,
    /// Parsed unconditionally — mandatory-in-v3 (§4).
    pub terrain: Vec<TerrainType>,
    /// Follows the terrain table unconditionally.
    pub land_surf: TexMerge,
    /// `Some` iff bit 0x200 (the client keeps defaults when clear).
    pub misc: Option<RegionMisc>,
}

impl RegionDesc {
    /// Parse the stored record (the container's bytes for it, §3.1). The
    /// record must be consumed exactly: short reads and surplus bytes are
    /// errors (§3.3/§6).
    pub fn parse(b: &[u8]) -> Result<Self> {
        let mut c = Cur { b, off: 0 };
        let id = DataId::new(c.u32()?);
        let region_number = c.u32()?;
        let version = c.u32()?;
        if version != 3 {
            return Err(RegionError::VersionUnsupported { version });
        }
        let region_name = pstring(&mut c)?;

        let land_constants = LandConstants {
            grid_side_x: c.u32()?,
            grid_side_y: c.u32()?,
            square_length: c.f32()?,
            cells_per_block_side: c.u32()?,
            verts_per_cell: c.u32()?,
            max_object_height: c.f32()?,
            sky_height: c.f32()?,
            road_width: c.f32()?,
        };

        let mut height_table = [0f32; 256];
        for h in &mut height_table {
            *h = c.f32()?;
        }

        let game_time = parse_game_time(&mut c)?;
        let parts_mask = c.u32()?;

        let sky = if parts_mask & PART_SKY != 0 {
            Some(parse_sky(&mut c)?)
        } else {
            None
        };
        let sounds = if parts_mask & PART_SOUND != 0 {
            let n = c.u32()? as usize;
            let mut v = Vec::with_capacity(n.min(c.left() / 8));
            for _ in 0..n {
                v.push(parse_stb(&mut c)?);
            }
            Some(v)
        } else {
            None
        };
        let scene_types = if parts_mask & PART_SCENES != 0 {
            let n = c.u32()? as usize;
            let mut v = Vec::with_capacity(n.min(c.left() / 8));
            for _ in 0..n {
                v.push(parse_scene_type(&mut c)?);
            }
            Some(v)
        } else {
            None
        };

        // §3.3/§4: the terrain table + land surface are not mask-gated on read.
        let n = c.u32()? as usize;
        let mut terrain = Vec::with_capacity(n.min(c.left() / 12));
        for _ in 0..n {
            terrain.push(parse_terrain_type(&mut c)?);
        }
        let land_surf = parse_land_surf(&mut c)?;

        let misc = if parts_mask & PART_MISC != 0 {
            Some(RegionMisc {
                version: c.u32()?,
                game_map: DataId::new(c.u32()?),
                autotest_map: DataId::new(c.u32()?),
                autotest_map_size: c.u32()?,
                clear_cell: DataId::new(c.u32()?),
                clear_monster: DataId::new(c.u32()?),
            })
        } else {
            None
        };

        if c.off != b.len() {
            return Err(RegionError::Surplus {
                consumed: c.off,
                have: b.len(),
            });
        }
        Ok(Self {
            id,
            region_number,
            version,
            region_name,
            land_constants,
            height_table,
            game_time,
            parts_mask,
            sky,
            sounds,
            scene_types,
            terrain,
            land_surf,
            misc,
        })
    }

    /// §3.7: a terrain type's scene-slot count; out of range → 0, mirroring
    /// the client's only gate.
    pub fn num_scene_types(&self, terrain_type: usize) -> usize {
        self.terrain
            .get(terrain_type)
            .map_or(0, |t| t.scene_indices.len())
    }

    /// §3.7: the scene-type table index selected by a terrain word's
    /// (terrain_type, scene_slot). `None` when either index is out of range
    /// or the slot is null — the client silently generates no scenery in
    /// those cases (§4), never a wild read like the unchecked original.
    pub fn scene_type_index(&self, terrain_type: usize, scene_slot: usize) -> Option<u32> {
        let idx = *self
            .terrain
            .get(terrain_type)?
            .scene_indices
            .get(scene_slot)?;
        (idx != SCENE_INDEX_NONE).then_some(idx)
    }

    /// §3.7's `CRegionDesc::SceneCount`: how many Scene DIDs the scene type a
    /// terrain word selects holds. `0` for every case
    /// [`RegionDesc::scene_type_index`] answers `None` for, and for a scene
    /// type whose list is empty — `world/scenery.md` §3.3 step 2 stops on
    /// zero either way, so the three "no scenery here" reasons are one answer.
    pub fn scene_count(&self, terrain_type: usize, scene_slot: usize) -> usize {
        self.scene_type_at(terrain_type, scene_slot)
            .map_or(0, |t| t.scenes.len())
    }

    /// §3.7's `CRegionDesc::GetScene`: the `index`-th Scene DID of the scene
    /// type a terrain word selects. `None` is `INVALID_DID` — `scenery.md`
    /// §3.3 step 4's "nothing here".
    pub fn scene_did(
        &self,
        terrain_type: usize,
        scene_slot: usize,
        index: usize,
    ) -> Option<DataId> {
        self.scene_type_at(terrain_type, scene_slot)?
            .scenes
            .get(index)
            .copied()
    }

    /// The scene type a `(terrain_type, scene_slot)` pair resolves to, through
    /// [`RegionDesc::scene_type_index`]'s gates and one more the client has by
    /// construction and a parsed record does not: the index must be inside the
    /// scene-type table. A record with no scene-type part at all (the mask bit
    /// is optional, §3.6) has no scene types, so every lookup is `None`.
    fn scene_type_at(&self, terrain_type: usize, scene_slot: usize) -> Option<&SceneType> {
        let idx = self.scene_type_index(terrain_type, scene_slot)?;
        self.scene_types.as_ref()?.get(idx as usize)
    }
}

/// §3.2: u16 length (0xFFFF escapes to a u32 length), raw bytes, one trailing
/// NUL stripped, zero-pad to the next 4-byte boundary. Records start
/// 4-aligned, so aligning the offset equals the client's pointer alignment.
fn pstring(c: &mut Cur) -> Result<String> {
    let short = c.u16()?;
    let len = if short == 0xFFFF {
        c.u32()? as usize
    } else {
        short as usize
    };
    let mut bytes = c.take(len)?;
    if bytes.last() == Some(&0) {
        bytes = &bytes[..len - 1];
    }
    // An 8-bit `PString`, widened as CP-1252 (`dat/stringtable.md` §3.6, item TX2).
    let s = ac_types::cp1252::decode(bytes).into_owned();
    let pad = (4 - c.off % 4) % 4;
    c.take(pad)?;
    Ok(s)
}

/// §3.4: calendar head, then three counted lists.
fn parse_game_time(c: &mut Cur) -> Result<GameTime> {
    let zero_time_of_year = f64::from_bits(u64::from(c.u32()?) | (u64::from(c.u32()?) << 32));
    let zero_year = c.u32()? as i32;
    let day_length = c.f32()?;
    let days_per_year = c.u32()? as i32;
    let year_spec = pstring(c)?;

    let n = c.u32()? as usize;
    let mut times_of_day = Vec::with_capacity(n.min(c.left() / 12));
    for _ in 0..n {
        times_of_day.push(TimeOfDay {
            begin: c.f32()?,
            is_night: c.u32()? as i32,
            name: pstring(c)?,
        });
    }
    let n = c.u32()? as usize;
    let mut week_days = Vec::with_capacity(n.min(c.left() / 4));
    for _ in 0..n {
        week_days.push(pstring(c)?);
    }
    let n = c.u32()? as usize;
    let mut seasons = Vec::with_capacity(n.min(c.left() / 8));
    for _ in 0..n {
        seasons.push(Season {
            begin: c.u32()? as i32,
            name: pstring(c)?,
        });
    }
    Ok(GameTime {
        zero_time_of_year,
        zero_year,
        day_length,
        days_per_year,
        year_spec,
        times_of_day,
        week_days,
        seasons,
    })
}

/// §3.5: doubles, count, day groups (objects then times per group).
fn parse_sky(c: &mut Cur) -> Result<SkyDesc> {
    let tick_size = f64::from_bits(u64::from(c.u32()?) | (u64::from(c.u32()?) << 32));
    let light_tick_size = f64::from_bits(u64::from(c.u32()?) | (u64::from(c.u32()?) << 32));
    let n = c.u32()? as usize;
    let mut day_groups = Vec::with_capacity(n.min(c.left() / 16));
    for _ in 0..n {
        let chance_of_occur = c.f32()?;
        let day_name = pstring(c)?;
        let n = c.u32()? as usize;
        let mut sky_objects = Vec::with_capacity(n.min(c.left() / 36));
        for _ in 0..n {
            sky_objects.push(SkyObject {
                begin_time: c.f32()?,
                end_time: c.f32()?,
                begin_angle: c.f32()?,
                end_angle: c.f32()?,
                tex_velocity: [c.f32()?, c.f32()?],
                default_gfx_object: opt_did(c.u32()?),
                default_pes_object: opt_did(c.u32()?),
                properties: c.u32()?,
            });
        }
        let n = c.u32()? as usize;
        let mut sky_times = Vec::with_capacity(n.min(c.left() / 48));
        for _ in 0..n {
            sky_times.push(parse_sky_time(c)?);
        }
        day_groups.push(DayGroup {
            chance_of_occur,
            day_name,
            sky_objects,
            sky_times,
        });
    }
    Ok(SkyDesc {
        tick_size,
        light_tick_size,
        day_groups,
    })
}

fn parse_sky_time(c: &mut Cur) -> Result<SkyTimeOfDay> {
    let begin = c.f32()?;
    let dir_bright = c.f32()?;
    let dir_heading = c.f32()?;
    let dir_pitch = c.f32()?;
    let dir_color = c.u32()?;
    let amb_bright = c.f32()?;
    let amb_color = c.u32()?;
    let min_world_fog = c.f32()?;
    let max_world_fog = c.f32()?;
    let world_fog_color = c.u32()?;
    let world_fog = c.u32()? as i32;
    let n = c.u32()? as usize;
    let mut replacements = Vec::with_capacity(n.min(c.left() / 24));
    for _ in 0..n {
        replacements.push(SkyObjectReplace {
            object_index: c.u32()?,
            gfx_obj_id: opt_did(c.u32()?),
            rotate: c.f32()?,
            transparent: c.f32()?,
            luminosity: c.f32()?,
            max_bright: c.f32()?,
        });
    }
    Ok(SkyTimeOfDay {
        begin,
        dir_bright,
        dir_heading,
        dir_pitch,
        dir_color,
        amb_bright,
        amb_color,
        min_world_fog,
        max_world_fog,
        world_fog_color,
        world_fog,
        replacements,
    })
}

/// §3.5: sound-table DID + counted 20-byte sound descs.
fn parse_stb(c: &mut Cur) -> Result<AmbientStb> {
    let stb_id = DataId::new(c.u32()?);
    let n = c.u32()? as usize;
    let mut sounds = Vec::with_capacity(n.min(c.left() / 20));
    for _ in 0..n {
        sounds.push(AmbientSound {
            sound_type: c.u32()?,
            volume: c.f32()?,
            base_chance: c.f32()?,
            min_rate: c.f32()?,
            max_rate: c.f32()?,
        });
    }
    Ok(AmbientStb { stb_id, sounds })
}

/// §3.6: stb_index (0xFFFFFFFF = none) + counted Scene DIDs.
fn parse_scene_type(c: &mut Cur) -> Result<SceneType> {
    let raw = c.u32()?;
    let stb_index = (raw != SCENE_INDEX_NONE).then_some(raw);
    let n = c.u32()? as usize;
    let mut scenes = Vec::with_capacity(n.min(c.left() / 4));
    for _ in 0..n {
        scenes.push(DataId::new(c.u32()?));
    }
    Ok(SceneType { stb_index, scenes })
}

/// §3.6: name, color, counted scene-slot indices (kept raw).
fn parse_terrain_type(c: &mut Cur) -> Result<TerrainType> {
    let name = pstring(c)?;
    let color = c.u32()?;
    let n = c.u32()? as usize;
    let mut scene_indices = Vec::with_capacity(n.min(c.left() / 4));
    for _ in 0..n {
        scene_indices.push(c.u32()?);
    }
    Ok(TerrainType {
        name,
        color,
        scene_indices,
    })
}

/// §3.6: branch word (0 = TexMerge, else the unspecced PalShift — a loud
/// error), then the TexMerge tables.
fn parse_land_surf(c: &mut Cur) -> Result<TexMerge> {
    let branch = c.u32()?;
    if branch != 0 {
        return Err(RegionError::PalShiftUnsupported { branch });
    }
    let base_tex_size = c.u32()?;
    let corner_maps = parse_alpha_maps(c)?;
    let side_maps = parse_alpha_maps(c)?;
    let road_maps = parse_alpha_maps(c)?;
    let n = c.u32()? as usize;
    let mut terrain_tex = Vec::with_capacity(n.min(c.left() / 44));
    for _ in 0..n {
        terrain_tex.push(TmTerrainDesc {
            terrain_type: c.u32()?,
            tex: TerrainTex {
                tex: DataId::new(c.u32()?),
                tex_tiling: c.u32()?,
                max_vert_bright: c.u32()?,
                min_vert_bright: c.u32()?,
                max_vert_saturate: c.u32()?,
                min_vert_saturate: c.u32()?,
                max_vert_hue: c.u32()?,
                min_vert_hue: c.u32()?,
                detail_tex_tiling: c.u32()?,
                detail_tex: DataId::new(c.u32()?),
            },
        });
    }
    Ok(TexMerge {
        base_tex_size,
        corner_maps,
        side_maps,
        road_maps,
        terrain_tex,
    })
}

fn parse_alpha_maps(c: &mut Cur) -> Result<Vec<AlphaMap>> {
    let n = c.u32()? as usize;
    let mut v = Vec::with_capacity(n.min(c.left() / 8));
    for _ in 0..n {
        v.push(AlphaMap {
            code: c.u32()?,
            tex: DataId::new(c.u32()?),
        });
    }
    Ok(v)
}

fn opt_did(raw: u32) -> Option<DataId> {
    (raw != 0).then(|| DataId::new(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- builders: synthetic records assembled purely from the spec's layout
    // claims (§3.2-§3.8). Nothing here comes from retail data.

    fn w(b: &mut Vec<u8>, v: u32) {
        b.extend_from_slice(&v.to_le_bytes());
    }

    fn f(b: &mut Vec<u8>, v: f32) {
        b.extend_from_slice(&v.to_le_bytes());
    }

    fn d(b: &mut Vec<u8>, v: f64) {
        b.extend_from_slice(&v.to_le_bytes());
    }

    /// §3.2: length-prefixed, unterminated, zero-padded to 4.
    fn ps(b: &mut Vec<u8>, s: &str) {
        b.extend_from_slice(&(s.len() as u16).to_le_bytes());
        b.extend_from_slice(s.as_bytes());
        while b.len() % 4 != 0 {
            b.push(0);
        }
    }

    /// A minimal synthetic record: parts_mask selects nothing, so only the
    /// mandatory sections (head, heights, calendar, terrain, TexMerge) exist.
    /// Terrain has one type with two slots (one null) to exercise §3.7.
    fn minimal_record(parts_mask: u32) -> Vec<u8> {
        let mut b = Vec::new();
        w(&mut b, 0x1300_0000);
        w(&mut b, 1); // region_number
        w(&mut b, 3); // version
        ps(&mut b, "Sun"); // 3-byte name -> 3 pad bytes (§3.2)
        for v in [255u32, 255] {
            w(&mut b, v);
        }
        f(&mut b, 24.0);
        for v in [8u32, 1] {
            w(&mut b, v);
        }
        for v in [200.0f32, 1000.0, 5.0] {
            f(&mut b, v);
        }
        for i in 0..256 {
            f(&mut b, i as f32); // height table
        }
        // GameTime: head + three empty lists.
        d(&mut b, 3600.0);
        w(&mut b, 10);
        f(&mut b, 7620.0);
        w(&mut b, 360);
        ps(&mut b, "P.Y.");
        for _ in 0..3 {
            w(&mut b, 0);
        }
        w(&mut b, parts_mask);
        // Terrain table: unconditional.
        w(&mut b, 1); // one terrain type
        ps(&mut b, "BarrenRock");
        w(&mut b, 0xFF64_9664); // color
        w(&mut b, 2); // two slots
        w(&mut b, 0); // slot 0 -> scene type 0
        w(&mut b, SCENE_INDEX_NONE); // slot 1: null
                                     // LandSurf: branch 0 = TexMerge, everything empty.
        w(&mut b, 0);
        w(&mut b, 1024); // base_tex_size
        for _ in 0..4 {
            w(&mut b, 0); // corner/side/road/terrain-tex counts
        }
        b
    }

    #[test]
    fn minimal_record_parses_field_exact() {
        let r = RegionDesc::parse(&minimal_record(0)).unwrap();
        assert_eq!(r.id, DataId::new(0x1300_0000));
        assert_eq!(r.region_number, 1);
        assert_eq!(r.version, 3);
        assert_eq!(r.region_name, "Sun");
        let c = r.land_constants;
        assert_eq!(
            (c.grid_side_x, c.square_length, c.sky_height, c.road_width),
            (255, 24.0, 1000.0, 5.0)
        );
        assert_eq!(r.height_table[0], 0.0);
        assert_eq!(r.height_table[255], 255.0);
        assert_eq!(r.game_time.year_spec, "P.Y.");
        assert!(r.game_time.times_of_day.is_empty());
        assert_eq!(r.parts_mask, 0);
        // Mask 0: gated sections absent, terrain + TexMerge still parsed (§4).
        assert!(r.sky.is_none() && r.sounds.is_none() && r.scene_types.is_none());
        assert!(r.misc.is_none());
        assert_eq!(r.terrain.len(), 1);
        assert_eq!(r.terrain[0].name, "BarrenRock");
        assert_eq!(r.terrain[0].scene_indices, vec![0, SCENE_INDEX_NONE]);
        assert_eq!(r.land_surf.base_tex_size, 1024);
        assert!(r.land_surf.terrain_tex.is_empty());
    }

    #[test]
    fn scene_selection_mirrors_the_client_gates() {
        // §3.7: in-range slot -> Some; null slot, slot past the count, and
        // terrain past the table -> None (silently no scenery, never a wild
        // read).
        let r = RegionDesc::parse(&minimal_record(0)).unwrap();
        assert_eq!(r.num_scene_types(0), 2);
        assert_eq!(r.num_scene_types(1), 0); // out-of-range terrain
        assert_eq!(r.scene_type_index(0, 0), Some(0));
        assert_eq!(r.scene_type_index(0, 1), None); // null slot
        assert_eq!(r.scene_type_index(0, 2), None); // slot past the count
        assert_eq!(r.scene_type_index(9, 0), None); // terrain past the table
    }

    /// A record built with the scene-type table (`scene_selection_with_scenes`
    /// below) and one built without it must give the SAME answer to
    /// `scene_count` for a slot whose index resolves: zero. §3.7's three "no
    /// scenery here" reasons — no table, a null slot, a slot past the count —
    /// are one answer to the generator, which stops on `count == 0`.
    #[test]
    fn a_record_with_no_scene_table_counts_zero_even_for_a_resolving_slot() {
        let r = RegionDesc::parse(&minimal_record(0)).unwrap();
        assert_eq!(r.scene_type_index(0, 0), Some(0), "the slot resolves");
        assert_eq!(r.scene_count(0, 0), 0, "but there is no table behind it");
        assert_eq!(r.scene_did(0, 0, 0), None);
    }

    #[test]
    fn scene_count_and_scene_did_walk_the_two_level_table() {
        // The same record `scene_type_wire_order` builds: one scene type at
        // index 0 holding two Scene DIDs, and terrain slot 0 pointing at it.
        let mut b = Vec::new();
        let full = minimal_record(PART_SCENES);
        let terrain_off = full.len() - 56;
        b.extend_from_slice(&full[..terrain_off]);
        w(&mut b, 1);
        w(&mut b, SCENE_INDEX_NONE);
        w(&mut b, 2);
        w(&mut b, 0x1200_0001);
        w(&mut b, 0x1200_0002);
        b.extend_from_slice(&full[terrain_off..]);
        let r = RegionDesc::parse(&b).unwrap();

        assert_eq!(r.scene_count(0, 0), 2);
        assert_eq!(r.scene_did(0, 0, 0), Some(DataId::new(0x1200_0001)));
        assert_eq!(r.scene_did(0, 0, 1), Some(DataId::new(0x1200_0002)));
        // Past the end is INVALID_DID, not a wrap or a panic — §3.3 step 4's
        // "nothing here". The `index >= count` clamp upstream is what keeps
        // the generator off this path; that it is total anyway is the belt.
        assert_eq!(r.scene_did(0, 0, 2), None);
        // The null slot and the out-of-range terrain still answer zero.
        assert_eq!(r.scene_count(0, 1), 0);
        assert_eq!(r.scene_count(9, 0), 0);
        assert_eq!(r.scene_did(0, 1, 0), None);
    }

    #[test]
    fn version_gate_is_a_parse_error() {
        // §3.3: the client hard-fails on version != 3; the layout beyond is
        // only specced for v3.
        let mut b = minimal_record(0);
        b[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            RegionDesc::parse(&b),
            Err(RegionError::VersionUnsupported { version: 2 })
        );
    }

    #[test]
    fn palshift_branch_is_a_parse_error() {
        // §3.6/§5: nonzero branch word = PalShift, wire format unspecced.
        let mut b = minimal_record(0);
        let branch_off = b.len() - 24; // branch + base + 4 counts from the end
        assert_eq!(&b[branch_off..branch_off + 4], &[0, 0, 0, 0]);
        b[branch_off..branch_off + 4].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            RegionDesc::parse(&b),
            Err(RegionError::PalShiftUnsupported { branch: 1 })
        );
    }

    #[test]
    fn record_is_consumed_exactly() {
        let mut b = minimal_record(0);
        let want = b.len();
        b.push(0);
        assert_eq!(
            RegionDesc::parse(&b),
            Err(RegionError::Surplus {
                consumed: want,
                have: want + 1
            })
        );
        let b = minimal_record(0);
        assert!(matches!(
            RegionDesc::parse(&b[..b.len() - 2]), // mid-count
            Err(RegionError::Truncated { .. })
        ));
        assert!(matches!(
            RegionDesc::parse(&b[..100]), // mid-height-table
            Err(RegionError::Truncated { .. })
        ));
    }

    #[test]
    fn pstring_pads_to_four_and_escapes_long_lengths() {
        // §3.2: "Sun" = 2 + 3 = 5 bytes -> 3 zero pad bytes; the field after
        // the name only lands correctly if the pad is consumed.
        let r = RegionDesc::parse(&minimal_record(0)).unwrap();
        assert_eq!(r.land_constants.grid_side_x, 255);
        // The 0xFFFF -> u32 escape (untested by retail data, DERIVED §3.2).
        let mut c = Vec::new();
        c.extend_from_slice(&0xFFFFu16.to_le_bytes());
        c.extend_from_slice(&5u32.to_le_bytes());
        c.extend_from_slice(b"hello");
        c.push(0); // pad: 2 + 4 + 5 = 11 -> 1 byte to reach 12
        let mut cur = Cur { b: &c, off: 0 };
        assert_eq!(pstring(&mut cur).unwrap(), "hello");
        assert_eq!(cur.off, 12);
    }

    #[test]
    fn pstring_strips_one_trailing_nul() {
        // §3.2: a wire string whose last byte is NUL has it stripped on load.
        let mut c = Vec::new();
        c.extend_from_slice(&3u16.to_le_bytes());
        c.extend_from_slice(b"Ab\0");
        c.extend_from_slice(&[0, 0, 0]); // pad 5 -> 8
        let mut cur = Cur { b: &c, off: 0 };
        assert_eq!(pstring(&mut cur).unwrap(), "Ab");
        assert_eq!(cur.off, 8);
    }

    #[test]
    fn mask_bits_gate_their_sections() {
        // §3.3 #8: 0x200 appends the six-word misc trailer and nothing else.
        let mut b = minimal_record(PART_MISC);
        for v in [1u32, 0x0600_127D, 0x0600_0261, 4, 0x0100_0FDE, 0x0100_1612] {
            w(&mut b, v);
        }
        let r = RegionDesc::parse(&b).unwrap();
        let m = r.misc.unwrap();
        assert_eq!(m.game_map, DataId::new(0x0600_127D));
        assert_eq!(m.clear_monster, DataId::new(0x0100_1612));

        // 0x2 inserts the scene-type table *before* the terrain section.
        let mut b = Vec::new();
        let full = minimal_record(PART_SCENES);
        let terrain_off = full.len() - 56; // 24-byte TexMerge tail + 32-byte terrain table
        b.extend_from_slice(&full[..terrain_off]);
        w(&mut b, 1); // one scene type
        w(&mut b, SCENE_INDEX_NONE); // stb_index: none
        w(&mut b, 2); // two scenes
        w(&mut b, 0x1200_0001);
        w(&mut b, 0x1200_0002);
        b.extend_from_slice(&full[terrain_off..]);
        let r = RegionDesc::parse(&b).unwrap();
        let [st] = &r.scene_types.unwrap()[..] else {
            panic!("one scene type")
        };
        assert_eq!(st.stb_index, None);
        assert_eq!(
            st.scenes,
            vec![DataId::new(0x1200_0001), DataId::new(0x1200_0002)]
        );
        assert_eq!(r.terrain.len(), 1); // terrain still lands after
    }

    #[test]
    fn sky_wire_order_is_objects_then_times() {
        // §4: a group with 1 object and 1 time (with 1 replacement) only
        // closes in objects-then-times order — the object is 36 bytes, the
        // time 48+24, so swapping them desyncs everything after.
        let mut b = Vec::new();
        let full = minimal_record(PART_SKY);
        let terrain_off = full.len() - 56; // 24-byte TexMerge tail + 32-byte terrain table
        b.extend_from_slice(&full[..terrain_off]);
        d(&mut b, 0.8);
        d(&mut b, 15.0);
        w(&mut b, 1); // one day group
        f(&mut b, 1.0); // chance
        ps(&mut b, "ClearDay"); // 2 + 8, aligned
        w(&mut b, 1); // one object
        for v in [0.0f32, 1.0, 0.0, 180.0, 0.25, 0.0] {
            f(&mut b, v);
        }
        w(&mut b, 0x0100_0042); // default_gfx_object
        w(&mut b, 0); // default_pes_object: none
        w(&mut b, 0x8000_0000); // properties
        w(&mut b, 1); // one time
        for v in [0.5f32, 1.0, 90.0, 45.0] {
            f(&mut b, v);
        }
        w(&mut b, 0xFFFF_FFFF); // dir_color
        f(&mut b, 0.6);
        w(&mut b, 0xFF80_8080); // amb_color
        f(&mut b, 0.1);
        f(&mut b, 0.9);
        w(&mut b, 0xFFC0_C0C0); // fog color
        w(&mut b, 1); // world_fog
        w(&mut b, 1); // one replacement
        w(&mut b, 0); // object_index
        w(&mut b, 0x0100_0043);
        for v in [0.0f32, 0.5, 1.0, 1.0] {
            f(&mut b, v);
        }
        b.extend_from_slice(&full[terrain_off..]);
        let r = RegionDesc::parse(&b).unwrap();
        let sky = r.sky.unwrap();
        assert_eq!((sky.tick_size, sky.light_tick_size), (0.8, 15.0));
        let [grp] = &sky.day_groups[..] else {
            panic!("one group")
        };
        assert_eq!(grp.day_name, "ClearDay");
        let [o] = &grp.sky_objects[..] else {
            panic!("one object")
        };
        assert_eq!(o.default_gfx_object, Some(DataId::new(0x0100_0042)));
        assert_eq!(o.default_pes_object, None); // 0 reads as none
        assert_eq!(o.tex_velocity, [0.25, 0.0]);
        let [t] = &grp.sky_times[..] else {
            panic!("one time")
        };
        assert_eq!(t.begin, 0.5);
        assert_eq!(t.world_fog, 1);
        let [rep] = &t.replacements[..] else {
            panic!("one replacement")
        };
        assert_eq!(rep.object_index, 0);
        assert_eq!(rep.gfx_obj_id, Some(DataId::new(0x0100_0043)));
    }

    #[test]
    fn sound_section_and_is_continuous() {
        let mut b = Vec::new();
        let full = minimal_record(PART_SOUND);
        let terrain_off = full.len() - 56; // 24-byte TexMerge tail + 32-byte terrain table
        b.extend_from_slice(&full[..terrain_off]);
        w(&mut b, 1); // one STB
        w(&mut b, 0x2000_0005);
        w(&mut b, 2); // two sounds
        for (ty, chance) in [(7u32, 0.0f32), (8, 0.3)] {
            w(&mut b, ty);
            f(&mut b, 1.0); // volume
            f(&mut b, chance);
            f(&mut b, 10.0); // min_rate
            f(&mut b, 60.0); // max_rate
        }
        b.extend_from_slice(&full[terrain_off..]);
        let r = RegionDesc::parse(&b).unwrap();
        let [stb] = &r.sounds.unwrap()[..] else {
            panic!("one stb")
        };
        assert_eq!(stb.stb_id, DataId::new(0x2000_0005));
        // §3.5: is_continuous is derived from base_chance == 0, not stored.
        assert!(stb.sounds[0].is_continuous());
        assert!(!stb.sounds[1].is_continuous());
    }

    #[test]
    fn terrain_tex_entries_are_44_bytes() {
        // §3.6: u32 terrain_type + 40-byte TerrainTex; a synthetic entry must
        // land its detail DID in the last word.
        let mut b = minimal_record(0);
        let count_off = b.len() - 4;
        b[count_off..].copy_from_slice(&1u32.to_le_bytes());
        w(&mut b, 32); // the extra type retail carries (§3.6/§5)
        w(&mut b, 0x0500_0001); // tex
        for v in [1u32, 255, 0, 255, 0, 255, 0, 8] {
            w(&mut b, v);
        }
        w(&mut b, 0x0500_0002); // detail tex
        let r = RegionDesc::parse(&b).unwrap();
        let [t] = &r.land_surf.terrain_tex[..] else {
            panic!("one desc")
        };
        assert_eq!(t.terrain_type, 32);
        assert_eq!(t.tex.tex, DataId::new(0x0500_0001));
        assert_eq!(t.tex.detail_tex_tiling, 8);
        assert_eq!(t.tex.detail_tex, DataId::new(0x0500_0002));
    }
}

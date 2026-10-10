//! The per-cell terrain surface, SELECTED: `specs/world/cells.md` §3.5.1,
//! §3.5.2 (the key), §3.5.4 (the layer list), §3.5.5 (`GetTerrain` /
//! `FindTerrainAlpha`) and §3.5.6 (`GetRoadCode` / `FindRoadAlpha`), over the
//! region record's TexMerge tables (`specs/dat/region.md` §3.6).
//!
//! What this module answers is the *recipe* for one cell code word — the base
//! `TerrainTex`, then the ≤ 3 terrain alpha layers, then the ≤ 2 road layers,
//! each with its alpha map and the quarter-turn it is baked at. The pixels are
//! `ac_render::texmerge` (§3.5.3, §3.5.7): this crate reads DAT tables and
//! holds no image. A recipe is a function of the code word and the region
//! alone, which is exactly why retail caches the baked surface on the code
//! word (§3.5.2) and why the client keys its surface cache the same way.
//!
//! Corner order throughout: `0 SW, 1 SE, 2 NE, 3 NW`, counter-clockwise, and
//! corner `i` is bit `i` of every alpha code (§3.5.1).

use ac_dat::region::{AlphaMap, TerrainTex};
use ac_dat::RegionDesc;
use ac_types::DataId;
use thiserror::Error;

/// §3.5.4 step 2 / `region.md` §3.6: the road surface is the `TerrainTex`
/// entry with `terrain_type` 32 — unreachable from a 5-bit corner type, read
/// by `FillTempTexBuffer`'s literal `GetTerrainTex(32)` and nothing else.
pub const ROAD_TERRAIN_TYPE: u32 = 32;

/// §3.5.5: the position-hash constants — `seed = code · 0x523AA99E − 0x51C9E74A`
/// (mod 2³², over the CELL CODE).
pub const POSITION_HASH_MUL: u32 = 0x523A_A99E;
pub const POSITION_HASH_SUB: u32 = 0x51C9_E74A;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TexMergeError {
    /// §3.5.4: `GetTerrainTex` searches the list and falls back to entry 0,
    /// so an EMPTY list has nothing to fall back to.
    #[error("the region's TexMerge terrain-tex table is empty")]
    EmptyTerrainTable,
    /// §3.5.4 step 5: *"a `FindTerrainAlpha` miss aborts the whole surface"*.
    /// Never on retail data (§3.5.5: every corner map is `tcode` 8 and the
    /// side map `tcode` 9, so every code the selection produces is reachable);
    /// the client turns the abort into an error rather than drawing an
    /// untextured cell (the map row says so).
    #[error("no terrain alpha map rotates onto code {acode} for cell code 0x{code:08X} (§3.5.5)")]
    TerrainAlphaMiss { code: u32, acode: u32 },
}

/// A quarter-turn count, `ROT_0 … ROT_270` (§3.5.5). One quarter turn moves
/// every corner one step `SW→SE→NE→NW` — the alpha bitmap turns
/// counter-clockwise in the cell's own (u east, v south) frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rot {
    Rot0 = 0,
    Rot90 = 1,
    Rot180 = 2,
    Rot270 = 3,
}

impl Rot {
    pub const ALL: [Rot; 4] = [Rot::Rot0, Rot::Rot90, Rot::Rot180, Rot::Rot270];
    /// Quarter turns, 0..4.
    pub fn quarter_turns(self) -> u32 {
        self as u32
    }
}

/// §3.5.1: the rotation-invariant cell descriptor (ROT_0 form).
///
/// `divisor` is the block's LOD divisor (`side_cell_count = 8 / divisor`,
/// `cells.md` §3.7/§3.8): the scale nibble is **1 when the divisor is 1, else
/// 4** — it names the LOD of the baked surface (§3.5.3) and separates the
/// cache entries of a full-detail and a reduced-detail cell that share
/// terrain (§3.5.2).
pub fn cell_code(types: [u8; 4], roads: [u8; 4], divisor: u32) -> u32 {
    let scale: u32 = if divisor == 1 { 1 } else { 4 };
    let road_packed =
        ((roads[0] as u32 * 4 + roads[1] as u32) * 4 + roads[2] as u32) * 4 + roads[3] as u32;
    (scale << 28)
        | (road_packed << 20)
        | ((types[0] as u32) << 15)
        | ((types[1] as u32) << 10)
        | ((types[2] as u32) << 5)
        | types[3] as u32
}

/// The four corner terrain types back out of a code word (bits 15/10/5/0,
/// 5 bits each), in corner order.
pub fn code_types(code: u32) -> [u8; 4] {
    [
        ((code >> 15) & 0x1F) as u8,
        ((code >> 10) & 0x1F) as u8,
        ((code >> 5) & 0x1F) as u8,
        (code & 0x1F) as u8,
    ]
}

/// The four 2-bit corner road fields back out of a code word (bits 20–27,
/// `road_packed = ((R00·4 + R10)·4 + R11)·4 + R01`), in corner order.
pub fn code_roads(code: u32) -> [u8; 4] {
    let p = (code >> 20) & 0xFF;
    [
        ((p >> 6) & 3) as u8,
        ((p >> 4) & 3) as u8,
        ((p >> 2) & 3) as u8,
        (p & 3) as u8,
    ]
}

/// The scale nibble of a code word — 1 (full detail) or 4 (reduced LOD).
pub fn code_scale(code: u32) -> u32 {
    code >> 28
}

/// §3.5.5 `GetTerrain`: the base type and the ≤ 3 terrain overlays
/// `(alpha code, terrain type)`, in the order they are merged.
pub fn get_terrain(types: [u8; 4]) -> (u8, Vec<(u32, u8)>) {
    // The first repeated pair (i < j), i-major.
    let mut repeat = None;
    'outer: for i in 0..4 {
        for j in i + 1..4 {
            if types[i] == types[j] {
                repeat = Some(i);
                break 'outer;
            }
        }
    }
    let Some(base_corner) = repeat else {
        // No repeat (all four distinct): base = T00's texture; three
        // single-corner alphas for the other three corners.
        return (types[0], vec![(2, types[1]), (4, types[2]), (8, types[3])]);
    };
    let base = types[base_corner];
    let mut overlays = Vec::with_capacity(2);
    // Walking corners 0…3, the first corner whose type differs starts a code
    // `1 << i`; the next differing corner either EXTENDS it — only if it has
    // the same type and the running code is exactly the previous corner's
    // bit (1→3, 2→6, 4→12) — or becomes a second, separate code, and the walk
    // stops either way.
    let mut running: Option<(u32, u8)> = None;
    for (c, &t) in types.iter().enumerate() {
        if t == base {
            continue;
        }
        match running {
            None => running = Some((1 << c, t)),
            Some((code, ty)) => {
                if ty == t && c >= 1 && code == 1 << (c - 1) {
                    overlays.push((code | (1 << c), ty));
                } else {
                    overlays.push((code, ty));
                    overlays.push((1 << c, t));
                }
                running = None;
                break;
            }
        }
    }
    if let Some(o) = running {
        overlays.push(o);
    }
    (base, overlays)
}

/// §3.5.6 `GetRoadCode`'s answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoadCodes {
    /// Mask 0: no road layer.
    None,
    /// One or two road alpha codes, in merge order.
    Codes(Vec<u32>),
    /// Mask 15: the base texture becomes the type-32 road surface and nothing
    /// is overlaid — not even the terrain layers.
    AllRoad,
}

/// §3.5.6 `GetRoadCode`: the four 2-bit road fields collapse to a
/// 1-bit-per-corner mask (bit `i` set iff corner `i`'s field is non-zero —
/// the two-bit value itself is never used further), and the 16-entry table
/// turns the mask into road codes.
pub fn get_road_code(roads: [u8; 4]) -> RoadCodes {
    let mut mask = 0u32;
    for (i, &r) in roads.iter().enumerate() {
        if r != 0 {
            mask |= 1 << i;
        }
    }
    match mask {
        0 => RoadCodes::None,
        1 | 2 | 3 | 4 | 5 | 6 | 8 | 9 | 10 | 12 => RoadCodes::Codes(vec![mask]),
        7 => RoadCodes::Codes(vec![3, 6]),
        11 => RoadCodes::Codes(vec![9, 3]),
        13 => RoadCodes::Codes(vec![9, 12]),
        14 => RoadCodes::Codes(vec![6, 12]),
        15 => RoadCodes::AllRoad,
        _ => unreachable!("a 4-bit mask"),
    }
}

/// §3.5.5: the position hash over the CELL CODE, mod 2³².
pub fn position_hash(code: u32) -> u32 {
    code.wrapping_mul(POSITION_HASH_MUL)
        .wrapping_sub(POSITION_HASH_SUB)
}

/// §3.5.5: `idx = floor((float)seed · 2⁻³² · (float)count)`, and `count`
/// falls back to 0 (a seed in the top ulp band rounds up to 2³² in f32).
/// `None` for an empty pool.
pub fn hash_index(seed: u32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let idx = ((seed as f32) * 2f32.powi(-32) * (count as f32)).floor() as usize;
    Some(if idx >= count { 0 } else { idx })
}

/// §3.5.5: one quarter turn of an alpha code — `c = c·2; if c > 15: c -= 15`.
pub fn rotate_code(c: u32) -> u32 {
    let c = c * 2;
    if c > 15 {
        c - 15
    } else {
        c
    }
}

/// §3.5.5: the rotation that turns a map's own code onto `wanted`, trying
/// `ROT_0` then up to three more quarter turns; `None` if none does.
pub fn rotation_onto(map_code: u32, wanted: u32) -> Option<Rot> {
    let mut c = map_code;
    for rot in Rot::ALL {
        if c == wanted {
            return Some(rot);
        }
        c = rotate_code(c);
    }
    None
}

/// §3.5.5 `FindTerrainAlpha`: the pool by the code's shape (a single corner →
/// the corner list, anything else → the side list), ONE map by the position
/// hash, and that map's rotation onto the code. Answers the map, its pool
/// index and the rotation.
pub fn find_terrain_alpha(
    region: &RegionDesc,
    code: u32,
    acode: u32,
) -> Option<(AlphaMap, usize, Rot)> {
    let pool: &[AlphaMap] = if matches!(acode, 1 | 2 | 4 | 8) {
        &region.land_surf.corner_maps
    } else {
        &region.land_surf.side_maps
    };
    let idx = hash_index(position_hash(code), pool.len())?;
    let map = pool[idx];
    let rot = rotation_onto(map.code, acode)?;
    Some((map, idx, rot))
}

/// §3.5.6 `FindRoadAlpha`: the same position hash picks only the START of a
/// modulo scan over every road map; each map tries its four rotations before
/// the scan moves on. Answers the map, its index and the rotation; `None`
/// merely skips that road layer (§3.5.4 step 6).
pub fn find_road_alpha(
    region: &RegionDesc,
    code: u32,
    rcode: u32,
) -> Option<(AlphaMap, usize, Rot)> {
    let pool = &region.land_surf.road_maps;
    let start = hash_index(position_hash(code), pool.len())?;
    for k in 0..pool.len() {
        let i = (start + k) % pool.len();
        if let Some(rot) = rotation_onto(pool[i].code, rcode) {
            return Some((pool[i], i, rot));
        }
    }
    None
}

/// `GetTerrainTex(type)` (`region.md` §3.6): a linear search of the
/// terrain-tex list by `terrain_type` equality, entry 0 on a miss.
pub fn terrain_tex(
    region: &RegionDesc,
    terrain_type: u32,
) -> Result<(TerrainTex, bool), TexMergeError> {
    let table = &region.land_surf.terrain_tex;
    match table.iter().find(|d| d.terrain_type == terrain_type) {
        Some(d) => Ok((d.tex, true)),
        None => Ok((
            table.first().ok_or(TexMergeError::EmptyTerrainTable)?.tex,
            false,
        )),
    }
}

/// One overlay of a surface recipe (§3.5.4 steps 5–6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layer {
    pub kind: LayerKind,
    /// The alpha map's SurfaceTexture DID (`region.md` §3.6).
    pub alpha: DataId,
    /// The map's index in its pool — the corner list, the side list or the
    /// road list.
    pub pool_index: usize,
    /// The quarter turn the alpha map is baked at (§3.5.7).
    pub rot: Rot,
    /// The layer's own `TerrainTex` — a terrain type's, or type 32's for a
    /// road.
    pub tex: TerrainTex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerKind {
    /// A terrain alpha layer: the alpha code and the terrain type it paints.
    Terrain { acode: u32, terrain_type: u8 },
    /// A road layer: the road code, painted with the type-32 surface.
    Road { rcode: u32 },
}

/// §3.5.4's whole layer list for one code word: the base, then the layers in
/// merge order (terrain layers first, roads always last).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceRecipe {
    pub code: u32,
    /// The position hash over the code (§3.5.5) — reported so a worked cell
    /// can be checked against §3.5.8.
    pub hash: u32,
    /// The base terrain type: the repeated corner type, T00 when all four
    /// differ, or 32 when all four corners carry road.
    pub base_type: u32,
    pub base: TerrainTex,
    /// Mask 15: the road surface replaced the base and nothing is overlaid.
    pub all_road: bool,
    pub layers: Vec<Layer>,
}

/// §3.5.4 `FillTempTexBuffer`'s selection half, in its order: `GetTerrain`,
/// `GetTerrainTex(32)`, `GetRoadCode` (mask 15 swaps the base and empties the
/// list), the terrain overlays through `FindTerrainAlpha` (a miss aborts the
/// surface), the road overlays through `FindRoadAlpha` (a miss skips the
/// layer).
pub fn surface_recipe(region: &RegionDesc, code: u32) -> Result<SurfaceRecipe, TexMergeError> {
    let types = code_types(code);
    let roads = code_roads(code);
    let hash = position_hash(code);
    let (base_type, terrain_overlays) = get_terrain(types);
    let (road_tex, _) = terrain_tex(region, ROAD_TERRAIN_TYPE)?;
    let road_codes = get_road_code(roads);
    if road_codes == RoadCodes::AllRoad {
        return Ok(SurfaceRecipe {
            code,
            hash,
            base_type: ROAD_TERRAIN_TYPE,
            base: road_tex,
            all_road: true,
            layers: Vec::new(),
        });
    }
    let (base, _) = terrain_tex(region, base_type as u32)?;
    let mut layers = Vec::with_capacity(5);
    for (acode, ty) in terrain_overlays {
        if acode == 0 {
            break;
        }
        let (map, pool_index, rot) = find_terrain_alpha(region, code, acode)
            .ok_or(TexMergeError::TerrainAlphaMiss { code, acode })?;
        let (tex, _) = terrain_tex(region, ty as u32)?;
        layers.push(Layer {
            kind: LayerKind::Terrain {
                acode,
                terrain_type: ty,
            },
            alpha: map.tex,
            pool_index,
            rot,
            tex,
        });
    }
    if let RoadCodes::Codes(codes) = road_codes {
        for rcode in codes {
            if rcode == 0 {
                break;
            }
            let Some((map, pool_index, rot)) = find_road_alpha(region, code, rcode) else {
                continue;
            };
            layers.push(Layer {
                kind: LayerKind::Road { rcode },
                alpha: map.tex,
                pool_index,
                rot,
                tex: road_tex,
            });
        }
    }
    Ok(SurfaceRecipe {
        code,
        hash,
        base_type: base_type as u32,
        base,
        all_road: false,
        layers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_dat::region::{TexMerge, TmTerrainDesc};

    fn tex(did: u32) -> TerrainTex {
        TerrainTex {
            tex: DataId::new(did),
            tex_tiling: 2,
            max_vert_bright: 0,
            min_vert_bright: 0,
            max_vert_saturate: 0,
            min_vert_saturate: 0,
            max_vert_hue: 0,
            min_vert_hue: 0,
            detail_tex_tiling: 2,
            detail_tex: DataId::new(0),
        }
    }

    /// A region whose TexMerge tables are retail's as `region.md` §3.6 states
    /// them: four corner maps (`tcode` 8), one side map (`tcode` 9), three road
    /// maps (`rcode` 9, 10, 8), `base_tex_size` 1024, and the terrain-tex DIDs
    /// §3.5.8 names (types 1, 3, 32; the rest are stand-ins so every type
    /// resolves).
    fn region() -> RegionDesc {
        use ac_dat::region::{GameTime, LandConstants};
        let mut terrain_tex: Vec<TmTerrainDesc> = (0..33)
            .map(|t| TmTerrainDesc {
                terrain_type: t,
                tex: tex(0x0500_0100 + t),
            })
            .collect();
        terrain_tex[1].tex = tex(0x0500_1459);
        terrain_tex[3].tex = tex(0x0500_2F6F);
        terrain_tex[32].tex = tex(0x0500_1458);
        let land_surf = TexMerge {
            base_tex_size: 1024,
            corner_maps: (0..4)
                .map(|i| AlphaMap {
                    code: 8,
                    tex: DataId::new(0x0500_143D + i),
                })
                .collect(),
            side_maps: vec![AlphaMap {
                code: 9,
                tex: DataId::new(0x0500_1441),
            }],
            road_maps: vec![
                AlphaMap {
                    code: 9,
                    tex: DataId::new(0x0500_168E),
                },
                AlphaMap {
                    code: 10,
                    tex: DataId::new(0x0500_168F),
                },
                AlphaMap {
                    code: 8,
                    tex: DataId::new(0x0500_168D),
                },
            ],
            terrain_tex,
        };
        RegionDesc {
            id: DataId::new(0x1300_0000),
            region_number: 1,
            version: 3,
            region_name: "test".into(),
            land_constants: LandConstants {
                grid_side_x: 255,
                grid_side_y: 255,
                square_length: 24.0,
                cells_per_block_side: 8,
                verts_per_cell: 1,
                max_object_height: 200.0,
                sky_height: 1000.0,
                road_width: 5.0,
            },
            height_table: [0.0; 256],
            game_time: GameTime {
                zero_time_of_year: 0.0,
                zero_year: 0,
                day_length: 1.0,
                days_per_year: 360,
                year_spec: String::new(),
                times_of_day: vec![],
                week_days: vec![],
                seasons: vec![],
            },
            parts_mask: 0,
            sky: None,
            sounds: None,
            scene_types: None,
            terrain: vec![],
            land_surf,
            misc: None,
        }
    }

    /// §3.5.8's eight worked cells: the code word, the hash seed, the base and
    /// every layer's kind, alpha code, pool index and rotation — the spec's
    /// numbers, run. (The DAT-backed run, `cargo xtask texmerge-cells`, adds
    /// the alpha and texture DIDs.)
    #[test]
    fn the_eight_worked_cells() {
        let r = region();
        // 0xA9B40029 (5,0): types 1,1,3,3 / roads 0,0,1,1 → 0x10508463.
        let code = cell_code([1, 1, 3, 3], [0, 0, 1, 1], 1);
        assert_eq!(code, 0x1050_8463);
        let s = surface_recipe(&r, code).unwrap();
        assert_eq!(s.hash, 0x9BBB_28D0);
        assert_eq!(s.base_type, 1);
        assert_eq!(s.base.tex, DataId::new(0x0500_1459));
        assert_eq!(s.layers.len(), 2);
        assert_eq!(
            s.layers[0].kind,
            LayerKind::Terrain {
                acode: 12,
                terrain_type: 3
            }
        );
        assert_eq!(s.layers[0].alpha, DataId::new(0x0500_1441), "the side map");
        assert_eq!(s.layers[0].rot, Rot::Rot270);
        assert_eq!(s.layers[0].tex.tex, DataId::new(0x0500_2F6F));
        assert_eq!(s.layers[1].kind, LayerKind::Road { rcode: 12 });
        assert_eq!(s.layers[1].alpha, DataId::new(0x0500_168E));
        assert_eq!(s.layers[1].rot, Rot::Rot270);
        assert_eq!(s.layers[1].tex.tex, DataId::new(0x0500_1458));

        // 0xA9B40031 (6,0), the EAST neighbour: 1,1,1,3 / 0,0,0,1 → 0x10108423.
        let code = cell_code([1, 1, 1, 3], [0, 0, 0, 1], 1);
        assert_eq!(code, 0x1010_8423);
        let s = surface_recipe(&r, code).unwrap();
        assert_eq!(s.hash, 0xA590_C150);
        assert_eq!(s.base_type, 1);
        assert_eq!(s.layers.len(), 2);
        assert_eq!(
            s.layers[0].kind,
            LayerKind::Terrain {
                acode: 8,
                terrain_type: 3
            }
        );
        assert_eq!(s.layers[0].pool_index, 2);
        assert_eq!(s.layers[0].alpha, DataId::new(0x0500_143F));
        assert_eq!(s.layers[0].rot, Rot::Rot0);
        assert_eq!(s.layers[1].kind, LayerKind::Road { rcode: 8 });
        assert_eq!(s.layers[1].alpha, DataId::new(0x0500_168D));
        assert_eq!(s.layers[1].rot, Rot::Rot0);

        // 0x0011: uniform 1,1,1,1, no roads → 0x10008421, one tiled texture.
        let code = cell_code([1, 1, 1, 1], [0; 4], 1);
        assert_eq!(code, 0x1000_8421);
        let s = surface_recipe(&r, code).unwrap();
        assert_eq!(s.base_type, 1);
        assert!(s.layers.is_empty());
        assert!(!s.all_road);

        // 0x0005: 3,3,3,3 / 0,1,1,1 → 0x11518C63; mask 14 → codes 6 then 12,
        // both the rcode-9 map at ROT_180 then ROT_270.
        let code = cell_code([3, 3, 3, 3], [0, 1, 1, 1], 1);
        assert_eq!(code, 0x1151_8C63);
        let s = surface_recipe(&r, code).unwrap();
        assert_eq!(s.base_type, 3);
        assert_eq!(s.layers.len(), 2);
        assert_eq!(s.layers[0].kind, LayerKind::Road { rcode: 6 });
        assert_eq!(s.layers[0].alpha, DataId::new(0x0500_168E));
        assert_eq!(s.layers[0].rot, Rot::Rot180);
        assert_eq!(s.layers[1].kind, LayerKind::Road { rcode: 12 });
        assert_eq!(s.layers[1].alpha, DataId::new(0x0500_168E));
        assert_eq!(s.layers[1].rot, Rot::Rot270);

        // 0x0009: 3,1,1,3 / 1,0,0,1 → 0x14118423; side ROT_180 under type 1;
        // road code 9 (the west edge) at ROT_0 — a code GetTerrain never
        // produces but roads do.
        let code = cell_code([3, 1, 1, 3], [1, 0, 0, 1], 1);
        assert_eq!(code, 0x1411_8423);
        let s = surface_recipe(&r, code).unwrap();
        assert_eq!(s.base_type, 3);
        assert_eq!(s.layers.len(), 2);
        assert_eq!(
            s.layers[0].kind,
            LayerKind::Terrain {
                acode: 6,
                terrain_type: 1
            }
        );
        assert_eq!(s.layers[0].alpha, DataId::new(0x0500_1441));
        assert_eq!(s.layers[0].rot, Rot::Rot180);
        assert_eq!(s.layers[1].kind, LayerKind::Road { rcode: 9 });
        assert_eq!(s.layers[1].alpha, DataId::new(0x0500_168E));
        assert_eq!(s.layers[1].rot, Rot::Rot0);

        // 0xA9B2FFFF / 0x0024: 1,3,3,1 / 1,1,1,1 → 0x15508C61; all-road.
        let code = cell_code([1, 3, 3, 1], [1, 1, 1, 1], 1);
        assert_eq!(code, 0x1550_8C61);
        let s = surface_recipe(&r, code).unwrap();
        assert!(s.all_road);
        assert_eq!(s.base_type, 32);
        assert_eq!(s.base.tex, DataId::new(0x0500_1458));
        assert!(s.layers.is_empty());

        // 0xA2B9FFFF / 0x003D: 3,1,6,21, no roads → 0x100184D5; three corner
        // alphas, all pool index 3 (0x05001440): code 2 ROT_180 under type 1,
        // code 4 ROT_270 under type 6, code 8 ROT_0 under type 21.
        let code = cell_code([3, 1, 6, 21], [0; 4], 1);
        assert_eq!(code, 0x1001_84D5);
        let s = surface_recipe(&r, code).unwrap();
        assert_eq!(s.hash, 0xE218_B12C);
        assert_eq!(s.base_type, 3);
        assert_eq!(s.layers.len(), 3);
        for (l, (acode, ty, rot)) in s.layers.iter().zip([
            (2u32, 1u8, Rot::Rot180),
            (4, 6, Rot::Rot270),
            (8, 21, Rot::Rot0),
        ]) {
            assert_eq!(
                l.kind,
                LayerKind::Terrain {
                    acode,
                    terrain_type: ty
                }
            );
            assert_eq!(l.pool_index, 3);
            assert_eq!(l.alpha, DataId::new(0x0500_1440));
            assert_eq!(l.rot, rot);
        }
    }

    /// §3.5.5's closure over every four-corner type pattern: the overlay codes
    /// partition the non-base corners, only {1,2,4,8,3,6,12} are ever
    /// produced, and 9 never is.
    #[test]
    fn get_terrain_closure() {
        for pattern in 0..256u32 {
            let types = [
                (pattern & 3) as u8,
                ((pattern >> 2) & 3) as u8,
                ((pattern >> 4) & 3) as u8,
                ((pattern >> 6) & 3) as u8,
            ];
            let (base, overlays) = get_terrain(types);
            let mut covered = 0u32;
            for (code, ty) in &overlays {
                assert!(
                    matches!(code, 1 | 2 | 4 | 8 | 3 | 6 | 12),
                    "{types:?} produced code {code}"
                );
                assert_ne!(*code, 9);
                assert!(covered & code == 0, "{types:?}: codes overlap");
                covered |= code;
                for i in 0..4 {
                    if code & (1 << i) != 0 {
                        assert_eq!(
                            types[i], *ty,
                            "{types:?}: code {code} paints the wrong type"
                        );
                    }
                }
            }
            let non_base: u32 = (0..4).filter(|&i| types[i] != base).map(|i| 1 << i).sum();
            assert_eq!(
                covered, non_base,
                "{types:?}: the overlays do not partition the non-base corners"
            );
        }
    }

    /// §3.5.6's table over all 16 masks: a three-corner mask splits into two
    /// two-corner codes whose bits cover it; every other mask is itself.
    #[test]
    fn get_road_code_table() {
        for mask in 0..16u8 {
            let roads = [mask & 1, (mask >> 1) & 1, (mask >> 2) & 1, (mask >> 3) & 1];
            match get_road_code(roads) {
                RoadCodes::None => assert_eq!(mask, 0),
                RoadCodes::AllRoad => assert_eq!(mask, 15),
                RoadCodes::Codes(codes) => {
                    let cover = codes.iter().fold(0u8, |a, c| a | *c as u8);
                    assert_eq!(cover, mask);
                    if mask.count_ones() == 3 {
                        assert_eq!(codes.len(), 2);
                        assert!(codes.iter().all(|c| c.count_ones() == 2));
                    } else {
                        assert_eq!(codes, vec![mask as u32]);
                    }
                }
            }
        }
        // The two-bit value itself is never used further: 2 and 3 are "road".
        assert_eq!(get_road_code([2, 0, 0, 3]), RoadCodes::Codes(vec![9]));
    }

    /// One quarter turn moves corner i to corner i+1, and four bring a code
    /// back to itself.
    #[test]
    fn rotation_is_a_quarter_turn() {
        for i in 0..4 {
            assert_eq!(rotate_code(1 << i), 1 << ((i + 1) % 4));
        }
        for c in 1..16u32 {
            let mut r = c;
            for _ in 0..4 {
                r = rotate_code(r);
            }
            assert_eq!(r, c);
        }
        assert_eq!(rotate_code(9), 3);
        assert_eq!(rotate_code(3), 6);
        assert_eq!(rotate_code(6), 12);
        assert_eq!(rotate_code(12), 9);
    }

    /// The hash index is the f32 arithmetic the spec writes: with four maps it
    /// is `seed >> 30`, except that a seed in the top ulp band rounds up to
    /// 2³² and takes the `idx >= count → 0` guard.
    #[test]
    fn hash_index_is_the_spec_arithmetic() {
        assert_eq!(hash_index(0x9BBB_28D0, 1), Some(0));
        assert_eq!(hash_index(0xA590_C150, 4), Some(2));
        assert_eq!(hash_index(0xE218_B12C, 4), Some(3));
        assert_eq!(
            hash_index(0xFFFF_FFFF, 4),
            Some(0),
            "rounds up to 2^32, guarded"
        );
        assert_eq!(hash_index(0, 3), Some(0));
        assert_eq!(hash_index(1, 0), None);
    }

    /// §3.5.8 (A·R141): the scale nibble moves the corner-alpha PICK —
    /// `FindTerrainAlpha` hashes the whole word, so `0x10108423` lands on
    /// corner map 2 (`0x0500143F`) and its reduced-LOD form `0x40108423` on
    /// map 1 (`0x0500143E`); the layer list itself does not change (bits 0–27).
    #[test]
    fn the_scale_nibble_moves_the_corner_pick() {
        let r = region();
        let full = surface_recipe(&r, 0x1010_8423).unwrap();
        let reduced = surface_recipe(&r, 0x4010_8423).unwrap();
        assert_eq!(full.hash, 0xA590_C150);
        assert_eq!(reduced.hash, 0x4590_C150);
        assert_eq!(full.layers[0].pool_index, 2);
        assert_eq!(full.layers[0].alpha, DataId::new(0x0500_143F));
        assert_eq!(reduced.layers[0].pool_index, 1);
        assert_eq!(reduced.layers[0].alpha, DataId::new(0x0500_143E));
        assert_eq!(full.layers.len(), reduced.layers.len());
        for (a, b) in full.layers.iter().zip(&reduced.layers) {
            assert_eq!(a.kind, b.kind);
            assert_eq!(a.rot, b.rot);
        }
        assert_eq!(code_scale(0x4010_8423), 4);
    }

    /// The code word round-trips its fields.
    #[test]
    fn code_fields_round_trip() {
        let code = cell_code([31, 0, 17, 4], [3, 2, 1, 0], 1);
        assert_eq!(code_types(code), [31, 0, 17, 4]);
        assert_eq!(code_roads(code), [3, 2, 1, 0]);
        assert_eq!(code_scale(code), 1);
        assert_eq!(code_scale(cell_code([0; 4], [0; 4], 2)), 4);
        assert_eq!(code_scale(cell_code([0; 4], [0; 4], 8)), 4);
    }

    /// A terrain-alpha miss aborts the surface (§3.5.4 step 5); a road miss
    /// only skips the layer (step 6).
    #[test]
    fn misses() {
        let mut r = region();
        r.land_surf.side_maps.clear();
        let code = cell_code([1, 1, 3, 3], [0; 4], 1);
        assert_eq!(
            surface_recipe(&r, code),
            Err(TexMergeError::TerrainAlphaMiss { code, acode: 12 })
        );
        let mut r = region();
        r.land_surf.road_maps.clear();
        let code = cell_code([1, 1, 1, 1], [0, 0, 1, 1], 1);
        let s = surface_recipe(&r, code).unwrap();
        assert!(
            s.layers.is_empty(),
            "the road layer is skipped, the surface stands"
        );
    }
}

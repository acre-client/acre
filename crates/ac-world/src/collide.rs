//! The collision **surface** of one outdoor landblock: the terrain heightfield's
//! polygons with their planes, the per-cell water classification, and the physics
//! geometry of the LandBlockInfo statics — the data `specs/physics/collision.md`
//! §3.5/§3.9 tests a moving body against.
//!
//! This module extracts geometry; it does **not** simulate. The contact law, the
//! walkable gates and the transition machine are `ac-physics`' (`collision.md` §3.2–
//! §3.8); everything here is "what is where", derived from records `world/cells.md`
//! and `dat/{setup,gfxobj}.md` already certify.
//!
//! Three rules shape it:
//!
//! * **Terrain polygons are the cells.md triangles, verbatim** (§3.5 step 3: the
//!   `CPolygon`s `CLandBlockStruct::generate` builds from the heightfield). Each cell
//!   contributes exactly two, with the same diagonal rule, so the collision surface is
//!   the drawn surface — not a resampled approximation of it.
//! * **Water is per cell, quantized** (§3.5): a cell is `PARTIALLY_WATER` when any of
//!   its four corner vertices is a water terrain type (16–20 in `TERRAIN_SURF_CHAR`)
//!   and `ENTIRELY_WATER` when all four are. The depth a body sinks by is chosen from
//!   the **nearest corner vertex**, not interpolated.
//! * **Statics dispatch by geometry, not by kind** (§3.9): a static whose parts carry
//!   a physics section collides through those parts' **physics BSP trees**
//!   (`bsp.md` §3.1, walked by `ac_physics`); one without falls back to its
//!   setup's cylspheres, then its spheres — SCALED, as `CCylSphere::intersects_sphere`
//!   is handed `m_scale`; one with neither simply does not collide (§4 — the
//!   invisible placeholder parts are real retail data).
//! * **Membership is §3.8.1's registration** (item CO1): a static is filed in the
//!   land cells `calc_cross_cells_static` gives it — the box rectangle, or one
//!   sphere per cylsphere — and the LandBlockInfo statics and the generated
//!   scenery are ONE list (`scenery.md` §3.7 step 6). Until CO1 the scenery was
//!   never on this surface at all, which is why a tree could be walked through.
//!
//! **Scope.** EnvCell (indoor) geometry is `envcoll`'s; the cell statics it lists
//! go through this module's [`static_collision`] too.

use std::sync::Arc;

use ac_dat::landblock::LandBlockInfo;
use ac_dat::setup::{CylSphere, Frame};
use ac_dat::RegionDesc;
use ac_types::DataId;

use crate::assembly::{assemble_at, combine, rotate, PLACEMENT_MEASURE};
use crate::block::{CellSource, MeshCache, PortalSource, StaticKind, StaticPlacement};
use crate::envcoll::EnvPoly;
use crate::registration::{cells_of, RegPart};
use crate::terrain::{build_terrain, CELLS_PER_EDGE, SQUARE_LENGTH};
use crate::WorldError;

/// §3.5: `TERRAIN_SURF_CHAR` marks terrain types 16–20 as WATER; everything else is
/// SOLID. The client-side consequence is the water depth a body stands under.
pub const WATER_TYPE_RANGE: std::ops::RangeInclusive<u8> = 16..=20;

/// Is this 5-bit terrain type a water surface (§3.5)?
pub fn is_water_type(t: u8) -> bool {
    WATER_TYPE_RANGE.contains(&t)
}

/// §3.5: a cell's water classification, from its four corner vertices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaterKind {
    NotWater,
    Partially,
    Entirely,
}

/// One collision polygon: its corners and the plane they span. Block-local
/// coordinates — the frame `Position::origin` lives in (`frame.md` §3.6).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CollPoly {
    pub verts: [[f32; 3]; 3],
    /// Unit normal, oriented **upward** (`normal[2] >= 0`): a heightfield surface and
    /// a static's physics polygon are both stood *on*, and the contact law reads the
    /// normal's z (§3.5/§3.6).
    pub normal: [f32; 3],
    /// `d` of `n·p + d = 0`.
    pub d: f32,
}

impl CollPoly {
    /// The plane through three points, normal oriented upward — the TERRAIN
    /// builder's form, whose triangles are this client's own (`world/cells.md`)
    /// and are only ever stood on. `None` for a degenerate triangle (a
    /// zero-area polygon collides with nothing).
    ///
    /// **Not for a record's physics polygon.** A GfxObj polygon's plane is
    /// `CPolygon::make_plane` over its own winding (`dat/gfxobj.md` §3.7), and
    /// the sense is load-bearing: a stair's UNDERSIDE faces down. Forcing it up
    /// turned the Holtburg flight's 0.2 m-thick soffit into a second, lower
    /// walkable surface — the "0.18 m bevel at n.z 0.669" `collision.md`
    /// §3.12.1's table says exists in neither DAT (item DD2). Statics use
    /// [`CollPoly::from_winding`].
    pub fn new(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<CollPoly> {
        let mut p = CollPoly::from_winding(a, b, c)?;
        if p.normal[2] < 0.0 {
            p.normal = [-p.normal[0], -p.normal[1], -p.normal[2]];
            p.d = -p.d;
        }
        Some(p)
    }

    /// The plane through three points in THEIR order — `CPolygon::make_plane`'s
    /// sense (`dat/gfxobj.md` §3.7), the same rule `envcoll::EnvPoly::from_verts`
    /// keeps for a cell polygon. `None` for a degenerate triangle.
    pub fn from_winding(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<CollPoly> {
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let mut n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if !len.is_finite() || len < 1e-12 {
            return None;
        }
        for c in &mut n {
            *c /= len;
        }
        let d = -(n[0] * a[0] + n[1] * a[1] + n[2] * a[2]);
        Some(CollPoly {
            verts: [a, b, c],
            normal: n,
            d,
        })
    }
}

/// One collision shape in block-local coordinates: §3.9's sphere/cylsphere arm
/// for a static, or a door's placed polygons (`partcoll`). A STATIC's polygons
/// are never a `Poly` here — they are its parts' trees ([`CollPart`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CollShape {
    Sphere {
        center: [f32; 3],
        radius: f32,
    },
    /// A setup cylsphere: a capsule-less cylinder with spherical caps' radius, standing
    /// on `low_pt` and `height` tall; `quat` (w, x, y, z) is the OBJECT's own frame
    /// rotation — `collision.md` §3.9.1's `localspace_pos`, which the climb arm rotates
    /// its normal through (item LG2, U54).
    Cyl {
        low_pt: [f32; 3],
        radius: f32,
        height: f32,
        quat: [f32; 4],
    },
    Poly(CollPoly),
}

/// One part of a placed static that carries a physics BSP: its frame in the
/// block — a static's `part->pos`, the SCALE-1 composition `combine(placement, part
/// placement, 1)` (`collision.md` §3.8.1, A·R418: a scenery static's parts are composed
/// before its scale is set) — the object's uniform scale, applied to the geometry about
/// that origin, and the shared geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct CollPart {
    pub frame: Frame,
    pub scale: f32,
    /// The GFXOBJ store's record of the part's physics section (item ST6: the walk
    /// reads this copy, `crate::physgeom`).
    pub geom: Arc<crate::physgeom::PartGeom>,
}

/// **One static on the collision surface** — `collision.md` §3.9's target:
/// a LandBlockInfo object, a scenery object, a cell static or a building
/// shell. `parts` is §3.9's `HAS_PHYSICS_BSP_PS` arm (the parts with a
/// physics section, nothing else); `shapes` the cylsphere/sphere arm, read
/// only when `parts` is empty; `cells` the land cells §3.8.1 registers it in
/// (empty for a cell static, whose registration is `envcoll`'s caller's).
#[derive(Debug, Clone, PartialEq)]
pub struct CollStatic {
    pub did: DataId,
    /// The index in the list that placed it — the block's one static list
    /// (LBI objects, then buildings, then scenery) or the cell's.
    pub index: u32,
    pub scale: f32,
    pub parts: Vec<CollPart>,
    pub shapes: Vec<CollShape>,
    pub cells: Vec<u32>,
    /// A `LandBlockInfo` BUILDING ([`StaticKind::Building`]) — the object whose
    /// part collision `CBuildingObj::find_building_collisions` brackets with
    /// `sphere_path.bldg_check = 1` (`physics/bsp.md` §3.1, item CR1).
    pub building: bool,
}

impl CollStatic {
    pub fn has_physics_bsp(&self) -> bool {
        !self.parts.is_empty()
    }

    /// The parts' polygons carried into the block frame — a probe's eye on
    /// the geometry, not a collision path.
    pub fn polys_in_block(&self) -> Vec<EnvPoly> {
        let mut out = Vec::new();
        for p in &self.parts {
            for poly in &p.geom.polys {
                let verts: Vec<[f32; 3]> = poly
                    .verts
                    .iter()
                    .map(|v| {
                        place_point(&p.frame, [v[0] * p.scale, v[1] * p.scale, v[2] * p.scale])
                    })
                    .collect();
                let n = rotate(p.frame.quat, poly.plane.normal.to_array());
                let d = verts
                    .first()
                    .map_or(0.0, |a| -(n[0] * a[0] + n[1] * a[1] + n[2] * a[2]));
                out.push(EnvPoly {
                    verts,
                    normal: n,
                    d,
                });
            }
        }
        out
    }

    /// The XY box of everything this static places in the block — the parts'
    /// polygons through their frames, the shapes' bounds. What the pre-CO1
    /// object list ([`ObjectList::PreCo1`]) filed by, and what a building's
    /// `CSortCell` membership still uses.
    pub fn bounds_xy(&self) -> Option<([f32; 2], [f32; 2])> {
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        let mut any = false;
        for p in &self.parts {
            for poly in &p.geom.polys {
                for v in &poly.verts {
                    let w = place_point(&p.frame, [v[0] * p.scale, v[1] * p.scale, v[2] * p.scale]);
                    for k in 0..2 {
                        min[k] = min[k].min(w[k]);
                        max[k] = max[k].max(w[k]);
                    }
                    any = true;
                }
            }
        }
        for sh in &self.shapes {
            let (lo, hi) = shape_bounds_xy(sh);
            for k in 0..2 {
                min[k] = min[k].min(lo[k]);
                max[k] = max[k].max(hi[k]);
            }
            any = true;
        }
        any.then_some((min, max))
    }
}

/// Which statics a landcell's shadow list holds — the production rule and the
/// one it replaced, kept behind a name for `parity static-collision`'s
/// sabotage arm (item CO1). Nothing in production passes `PreCo1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectList {
    /// `collision.md` §3.8.1: every LBI static AND every scenery object, filed
    /// in the cells `calc_cross_cells_static` registers it in.
    Co1,
    /// The list as it stood before CO1: LBI statics only, filed by the XY
    /// overlap of their geometry with the cell square; no scenery at all.
    PreCo1,
}

/// One `CBldPortal` entry as the out→in door needs it
/// (`physics/collision.md` §3.12(e)): the interior cell it opens into and the
/// index of the matching portal in that cell.
///
/// The low word the record stores is expanded here, once, against the block that
/// owns it — `LandBlockInfo::cell_did` — so nothing downstream has to carry the
/// block around to make sense of a portal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BldTransit {
    /// Full EnvCell id (`block | low`).
    pub other_cell_id: u32,
    /// `CBldPortal::other_portal_id`. **A negative value short-circuits
    /// `CEnvCell::check_building_transit`** (§3.12(e): "returns immediately if
    /// `other_portal_id < 0`"), so it is kept signed rather than normalised away.
    pub other_portal_id: i16,
}

/// One landcell's collision content.
#[derive(Debug, Clone, PartialEq)]
pub struct CollCell {
    /// The full outdoor cell id `0xBXBYnnnn` (§3.6's numbering).
    pub id: u32,
    /// The cell's two terrain triangles (§3.5 step 3).
    pub polys: [CollPoly; 2],
    pub water: WaterKind,
    /// Per-corner water flags in code order (T00, T10, T11, T01) — the nearest-vertex
    /// depth rule reads these (§3.5).
    pub corner_water: [bool; 4],
    /// Indices into [`BlockCollision::statics`] of the statics registered in this
    /// cell — the per-cell shadow-object list (§3.8.1/§3.9).
    pub statics: Vec<u32>,
    /// The `CBldPortal` entries of every **building** whose geometry overlaps this
    /// cell — what makes this landcell a `CSortCell` in `collision.md` §3.12(e)'s
    /// sense, and the array `CBuildingObj::find_building_transit_cells` walks.
    ///
    /// Registered by the XY overlap of the shell's geometry with the cell (the
    /// pre-CO1 rule, kept: which sort cells a building spanning more than one
    /// cell is added to is an open spec gap — `block.rs`'s `building_cells`
    /// note), because it is the same mechanism: §3.8's `calc_cross_cells_static` gives a static (a
    /// building included) its multi-cell presence at block load, and the shadow list
    /// is what a cell's collision loop reads. A building with no portals contributes
    /// nothing here even though its shell still collides through the shape list.
    /// Item BLD1: a building in no sort cell's `+0xF8` slot (`scenery.md` §3.4 step
    /// 6) contributes nothing here either, and its shell is in no cell's `statics`.
    pub bld_portals: Vec<BldTransit>,
    /// `CObjCell::restriction_obj` — `CLandBlockInfo::GetRestrictionIID(cell id)`,
    /// the LandBlockInfo table's entry for this cell (`dat/landblock.md` §3.7), or 0
    /// (`physics/collision.md` §3.16.1, item HB1).
    pub restriction_obj: u32,
}

/// One block's collision surface.
#[derive(Debug, Clone, PartialEq)]
pub struct BlockCollision {
    pub did: DataId,
    /// 64 cells, `cx`-major (cells.md §3.3's order).
    pub cells: Vec<CollCell>,
    /// The block's one static list: LBI objects, then buildings, then the
    /// scenery (`scenery.md` §3.7 step 6's order), each with its §3.8.1 cells.
    pub statics: Vec<CollStatic>,
    /// Where the scenery starts in [`Self::statics`].
    pub statics_from_scenery: usize,
    /// `CLandBlockStruct::water_type` (`world/cells.md` §3.9(b)): `Entirely` only when
    /// all 64 cells are, `Partially` when any cell has water, else `NotWater`. What
    /// `get_block_water_type` reads for `physics/collision.md` §3.5 step 4's wall.
    pub water_type: WaterKind,
    /// How many LBI statics/buildings contributed geometry, and how many contributed
    /// none at all (§4: statics without collision geometry are real).
    pub statics_with_geometry: usize,
    pub statics_without_geometry: usize,
    /// How many of them were **buildings** (`LandBlockInfo.buildings`) — the marker of
    /// built-up terrain, and what makes a block's collision surface exercise §3.9's
    /// building dispatch rather than only scenery.
    pub buildings: usize,
    /// How many buildings carry a `CBldPortal` array and contributed **no**
    /// collision geometry — so nothing says which cells they stand in and their
    /// doors are registered nowhere. Reported rather than dropped silently; retail
    /// data is expected to have none.
    pub buildings_without_geometry: usize,
}

/// What `collision.md` §3.8.1's registration reads off a GfxObj record
/// (`block.rs`'s `GfxBounds`, without the mesh) — the GFXOBJ store's answer
/// ([`crate::block::MeshCache::registration`], item ST5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GfxReg {
    pub bbox: ([f32; 3], [f32; 3]),
    pub physics_radius: Option<f32>,
    pub drawing_radius: Option<f32>,
    pub always_2d: bool,
}

/// Build one outdoor block's collision surface — the production object list
/// ([`ObjectList::Co1`]).
///
/// `block` must be a `0xBXBYFFFF` LandBlock DID. Each static's parts are built from
/// the ONE SETUP / GFXOBJ store, `models` (`world/objects.md` §3.8.0, item ST5).
pub fn build_collision<C: CellSource, P: PortalSource>(
    cell: &mut C,
    portal: &mut P,
    region: &RegionDesc,
    block: DataId,
    models: &mut MeshCache,
) -> Result<BlockCollision, WorldError> {
    build_collision_with(cell, portal, region, block, models, ObjectList::Co1)
}

/// [`build_collision`] with the object-list rule named — `PreCo1` exists for
/// the gate's sabotage arm only.
pub fn build_collision_with<C: CellSource, P: PortalSource>(
    cell: &mut C,
    portal: &mut P,
    region: &RegionDesc,
    block: DataId,
    models: &mut MeshCache,
    list: ObjectList,
) -> Result<BlockCollision, WorldError> {
    if ac_dat::did::cell_selector(block) != 0xFFFF || block.raw() >= 0xFFFF_0000 {
        return Err(WorldError::NotALandBlock(block));
    }
    // Item ST6: the block at full detail — its ONE static list, as the draw holds it.
    let b = crate::block::load_block(
        cell,
        portal,
        region,
        block,
        models,
        crate::lscape::BlockDetail::FULL,
    )?;
    block_collision(cell, portal, region, &b, models, list)
}

/// **Item ST6 — one block's collision surface from the block's ONE part arrays**
/// (`world/objects.md` §3.6: one `CPartArray` per object, read by the draw, the
/// registration and the collision; `scenery.md` §3.7 step 6: one static list). The
/// statics are `b.statics` — the drawn instances — each part colliding against its own
/// GfxObj record's physics (`DrawablePart::geom`, the GFXOBJ store's copy) at the part's
/// frame and its `gfxobj_scale.z` (`collision.md` §3.10.1); each static registered in
/// the land cells its drawn registration names (`StaticInstance::land_cells`). The
/// terrain is the block's own record (`b.land`).
pub fn block_collision<C: CellSource, P: PortalSource>(
    cell: &mut C,
    portal: &mut P,
    region: &RegionDesc,
    b: &crate::block::LoadedBlock,
    models: &mut MeshCache,
    list: ObjectList,
) -> Result<BlockCollision, WorldError> {
    let block = b.did;
    let lb = &b.land;
    let terrain = build_terrain(lb, region)?;

    // ---- terrain polygons + water, per cell ------------------------------------------
    let mut cells: Vec<CollCell> = Vec::with_capacity(64);
    let mut all_water = true;
    let mut any_water = false;
    for (i, desc) in terrain.cells.iter().enumerate() {
        // cells.md §3.3 emits two triangles per cell in `cx`-major order.
        let (a, b) = (&terrain.tris[i * 2], &terrain.tris[i * 2 + 1]);
        let v = |t: &crate::terrain::TerrainTri, k: usize| terrain.verts[t.idx[k] as usize];
        let p0 = CollPoly::new(v(a, 0), v(a, 1), v(a, 2));
        let p1 = CollPoly::new(v(b, 0), v(b, 1), v(b, 2));
        // A degenerate terrain triangle would be a flat-plane cell with a zero edge —
        // impossible on a 24 m grid, but the fallback keeps the type total.
        let flat = CollPoly {
            verts: [v(a, 0), v(a, 1), v(a, 2)],
            normal: [0.0, 0.0, 1.0],
            d: -v(a, 0)[2],
        };
        let corner_water = desc.types.map(is_water_type);
        let water = match corner_water.iter().filter(|w| **w).count() {
            0 => WaterKind::NotWater,
            4 => WaterKind::Entirely,
            _ => WaterKind::Partially,
        };
        all_water &= water == WaterKind::Entirely;
        any_water |= water != WaterKind::NotWater;
        cells.push(CollCell {
            id: (block.raw() & 0xFFFF_0000)
                | (desc.cx as u32 * CELLS_PER_EDGE as u32 + desc.cy as u32 + 1),
            polys: [p0.unwrap_or(flat), p1.unwrap_or(flat)],
            water,
            corner_water,
            statics: Vec::new(),
            bld_portals: Vec::new(),
            restriction_obj: 0,
        });
    }

    // ---- statics: the block's ONE list (`scenery.md` §3.7 step 6) -------------------
    let mut statics: Vec<CollStatic> = Vec::new();
    let mut with_geom = 0usize;
    let mut without_geom = 0usize;
    let mut buildings = 0usize;
    // Each building's `CBldPortal` array beside its index in `statics` — the
    // shell's geometry is what decides which cells the building is registered
    // to below.
    let mut bld: Vec<(usize, Vec<BldTransit>)> = Vec::new();
    let lbi = if lb.has_info() {
        let lbi_did = lb.info_did();
        let lbi_bytes = cell
            .record(lbi_did)?
            .ok_or(WorldError::MissingDid(lbi_did))?;
        Some(LandBlockInfo::parse(&lbi_bytes)?)
    } else {
        None
    };
    if let Some(lbi) = &lbi {
        // `CLandBlock::init_static_objs`' first-load arm (`physics/collision.md`
        // §3.16.1, item HB1): for each land cell, `GetRestrictionIID(cell id)`
        // — the LandBlockInfo table's entry for that cell (`dat/landblock.md`
        // §3.7) — stored when non-zero. Only REAL cell ids are asked, so the
        // table's key-0 rows (650 in the DAT) reach no land cell.
        if let Some(table) = &lbi.restrictions {
            for c in cells.iter_mut() {
                if let Some((_, iid)) = table.entries.iter().find(|(key, _)| *key == c.id) {
                    if *iid != 0 {
                        c.restriction_obj = *iid;
                    }
                }
            }
        }
    }
    {
        // The block's ONE list (item ST6): the LBI objects, then the buildings, then the
        // scenery (`PreCo1`, a gate's sabotage arm, stops before the scenery).
        let upto = match list {
            ObjectList::Co1 => b.statics.len(),
            ObjectList::PreCo1 => b.statics_from_lbi,
        };
        for (i, inst) in b.statics[..upto].iter().enumerate() {
            let mut st = static_of(portal, models, inst, i as u32)?;
            if inst.placement.kind == StaticKind::Building {
                // A building is not a shadow object: it collides through the
                // SORT cell's building list (`CSortCell::find_collisions` ->
                // `find_building_collisions`, §3.9), and which sort cells a
                // building spanning more than one 24 m cell is added to is an
                // open spec gap (`block::building_cells`). Until it closes the
                // shell is filed by the XY overlap of its geometry — the rule
                // B.8 built and every doorway gate walks — and never by
                // §3.8.1(f)'s one origin cell, which is the DRAW-side
                // registration and would leave the shell out of every other
                // cell it stands in.
                //
                // **Item BLD1** — `CSortCell::find_collisions` / `find_transit_cells`
                // reach a building only through the cell's `+0xF8` slot (§3.9,
                // §3.12(e); `scenery.md` §3.4 step 6: the first building wins it).
                // A building in no slot is built and kept here (its `CollStatic`),
                // registered in no cell and with no transit entry: it collides with
                // nothing and is entered through nothing.
                //
                // **Item U189** — the building's portal array is the block's own
                // `LoadedBlock::buildings` entry, never the `LandBlockInfo` record's
                // by position: a building whose origin projects off the block is
                // destroyed at `init_static_objs` and is in neither block list, so
                // the n-th building of `statics` is `b.buildings[n]` (one arm writes
                // both) while the record's n-th may be another. The pairing is
                // checked against what the object carries — its DID and frame —
                // and a mismatch is an error, not an assumption.
                let Some(entry) = b
                    .buildings
                    .get(buildings)
                    .filter(|e| e.did == inst.placement.did && e.frame == inst.placement.frame)
                else {
                    return Err(WorldError::MissingDid(inst.placement.did));
                };
                let in_slot = b.holds_slot(buildings);
                st.cells = if in_slot {
                    st.bounds_xy()
                        .map(|(min, max)| cells_overlapping_xy(block.raw(), min, max))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                bld.push((
                    statics.len(),
                    if in_slot {
                        entry
                            .portals
                            .iter()
                            .map(|q| BldTransit {
                                other_cell_id: (block.raw() & 0xFFFF_0000)
                                    | u32::from(q.other_cell_low),
                                other_portal_id: q.other_portal_id,
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                ));
                buildings += 1;
            }
            if st.has_physics_bsp() || !st.shapes.is_empty() {
                with_geom += 1;
            } else {
                without_geom += 1;
            }
            statics.push(st);
        }
    }
    let statics_from_scenery = b.statics_from_lbi.min(statics.len());

    // ---- per-cell shadow lists --------------------------------------------------------
    //
    // `Co1`: `collision.md` §3.8.1 — the list `add_shadows_to_cells` writes
    // is the list §3.9's collision loop reads, so a static is in exactly the
    // cells its registration names (this block's; a cell of a neighbouring
    // block belongs to that block's surface and is filed when it loads —
    // `ac_physics::collide::WorldLandscape::add_block` merges by id).
    // `PreCo1`: the XY overlap of the geometry's bounds with the cell square.
    for (i, st) in statics.iter().enumerate() {
        match list {
            ObjectList::Co1 => {
                for id in &st.cells {
                    if id >> 16 != block.raw() >> 16 {
                        continue;
                    }
                    if let Some(c) = cells.get_mut(((id & 0xFFFF) - 1) as usize) {
                        c.statics.push(i as u32);
                    }
                }
            }
            ObjectList::PreCo1 => {
                let Some((min, max)) = st.bounds_xy() else {
                    continue;
                };
                for id in cells_overlapping_xy(block.raw(), min, max) {
                    if let Some(c) = cells.get_mut(((id & 0xFFFF) - 1) as usize) {
                        c.statics.push(i as u32);
                    }
                }
            }
        }
    }

    // ---- per-cell building registration (§3.12(e)'s `CSortCell`) -----------------------
    //
    // A landcell answers `CSortCell::find_transit_cells` when a building stands in
    // it, and "stands in it" is the same XY-overlap question the shadow list above
    // asks of every other static. A building whose shell contributed no geometry at
    // all is registered nowhere — there is nothing to say where it is — and that is
    // reported rather than silently dropped.
    let mut bld_without_geometry = 0usize;
    for (index, portals) in &bld {
        if portals.is_empty() {
            continue;
        }
        let Some((min, max)) = statics[*index].bounds_xy() else {
            bld_without_geometry += 1;
            continue;
        };
        for c in cells.iter_mut() {
            let cx = ((c.id & 0xFFFF) - 1) / CELLS_PER_EDGE as u32;
            let cy = ((c.id & 0xFFFF) - 1) % CELLS_PER_EDGE as u32;
            let (x0, y0) = (cx as f32 * SQUARE_LENGTH, cy as f32 * SQUARE_LENGTH);
            if max[0] >= x0
                && min[0] <= x0 + SQUARE_LENGTH
                && max[1] >= y0
                && min[1] <= y0 + SQUARE_LENGTH
            {
                c.bld_portals.extend_from_slice(portals);
            }
        }
    }

    Ok(BlockCollision {
        did: block,
        buildings_without_geometry: bld_without_geometry,
        cells,
        statics,
        statics_from_scenery,
        // §3.9(b): this build is always the full-detail block (`side_cell_count == 8`),
        // so the reduced-LOD `NOT_WATER` arm never applies here.
        water_type: if all_water {
            WaterKind::Entirely
        } else if any_water {
            WaterKind::Partially
        } else {
            WaterKind::NotWater
        },
        statics_with_geometry: with_geom,
        statics_without_geometry: without_geom,
        buildings,
    })
}

/// **One placed static, resolved for §3.9** — the parts carrying a physics BSP
/// (in the block frame, the object's scale beside them), else the Setup's
/// cylspheres, else its spheres (scaled: `CCylSphere::intersects_sphere(pos,
/// scale, …)`), else nothing — and its §3.8.1 land cells, computed at scale
/// 1.0 as `calc_cross_cells_static` runs before any scale is set.
///
/// `collision.md` §3.12(a) says `CEnvCell::find_collisions` runs
/// `CObjCell::find_obj_collisions` — §3.9's shadow-object loop, *unchanged* —
/// after the cell's own BSP, so an interior cell's statics resolve by exactly
/// this function too, and there is one copy of it.
pub fn static_collision<P: PortalSource>(
    portal: &mut P,
    models: &mut MeshCache,
    placement: &StaticPlacement,
    scale: f32,
    index: u32,
) -> Result<CollStatic, WorldError> {
    let world = &placement.frame;
    let mut parts = Vec::new();
    let mut reg_parts: Vec<RegPart> = Vec::new();
    let mut shapes = Vec::new();
    let mut cylspheres: Vec<CylSphere> = Vec::new();
    match placement.kind {
        StaticKind::GfxObj | StaticKind::Building => {
            if let Some(geom) = models.physics(portal, placement.did)? {
                parts.push(CollPart {
                    frame: *world,
                    scale,
                    geom,
                });
            }
            if let Some(r) = models.registration(portal, placement.did)? {
                reg_parts.push(reg_part(placement.cell, *world, &r));
            }
        }
        StaticKind::Setup => {
            // **Item ST5** — the static's own part array, built at its create from the ONE
            // SETUP store (`world/objects.md` §3.8.0; `CPartArray::CreateSetup` takes the
            // record through `DBObj::Get`) and posed at placement `0x65` (fallback 0 —
            // §3.6.1); each part's GfxObj physics off the ONE GFXOBJ store.
            let setup = models
                .setup(portal, placement.did)?
                .ok_or(WorldError::MissingDid(placement.did))?;
            let a = assemble_at(&setup, PLACEMENT_MEASURE)?;
            let mut frames: Vec<(DataId, Frame)> =
                a.parts.iter().map(|p| (p.gfx, p.frame)).collect();
            // Item ST2 (U69, `physics/animation.md` §3.18 item 4): a `default_anim` static
            // collides on FRAME 0 of it, not on the key.
            if let Some(anim) = setup
                .default_anim
                .map(|d| portal.animation(d))
                .transpose()?
                .flatten()
            {
                if let Some(f0) = anim.part_frame(0) {
                    for (p, f) in frames.iter_mut().zip(&f0.frames) {
                        p.1 = *f;
                    }
                }
            }
            for (gfx, pf) in &frames {
                if let Some(geom) = models.physics(portal, *gfx)? {
                    parts.push(CollPart {
                        // Item ST4 (§3.8.1, A·R418): the scale-1 part origin.
                        frame: combine(world, pf, [1.0; 3]),
                        scale,
                        geom,
                    });
                }
                if let Some(r) = models.registration(portal, *gfx)? {
                    // §3.8.1: registered at scale 1.0, whatever the object's.
                    reg_parts.push(reg_part(placement.cell, combine(world, pf, [1.0; 3]), &r));
                }
            }
            cylspheres = setup.cylspheres.clone();
            if parts.is_empty() {
                if !setup.cylspheres.is_empty() {
                    for c in &setup.cylspheres {
                        shapes.push(CollShape::Cyl {
                            low_pt: place_point(world, scaled(c.low_pt, scale)),
                            radius: c.radius * scale,
                            height: c.height * scale,
                            quat: world.quat,
                        });
                    }
                } else {
                    for sp in &setup.spheres {
                        shapes.push(CollShape::Sphere {
                            center: place_point(world, scaled(sp.center, scale)),
                            radius: sp.radius * scale,
                        });
                    }
                }
            }
        }
    }
    // A landblock static's placement names the BLOCK (`0xXXYYFFFF`) or an
    // outdoor cell; an EnvCell's static names the cell, whose registration is
    // §3.8.1(d′)'s worklist and its caller's (`residency::register_cell_static`).
    let outdoors =
        placement.cell & 0xFFFF == 0xFFFF || ac_types::position::is_outdoor_cell(placement.cell);
    let cells = if outdoors {
        cells_of(
            placement.kind,
            placement.cell,
            world,
            &reg_parts,
            &cylspheres,
        )
    } else {
        Vec::new()
    };
    Ok(CollStatic {
        did: placement.did,
        index,
        scale,
        parts,
        shapes,
        cells,
        building: placement.kind == StaticKind::Building,
    })
}

/// **Item ST6 — one drawn static as §3.9's target**: its parts that carry a physics BSP
/// (each the part's own frame, `gfxobj_scale.z` and its GfxObj record's physics — the
/// store's copy), else its Setup's cylspheres, else its spheres (scaled by the object's
/// scale, `CCylSphere::intersects_sphere(pos, scale, …)`); its land cells the drawn
/// registration's. Nothing is read twice: the part array is the drawn one.
pub(crate) fn static_of<P: PortalSource>(
    portal: &mut P,
    models: &mut MeshCache,
    inst: &crate::block::StaticInstance,
    index: u32,
) -> Result<CollStatic, WorldError> {
    let world = &inst.placement.frame;
    let scale = inst.scale[0];
    let parts: Vec<CollPart> = inst
        .parts
        .iter()
        .filter_map(|p| {
            p.geom.clone().map(|geom| CollPart {
                frame: p.frame,
                scale: p.scale[2],
                geom,
            })
        })
        .collect();
    let mut shapes = Vec::new();
    if parts.is_empty() && inst.placement.kind == StaticKind::Setup {
        if !inst.cylspheres.is_empty() {
            for c in &inst.cylspheres {
                shapes.push(CollShape::Cyl {
                    low_pt: place_point(world, scaled(c.low_pt, scale)),
                    radius: c.radius * scale,
                    height: c.height * scale,
                    quat: world.quat,
                });
            }
        } else if let Some(setup) = models.setup(portal, inst.placement.did)? {
            for sp in &setup.spheres {
                shapes.push(CollShape::Sphere {
                    center: place_point(world, scaled(sp.center, scale)),
                    radius: sp.radius * scale,
                });
            }
        }
    }
    Ok(CollStatic {
        did: inst.placement.did,
        index,
        scale,
        parts,
        shapes,
        cells: inst.land_cells.clone(),
        building: inst.placement.kind == StaticKind::Building,
    })
}

/// The block's cells whose 24 m square an XY box overlaps — the pre-CO1
/// shadow rule, kept for buildings (above) and for [`ObjectList::PreCo1`].
fn cells_overlapping_xy(block: u32, min: [f32; 2], max: [f32; 2]) -> Vec<u32> {
    let mut out = Vec::new();
    for cx in 0..CELLS_PER_EDGE as u32 {
        for cy in 0..CELLS_PER_EDGE as u32 {
            let (x0, y0) = (cx as f32 * SQUARE_LENGTH, cy as f32 * SQUARE_LENGTH);
            if max[0] >= x0
                && min[0] <= x0 + SQUARE_LENGTH
                && max[1] >= y0
                && min[1] <= y0 + SQUARE_LENGTH
            {
                out.push((block & 0xFFFF_0000) | (cx * CELLS_PER_EDGE as u32 + cy + 1));
            }
        }
    }
    out
}

fn reg_part(cell: u32, frame: Frame, r: &GfxReg) -> RegPart {
    RegPart {
        cell,
        frame,
        bbox: r.bbox,
        physics_radius: r.physics_radius,
        drawing_radius: r.drawing_radius,
        always_2d: r.always_2d,
    }
}

fn scaled(p: [f32; 3], s: f32) -> [f32; 3] {
    [p[0] * s, p[1] * s, p[2] * s]
}

fn place_point(f: &Frame, p: [f32; 3]) -> [f32; 3] {
    let r = rotate(f.quat, p);
    [r[0] + f.origin[0], r[1] + f.origin[1], r[2] + f.origin[2]]
}

fn shape_bounds_xy(s: &CollShape) -> ([f32; 2], [f32; 2]) {
    match s {
        CollShape::Sphere { center, radius } => (
            [center[0] - radius, center[1] - radius],
            [center[0] + radius, center[1] + radius],
        ),
        CollShape::Cyl { low_pt, radius, .. } => (
            [low_pt[0] - radius, low_pt[1] - radius],
            [low_pt[0] + radius, low_pt[1] + radius],
        ),
        CollShape::Poly(p) => {
            let mut min = [f32::INFINITY; 2];
            let mut max = [f32::NEG_INFINITY; 2];
            for v in p.verts {
                for k in 0..2 {
                    min[k] = min[k].min(v[k]);
                    max[k] = max[k].max(v[k]);
                }
            }
            (min, max)
        }
    }
}

/// §3.6/§3.7: compose a Setup part frame with the object's world frame — re-exported
/// so callers can place additional geometry the same way the block loader does.
pub fn compose(object: &Frame, part: &Frame) -> Frame {
    combine(object, part, [1.0; 3])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_triangle_planes_upward_whatever_its_winding() {
        let a = CollPoly::new([0.0, 0.0, 5.0], [1.0, 0.0, 5.0], [0.0, 1.0, 5.0]).unwrap();
        let b = CollPoly::new([0.0, 0.0, 5.0], [0.0, 1.0, 5.0], [1.0, 0.0, 5.0]).unwrap();
        assert_eq!(a.normal, [0.0, 0.0, 1.0]);
        assert_eq!(b.normal, [0.0, 0.0, 1.0]);
        // n·p + d = 0 on the surface.
        assert!((a.normal[2] * 5.0 + a.d).abs() < 1e-6);
        assert!((b.d - a.d).abs() < 1e-6);
    }

    #[test]
    fn a_degenerate_triangle_has_no_plane() {
        assert!(CollPoly::new([0.0; 3], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]).is_none());
    }

    #[test]
    fn water_types_are_16_to_20() {
        assert!(!is_water_type(15));
        assert!(is_water_type(16));
        assert!(is_water_type(20));
        assert!(!is_water_type(21));
    }
}

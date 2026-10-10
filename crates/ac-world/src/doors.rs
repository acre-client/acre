//! Where a building's doors are: the `CBldPortal` arrays of one landblock,
//! resolved into doorways a body could walk through.
//!
//! `physics/collision.md` §3.12(e) is the mechanism — `CSortCell` forwards to
//! `CBuildingObj::find_building_transit_cells`, which walks the array and asks
//! `CEnvCell::check_building_transit` — and this is the *data* side of it,
//! extracted once so the offline gate and the live probe leg ask the same
//! question of the same records.
//!
//! # What a "door" is here, and what it is not
//!
//! A `CBldPortal` names an interior cell and a portal index in it. The doorway
//! itself is that cell's own `CCellPortal` whose `other_cell_id` is
//! `0xFFFFFFFF` — the portal to the outside — and its polygon is the opening.
//! Retail's are usually *threshold* cells: half a metre deep, with exactly two
//! portals, one to the outside and one to the room.
//!
//! **The normal's SENSE is not decided here.** A threshold cell's own vertex
//! centroid sits within 25 cm of both its faces, so its shape cannot say which
//! side the building is on, and neither can the cell its other portal leads to
//! when that is another threshold. Deciding it takes a collision surface — a
//! body stands in the open on one side and under the shell on the other — which
//! is `ac_physics::collide::doors`.
//!
//! **Nor is "can a body use it".** An interior cell's portals to the outside
//! include first-floor openings and windows; one of Holtburg's is 0.72 x 1.68 m
//! with its sill four metres above the ground floor. [`BuildingDoor::sill`] is
//! carried so the caller can ask, against the body's own step-up height rather
//! than a number invented here.

use ac_dat::landblock::{LandBlock, LandBlockInfo};
use ac_types::DataId;

use crate::block::{CellSource, MeshCache, PortalSource};
use crate::envcell::CellManager;
use crate::envcoll::EnvCellCollision;
use crate::WorldError;

/// One doorway of one building, in the block's own frame.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildingDoor {
    /// The `CBldPortal`'s `other_cell_id`, expanded to a full cell id.
    pub interior_cell: u32,
    /// `CBldPortal::other_portal_id`. Always `>= 0` here — a negative one is
    /// what `check_building_transit` returns immediately on, so it never
    /// becomes a door.
    pub other_portal_id: i16,
    /// The doorway polygon's centroid.
    pub mouth: [f32; 3],
    /// The doorway plane's unit normal. **Either sense** — see the module docs.
    pub normal: [f32; 3],
    /// The lowest point of the doorway polygon: its sill.
    pub sill: f32,
}

/// Every usable-looking doorway in one landblock, with the interior cells each
/// one's visible set needs.
///
/// "Usable-looking" is only the record-level filter: a non-negative
/// `other_portal_id`, an interior cell that resolves, and an outside portal
/// whose polygon is a wall opening rather than a floor or ceiling hole. Whether
/// a body can actually reach it is the caller's question.
pub fn doors_in_block<C: CellSource, P: PortalSource>(
    cell: &mut C,
    portal: &mut P,
    cells: &mut CellManager,
    models: &mut MeshCache,
    block: u32,
) -> Result<Vec<(BuildingDoor, Vec<EnvCellCollision>)>, WorldError> {
    let mut out = Vec::new();
    let lb_did = DataId::new((block << 16) | 0xFFFF);
    let Some(bytes) = cell.record(lb_did)? else {
        return Ok(out);
    };
    let lb = LandBlock::parse(&bytes)?;
    if !lb.has_info() {
        return Ok(out);
    }
    let Some(ib) = cell.record(lb.info_did())? else {
        return Ok(out);
    };
    let lbi = LandBlockInfo::parse(&ib)?;
    for b in &lbi.buildings {
        // Item U189: a building whose origin projects to no cell of the block is
        // destroyed (`world/scenery.md` §3.4 step 6) — no doorway of it exists.
        if crate::block::building_sort_cell(lb_did.raw(), b.frame.origin).is_none() {
            continue;
        }
        for p in &b.portals {
            // `CEnvCell::check_building_transit`'s own first line.
            if p.other_portal_id < 0 {
                continue;
            }
            let id = lbi.cell_did(p.other_cell_low).raw();
            // Item ST8: the cell and its set off the ONE CELL store — each record's
            // physics face.
            let cells: Vec<EnvCellCollision> = cells
                .physics_set(cell, portal, id, models)?
                .iter()
                .map(|c| (*c.physics).clone())
                .collect();
            let Some(this) = cells.iter().find(|c| c.id == id) else {
                continue;
            };
            let Some((mouth, normal, sill)) = outside_mouth(this) else {
                continue;
            };
            out.push((
                BuildingDoor {
                    interior_cell: id,
                    other_portal_id: p.other_portal_id,
                    mouth,
                    normal,
                    sill,
                },
                cells,
            ));
        }
    }
    Ok(out)
}

/// The doorway of an interior cell: the centroid, plane normal and sill of its
/// `0xFFFFFFFF` `CCellPortal`'s polygon, in the block's frame.
fn outside_mouth(c: &EnvCellCollision) -> Option<([f32; 3], [f32; 3], f32)> {
    let p = c
        .portals
        .iter()
        .find(|p| p.other_cell_id == 0xFFFF_FFFF && p.poly.is_some())?;
    let poly = p.poly.as_ref()?;
    let (o, q) = (c.origin, c.quat);
    let to_world = |v: [f32; 3]| {
        let r = crate::assembly::rotate(q, v);
        [r[0] + o[0], r[1] + o[1], r[2] + o[2]]
    };
    let n = crate::assembly::rotate(q, poly.normal);
    // A door is a wall opening: a normal that points up or down is a floor or a
    // ceiling hole and is not something to walk through.
    if n[2].abs() > 0.5 {
        return None;
    }
    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if !len.is_finite() || len <= 0.0 {
        return None;
    }
    let sill = poly
        .verts
        .iter()
        .map(|v| to_world(*v)[2])
        .fold(f32::MAX, f32::min);
    Some((
        to_world(poly.centroid()),
        [n[0] / len, n[1] / len, n[2] / len],
        sill,
    ))
}

/// The mean of a cell's physics vertices — a point that is inside it, in the
/// cell's own frame. Offered beside the doors because a caller deciding which
/// side of a doorway is outside will want it.
pub fn cell_centre(c: &EnvCellCollision) -> [f32; 3] {
    let mut sum = [0.0f64; 3];
    let mut n = 0.0f64;
    for p in &c.polys {
        for v in &p.verts {
            sum[0] += f64::from(v[0]);
            sum[1] += f64::from(v[1]);
            sum[2] += f64::from(v[2]);
            n += 1.0;
        }
    }
    if n == 0.0 {
        return [0.0; 3];
    }
    [
        (sum[0] / n) as f32,
        (sum[1] / n) as f32,
        (sum[2] / n) as f32,
    ]
}

/// Every interior cell one landblock's buildings can be entered through: the
/// `other_cell_id` of each `CBldPortal` whose `other_portal_id` is non-negative,
/// deduplicated, in record order.
///
/// This is the same walk [`doors_in_block`] makes, stopped one step earlier —
/// **no geometry, no `Environment`, no "is it a wall opening" filter** — because
/// it answers a different question. `doors_in_block` asks *where can a body walk
/// in*; this asks *which cells must be resident for the question to be askable
/// at all*.
///
/// `physics/collision.md` §3.12(e) is why the distinction matters:
/// `CEnvCell::check_building_transit` resolves each entry through
/// `CBldPortal::GetOtherCell` → `CEnvCell::GetVisible`, and **an interior cell
/// that is not resident is skipped with no portal-plane fallback** — unlike
/// §3.12(d)'s absent *neighbour*, which still gets one. So a client whose
/// residency policy loads a landblock's terrain and statics but none of its
/// buildings' cells cannot cross a doorway at all: the body walks into the
/// building still holding the outdoor landcell id.
///
/// Cheap on purpose — one `LandBlock` and one `LandBlockInfo` record, no
/// `Environment` parse — so a residency policy can call it for every block it
/// loads.
pub fn building_transit_cells<C: CellSource>(
    cell: &mut C,
    block: u32,
) -> Result<Vec<u32>, WorldError> {
    let mut out: Vec<u32> = Vec::new();
    let lb_did = DataId::new((block << 16) | 0xFFFF);
    let Some(bytes) = cell.record(lb_did)? else {
        return Ok(out);
    };
    let lb = LandBlock::parse(&bytes)?;
    if !lb.has_info() {
        return Ok(out);
    }
    let Some(ib) = cell.record(lb.info_did())? else {
        return Ok(out);
    };
    let lbi = LandBlockInfo::parse(&ib)?;
    for b in &lbi.buildings {
        // Item U189: a building whose origin projects to no cell of the block is
        // destroyed (`world/scenery.md` §3.4 step 6) — no doorway of it exists.
        if crate::block::building_sort_cell(lb_did.raw(), b.frame.origin).is_none() {
            continue;
        }
        for p in &b.portals {
            // `CEnvCell::check_building_transit`'s own first line.
            if p.other_portal_id < 0 {
                continue;
            }
            let id = lbi.cell_did(p.other_cell_low).raw();
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    Ok(out)
}

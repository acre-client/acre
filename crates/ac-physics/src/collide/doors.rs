//! Which side of a doorway is OUTSIDE, and whether a body can walk in from
//! there — the half of `world/doors.md`'s question that needs a collision
//! surface rather than a record.
//!
//! `ac_world::doors` reads the `CBldPortal` arrays and hands back a doorway
//! polygon with a normal of **either sense**. Deciding the sense is not a
//! geometry problem: a retail door is a *threshold* cell half a metre deep, so
//! its own shape sits within 25 cm of both faces. What decides it is the world —
//! on the outside a body settles on terrain with nothing over it, and inside a
//! building's footprint it settles under the shell with metres of it overhead —
//! and that is a question for [`Landscape`].
//!
//! This module is here and not in a test harness because two callers need the
//! same answer: `cargo xtask parity phys-door` and `acre --probe-door`. A
//! live leg and its offline gate that pick their door by different rules are
//! two tests of two different things (`CLAUDE.md`: a gate that runs a different
//! path than production proves nothing about production).

use glam::Vec3;

use ac_types::frame::Frame;
use ac_types::position::Position;
use ac_types::LandcellId;
use ac_world::doors::BuildingDoor;

use super::{Body, Landscape, Sphere};

/// How much penetration still counts as "standing in the open". Not zero: a
/// body resting on a static's physics polygon is tangent to it, and the contact
/// law leaves it there to within the standing offset.
pub const CLEAR_TOL: f32 = 0.01;

/// A doorway with its outward direction settled and its approach checked.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UsableDoor {
    pub interior_cell: u32,
    /// The doorway polygon's centroid, in the block's frame.
    pub mouth: Vec3,
    /// Unit normal pointing OUT of the building.
    pub outward: Vec3,
    /// Where a body stands to approach it: `mouth + outward * approach`,
    /// settled on the ground and with its cell id renormalised.
    pub approach: Position,
}

/// Decide `door`'s outward sense and check that a body can stand `approach_m`
/// out along it and step back toward the opening.
///
/// `None` means this doorway is not one a body on the ground can use — a
/// first-floor opening, a window, a doorway inside a footprint, one whose
/// approach is blocked. That is a fact about the world, and a caller that
/// treats it as a failure will fail on real data.
///
/// The interior cells the door's visible set needs must already be resident in
/// `land`: residency is the caller's policy everywhere else in this crate and
/// it is the caller's here.
pub fn usable_door(
    land: &dyn Landscape,
    block: u32,
    door: &BuildingDoor,
    body: &Body,
    approach_m: f32,
) -> Option<UsableDoor> {
    let mouth = Vec3::from_array(door.mouth);
    let n = Vec3::from_array(door.normal);
    for outward in [n, -n] {
        if let Some(approach) = clear_approach(land, block, mouth, outward, door, body, approach_m)
        {
            return Some(UsableDoor {
                interior_cell: door.interior_cell,
                mouth,
                outward,
                approach,
            });
        }
    }
    None
}

/// A body settled `approach_m` out along `outward` stands outside the building,
/// in the open, on ground it can step off toward the doorway.
fn clear_approach(
    land: &dyn Landscape,
    block: u32,
    mouth: Vec3,
    outward: Vec3,
    door: &BuildingDoor,
    body: &Body,
    approach_m: f32,
) -> Option<Position> {
    let begin = settle(land, block, mouth + outward * approach_m, body)?;

    // **Not inside any interior cell.** The test that actually separates the two
    // sides: a retail ground floor sits at terrain level, so a body standing in
    // a room has no penetration and walks freely, and "clear ground" cannot tell
    // a courtyard from a hall. Being outside every resident cell's BSP can.
    if inside_any_cell(land, &begin, body) {
        return None;
    }
    if land.penetration(&begin, body) > CLEAR_TOL {
        return None;
    }
    // **A doorway a body can step over.** An interior cell's portals to the
    // outside include first-floor openings and windows; the body's own
    // `step_up_height` is the answer to how high a sill it can cross, so this
    // asks that rather than inventing a threshold.
    if door.sill - begin.origin().z > body.step_up_height {
        return None;
    }
    // And it must be able to set off toward the opening at all.
    let dir = flat(-outward);
    let end = Position::new(
        begin.objcell,
        Frame::new(begin.frame.origin + dir * 0.2, begin.frame.quat())?,
    );
    let input = super::transition::TransitionInput {
        mover: Default::default(),
        body: body.clone(),
        contact: true,
        on_walkable: true,
        edge_slide: true,
        step_down: true,
        path_clipped: false,
        gravity: true,
        contact_plane: None,
        last_known: None,
        sliding_normal: None,
        frames_stationary_fall: 0,
        velocity: Vec3::ZERO,
        global_velocity: Vec3::ZERO,
        reduced_edge_slide: false,
        one_level_walk: false,
        keep_contact_when_leaving: false,
        normal_at_candidate: false,
        ethereal_slides: false,
        uncarried_normal: false,
        cap_footprint_probe: false,
        insert: crate::collide::transition::Insert::Transitional,
    };
    match super::transition::transition(&input, &begin, &end, land) {
        Some(r) if !r.blocked => Some(begin),
        _ => None,
    }
}

/// Is the body at `p` inside (or straddling) any resident interior cell?
///
/// The same `CCellStruct::sphere_intersects_cell` question
/// `check_building_transit` asks, over whatever the caller made resident.
pub fn inside_any_cell(land: &dyn Landscape, p: &Position, body: &Body) -> bool {
    for s in body.spheres_at(p.origin()) {
        for c in land.resident_env_cells() {
            let Some(ec) = land.env_cell(c) else { continue };
            let local = Sphere {
                center: ec.frame.global_to_local_vec(s.center - ec.frame.origin),
                radius: s.radius,
            };
            if super::bsp::sphere_intersects_cell(&ec.cell_bsp, &local)
                != super::bsp::CellHit::Outside
            {
                return true;
            }
        }
    }
    false
}

/// Drop a body at `at` in `block` and let the ground-seek put it on the
/// surface, with the cell id renormalised to the one its origin names.
fn settle(land: &dyn Landscape, block: u32, at: Vec3, body: &Body) -> Option<Position> {
    let mut p = Position::new(LandcellId((block << 16) | 1), Frame::from_origin(at));
    if !p.adjust_to_outside() {
        return None;
    }
    let z = land.ground_z(&p)?;
    p.frame.origin.z = z + body.standing_offset();
    Some(p)
}

/// The XY direction of `v`, normalised — a walk is horizontal.
pub fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, v.y, 0.0).normalize_or_zero()
}

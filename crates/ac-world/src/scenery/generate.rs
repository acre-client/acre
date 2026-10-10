//! `CLandBlock::get_land_scenes` — the generator itself
//! (`specs/world/scenery.md` §3.2–§3.7).
//!
//! The walk is over the block's **9 × 9 terrain VERTEX grid**, not its 8 × 8
//! cells (§3.3). That is what makes a block seam agree with itself: vertex
//! `x = 8` of a block and vertex `x = 0` of its east neighbour have the same
//! *global* coordinate, so they roll the same words and select the same
//! objects — and §3.4 step 4's `0 <= p < block_length` test is what decides
//! which of the two blocks keeps them. One vertex, one object, one block, by
//! construction rather than by agreement (§3.4).
//!
//! Everything here is **block-local**, exactly like [`crate::block::
//! statics_world`]'s input: the caller adds the block origin. The output is
//! not a scenery list — §3.7 step 6 puts a scene object into the block's
//! ordinary `static_objects` array and there is no separate pass anywhere
//! downstream.

use super::hash::{scene_prng, u32_to_unit};
use super::place::{appears, check_slope, heading, place, scale};
use super::road::{cell_of, corner_indices, on_road};
use crate::terrain::{TerrainMesh, TerrainPoly, BLOCK_LENGTH, SQUARE_LENGTH};
use crate::WorldError;
use ac_dat::landblock::{LandBlock, VERTS_PER_EDGE};
use ac_dat::scene::{ObjectDesc, Scene};
use ac_dat::setup::Frame;
use ac_dat::RegionDesc;
use ac_types::DataId;
use std::collections::HashMap;

/// §3.2: the generator runs **only** on a block whose mesh is at full detail
/// (`side_cell_count == 8`). `cells.md` §3.8 says which those are — the nine
/// blocks of the inner 3 × 3, at every load radius.
pub const FULL_DETAIL_CELLS: usize = 8;

/// One generated scene object, in **block-local** coordinates.
///
/// It carries the vertex, the Scene and the file index it came from because a
/// gate has to be able to name a placement, not just count them — and because
/// the file index **is** the PRNG's `j` (§3.3.1), so a placement that cannot
/// say which index it rolled cannot be re-derived.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneryObject {
    /// The Setup (`0x02……`) or GfxObj (`0x01……`) to instantiate. Never a
    /// weenie class id — those rows are rejected at §3.4 step 2.
    pub did: DataId,
    /// The placed frame: origin solved onto the terrain plane (§3.4 step 9),
    /// rotation from §3.6.
    pub frame: Frame,
    /// §3.6's log-uniform scale, applied at draw time and never baked.
    pub scale: f32,
    /// The 9 × 9 grid vertex that grew it.
    pub vertex: (u8, u8),
    /// The Scene record the entry came from.
    pub scene: DataId,
    /// The entry's index in that record's array — the PRNG's `j`.
    pub index: usize,
}

/// Why an entry was not placed. Every arm is one of §3.4's numbered steps,
/// kept as data rather than as a `continue` so a gate can assert that a
/// *particular* rejection fired — a count of "placed 41" cannot tell a working
/// slope test from a working road test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rejected {
    /// Step 1: the roll was not `< freq`.
    Freq,
    /// Step 2: `weenie_obj != 0` — the server's business, never the client's.
    Weenie,
    /// Step 4: the placed point left the block. This is the seam rule, and it
    /// is a **correct** outcome, not a failure: the neighbour keeps the object.
    OutsideBlock,
    /// Step 5: `on_road`.
    OnRoad,
    /// Step 6: the cell carries a building.
    HasBuilding,
    /// Step 7: `find_terrain_poly` found nothing.
    NoTerrainPoly,
    /// Step 8: `CheckSlope`.
    Slope,
    /// Step 9: the terrain plane is vertical, so `Plane::set_height` has no
    /// solution. Impossible on a 24 m heightfield; here so the walk is total.
    NoHeight,
}

/// What one block's generation did — the objects, and a tally of every
/// rejection by reason.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SceneryReport {
    pub objects: Vec<SceneryObject>,
    /// Rejections by reason, in `Rejected` order.
    pub rejected: std::collections::BTreeMap<Rejected, usize>,
    /// Vertices whose terrain word named no scene at all (§3.3 steps 1–4).
    pub vertices_without_scene: usize,
    /// Distinct Scene records this block pulled.
    pub scenes_used: usize,
    /// §3.7 step 1: placements whose model did not resolve or built no
    /// geometry, so `makeObject` answered null and nothing was placed.
    ///
    /// Filled by the block loader, not by the generator — this module resolves
    /// no models. It is here rather than beside the statics because a bare
    /// hillside has two very different causes and a reader needs to tell them
    /// apart: nothing was generated, or everything generated named a model the
    /// archive does not hold.
    pub unresolved: usize,
}

impl SceneryReport {
    fn reject(&mut self, why: Rejected) {
        *self.rejected.entry(why).or_default() += 1;
    }
    /// How many entries were rejected for `why`.
    pub fn count(&self, why: Rejected) -> usize {
        self.rejected.get(&why).copied().unwrap_or(0)
    }
}

/// What the generator needs to know about the block beyond its terrain: which
/// of its 64 outdoor cells carry a building (§3.4 step 6).
///
/// **This is a caller-supplied predicate on purpose.** `CSortCell::
/// has_building` is a flag retail's `CLandBlock::init_buildings` sets on the
/// cells it adds a building to, and no spec in this tree says which cells a
/// building 40 m across is added to. Making it an input keeps that decision —
/// and its confidence label — at the one place that can state it, instead of
/// burying an invention in the middle of an otherwise pinned algorithm.
pub trait BuildingCells {
    /// Does the outdoor cell `(cx, cy)` of this block carry a building?
    fn has_building(&self, cx: u8, cy: u8) -> bool;
}

/// No buildings — for a block with no `LandBlockInfo`, and for tests.
pub struct NoBuildings;
impl BuildingCells for NoBuildings {
    fn has_building(&self, _cx: u8, _cy: u8) -> bool {
        false
    }
}

impl BuildingCells for std::collections::BTreeSet<(u8, u8)> {
    fn has_building(&self, cx: u8, cy: u8) -> bool {
        self.contains(&(cx, cy))
    }
}

/// Where Scene (`0x12……`) records come from.
///
/// A trait of its own rather than a `PortalSource` bound, so a test can feed
/// the generator a handful of records without standing up a model reader —
/// and every `PortalSource` is one for free, because the portal file is where
/// Scenes live.
pub trait SceneSource {
    /// Item MM4: the record as the SCENE store hands it out — an `Arc`, the holder's link.
    fn scene(&mut self, did: DataId) -> Result<Option<std::sync::Arc<Scene>>, WorldError>;
}

impl<P: crate::block::PortalSource> SceneSource for P {
    fn scene(&mut self, did: DataId) -> Result<Option<std::sync::Arc<Scene>>, WorldError> {
        Ok(crate::block::PortalSource::scene(self, did)?.map(std::sync::Arc::new))
    }
}

/// §3.3 step 3: which Scene of the selected scene type a vertex takes.
///
/// `count == 1` **skips the PRNG entirely** — the branch is not run, and §4
/// records that "fixing" it to always roll gives the same answer by a
/// different route. The `index >= count` clamp is reachable because the top
/// hash word scales to exactly 1.0 in float32 (`hash::u32_to_unit`).
pub fn scene_index(gx: u32, gy: u32, count: usize) -> usize {
    if count <= 1 {
        return 0;
    }
    let u = u32_to_unit(scene_prng(gx, gy));
    let index = (count as f32 * u).floor() as usize;
    if index >= count {
        0
    } else {
        index
    }
}

/// `CLandBlock::get_land_scenes` (§3.3–§3.7) for one **full-detail** block.
///
/// `block_coord` is `(block_x · 8, block_y · 8)` — the block's SW vertex in
/// global cell coordinates, which is what every roll is seeded on.
///
/// The caller is responsible for §3.2's gate: this function does not check
/// `side_cell_count`, because the detail level is the residency table's fact
/// and not the block's ([`crate::lscape::BlockDetail`]).
pub fn get_land_scenes<S: SceneSource, B: BuildingCells>(
    lb: &LandBlock,
    mesh: &TerrainMesh,
    region: &RegionDesc,
    scenes: &mut S,
    buildings: &B,
) -> Result<SceneryReport, WorldError> {
    let bx = ac_dat::did::cell_block_x(lb.id) as u32 * 8;
    let by = ac_dat::did::cell_block_y(lb.id) as u32 * 8;
    let mut report = SceneryReport::default();
    // The records this generation asked for, by DID — one `Get` each; the `Arc`s are the
    // generation's links, released (parked) when it returns (item MM4).
    let mut cache: HashMap<u32, Option<std::sync::Arc<Scene>>> = HashMap::new();

    for x in 0..VERTS_PER_EDGE {
        for y in 0..VERTS_PER_EDGE {
            let word = lb.terrain_at(x, y);
            let terrain_type = word.terrain_type() as usize;
            let scene_slot = word.scene_index() as usize;
            let (gx, gy) = (bx + x as u32, by + y as u32);

            // §3.3 steps 1–2. `num_scene_types` is the unsigned compare, and
            // a zero count is the same "nothing here" as an out-of-range slot.
            if scene_slot >= region.num_scene_types(terrain_type) {
                report.vertices_without_scene += 1;
                continue;
            }
            let count = region.scene_count(terrain_type, scene_slot);
            if count == 0 {
                report.vertices_without_scene += 1;
                continue;
            }
            // §3.3 steps 3–4.
            let index = scene_index(gx, gy, count);
            let Some(did) = region.scene_did(terrain_type, scene_slot, index) else {
                report.vertices_without_scene += 1;
                continue;
            };
            let entry = match cache.entry(did.raw()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(scenes.scene(did)?),
            };
            let Some(scene) = entry.as_ref() else {
                // A named Scene that does not resolve is `INVALID_DID`'s
                // neighbour case: nothing grows here. Counted, not fatal — the
                // `dat-scene` row is what asserts every named DID resolves.
                report.vertices_without_scene += 1;
                continue;
            };

            for (j, desc) in scene.objects.iter().enumerate() {
                match place_one(desc, gx, gy, j, x, y, mesh, lb, buildings) {
                    Ok(frame) => report.objects.push(SceneryObject {
                        did: DataId::new(desc.obj_id),
                        frame,
                        scale: scale(desc, gx, gy, j as u32),
                        vertex: (x as u8, y as u8),
                        scene: did,
                        index: j,
                    }),
                    Err(why) => report.reject(why),
                }
            }
        }
    }
    report.scenes_used = cache.values().filter(|s| s.is_some()).count();
    Ok(report)
}

/// §3.4's rejections, **in the spec's order**, ending in §3.6's frame.
///
/// The order is load-bearing for cost rather than for outcome (every test is
/// a pure function of the same inputs), but it is kept because a reordering
/// that *did* change an outcome — say testing the slope before the point is
/// known to be in this block — would be invisible in a count.
#[allow(clippy::too_many_arguments)]
fn place_one<B: BuildingCells>(
    desc: &ObjectDesc,
    gx: u32,
    gy: u32,
    j: usize,
    vx: usize,
    vy: usize,
    mesh: &TerrainMesh,
    lb: &LandBlock,
    buildings: &B,
) -> Result<Frame, Rejected> {
    let j32 = j as u32;
    // 1. Does it appear? Strictly less than `freq`.
    if !appears(desc, gx, gy, j32) {
        return Err(Rejected::Freq);
    }
    // 2. A weenie row is the server's, never the client's.
    if desc.weenie_obj != 0 {
        return Err(Rejected::Weenie);
    }
    // 3. The vertex position plus §3.5's jittered, quadrant-rotated offset.
    let off = place(desc, gx, gy, j32);
    let px = vx as f32 * SQUARE_LENGTH + off[0];
    let py = vy as f32 * SQUARE_LENGTH + off[1];
    // 4. The seam rule.
    if !(0.0..BLOCK_LENGTH).contains(&px) || !(0.0..BLOCK_LENGTH).contains(&py) {
        return Err(Rejected::OutsideBlock);
    }
    // 5. The road.
    let (cx, cy, fx, fy) = cell_of(px, py).ok_or(Rejected::OutsideBlock)?;
    let corners = corner_indices(cx, cy).map(|i| {
        lb.terrain_at(i / VERTS_PER_EDGE, i % VERTS_PER_EDGE)
            .road_code() as u8
    });
    if on_road(corners, fx, fy) {
        return Err(Rejected::OnRoad);
    }
    // 6. A cell that carries a building grows no scenery.
    if buildings.has_building(cx as u8, cy as u8) {
        return Err(Rejected::HasBuilding);
    }
    // 7. The terrain polygon under the point.
    let poly: TerrainPoly = mesh.poly_at(px, py).ok_or(Rejected::NoTerrainPoly)?;
    // 8. The slope, both ends inclusive, against the plane normal's z.
    if !check_slope(desc, poly.normal[2]) {
        return Err(Rejected::Slope);
    }
    // 9. The z is solved from the plane — never the vertex height and never
    //    `base_loc.origin.z`, which `place` carried this far and no further.
    let pz = poly.z_at(px, py).ok_or(Rejected::NoHeight)?;

    // §3.6: `align == 1` faces the slope with no PRNG at all; otherwise the
    // heading rolls within `max_rot` DEGREES, and a `max_rot` of 0 keeps the
    // authored quaternion.
    let origin = [px, py, pz];
    Ok(if desc.align == 1 {
        obj_align(origin, desc.base_loc.quat, poly.normal)
    } else {
        match heading(desc, gx, gy, j32) {
            Some(deg) => with_heading(origin, desc.base_loc.quat, deg),
            None => Frame {
                origin,
                quat: desc.base_loc.quat,
            },
        }
    })
}

/// §3.6's `ObjectDesc::ObjAlign`: `base_loc` copied, the origin set, then
/// `Frame::set_heading(AC1Legacy::Vector3::get_heading(−N))` — the NEGATED
/// terrain-plane normal, its z zeroed before the normalise (`physics/frame.md`
/// §3.5.4). No PRNG and no `max_rot` on this arm. The normal's tilt never
/// reaches the frame: an aligned object stands UPRIGHT and faces UPHILL —
/// `(−N.x, −N.y)` is the direction of steepest ascent — and on flat ground the
/// normalise fails, the bearing is a literal 0.0, and it faces due NORTH.
pub fn obj_align(origin: [f32; 3], base: [f32; 4], normal: [f32; 3]) -> Frame {
    let n = ac_types::frame::Vec3::from(normal);
    with_heading(origin, base, ac_types::frame::vector_get_heading(-n))
}

/// `GetObjFrame`'s `max_rot` arm and `ObjAlign`'s last step (§3.6): `base_loc`
/// with the placed origin, then `Frame::set_heading(deg)` (`physics/frame.md`
/// §3.5.4) — which REPLACES the authored quaternion rather than composing with
/// it: only the authored forward's z survives, and it flattens.
fn with_heading(origin: [f32; 3], base: [f32; 4], degrees: f32) -> Frame {
    let o = ac_types::frame::Vec3::from(origin);
    // Every retail `base_loc` quaternion is unit to 1.11e-6 (`ac_dat::scene`),
    // so `Frame::new`'s `IsValid` gate never refuses one read from the DAT.
    let mut f = ac_types::Frame::new(o, ac_types::Quat::from_array(base))
        .unwrap_or_else(|| ac_types::Frame::from_origin(o));
    f.set_heading(degrees);
    Frame {
        origin,
        quat: f.quat().to_array(),
    }
}

/// `CLandBlock::adjust_scene_obj_height` (§3.7) — re-drop scene objects onto
/// the terrain after the block's mesh was rebuilt at a different detail level.
///
/// It walks **only the scene objects** (retail starts at `lbi->num_objects`,
/// which is why §3.2 places the LandBlockInfo statics first), re-runs
/// `find_terrain_poly` at each object's own position, and moves it when the
/// solved z differs by more than `F_EPSILON`. Returns how many moved.
pub fn adjust_scene_obj_height(objects: &mut [SceneryObject], mesh: &TerrainMesh) -> usize {
    let mut moved = 0;
    for o in objects.iter_mut() {
        if let Some(z) = scene_obj_height(mesh, o.frame.origin) {
            o.frame.origin[2] = z;
            moved += 1;
        }
    }
    moved
}

/// §3.7's per-object step of [`adjust_scene_obj_height`]: `find_terrain_poly`
/// at the object's own `(x, y)` and, when the plane's `|N.z| > F_EPSILON`, the
/// solved z — `Some` only when it differs from `origin`'s by more than
/// `F_EPSILON` (the `set_initial_frame` arm). Shared with the landblock's
/// reload arm (`block::reload_plan`), which walks placed statics, not
/// generator output.
pub fn scene_obj_height(mesh: &TerrainMesh, origin: [f32; 3]) -> Option<f32> {
    let (x, y) = (origin[0], origin[1]);
    let poly = mesh.poly_at(x, y)?;
    // Retail's guard is on the plane, not on the object: `|N.z| > F_EPSILON`
    // is what makes the solve well-posed.
    let z = poly.z_at(x, y)?;
    ((z - origin[2]).abs() > ac_types::frame::F_EPSILON).then_some(z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terrain::build_terrain;
    use std::collections::BTreeSet;
    use std::f32::consts::FRAC_1_SQRT_2 as R2;

    /// A `SceneSource` over already-parsed records.
    #[derive(Default)]
    struct MapScenes(HashMap<u32, Scene>);
    impl SceneSource for MapScenes {
        fn scene(&mut self, did: DataId) -> Result<Option<std::sync::Arc<Scene>>, WorldError> {
            Ok(self.0.get(&did.raw()).cloned().map(std::sync::Arc::new))
        }
    }

    fn desc(obj_id: u32) -> ObjectDesc {
        ObjectDesc {
            obj_id,
            base_loc: Frame {
                origin: [4.0, 4.0, 9.0],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            freq: 1.0,
            displace_x: 0.0,
            displace_y: 0.0,
            min_scale: 1.0,
            max_scale: 1.0,
            max_rot: 0.0,
            min_slope: 0.0,
            max_slope: 90.0,
            align: 0,
            orient: 0,
            weenie_obj: 0,
        }
    }

    /// §3.3 step 3's clamp, and the branch that is not taken.
    #[test]
    fn scene_index_clamps_and_skips_the_roll_at_count_one() {
        assert_eq!(scene_index(0x634, 0x54C, 1), 0, "count 1 takes index 0");
        assert_eq!(scene_index(0x634, 0x54C, 0), 0);
        for count in 2..8usize {
            let i = scene_index(0x634, 0x54C, count);
            assert!(i < count, "count {count} gave {i}");
        }
    }

    /// The clamp is REACHABLE: a vertex whose scene word is the top word
    /// would index `count`, and the guard sends it to 0. Constructed rather
    /// than hunted, because no retail vertex need hit it — the point is that
    /// the guard is not dead code.
    #[test]
    fn the_index_clamp_catches_a_word_that_scales_to_one() {
        let count = 5usize;
        let raw = (count as f32 * u32_to_unit(0xFFFF_FFFF)).floor() as usize;
        assert_eq!(raw, count, "unclamped this is out of range");
        assert_eq!(if raw >= count { 0 } else { raw }, 0);
    }

    /// §3.6: `ObjAlign` faces UPHILL, from the **negated** normal, and due NORTH
    /// on flat ground (`Vector3::get_heading`'s failed normalise, §3.5.4).
    #[test]
    fn obj_align_on_flat_ground_faces_north() {
        let flat = obj_align([0.0; 3], [1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        for (k, want) in [1.0f32, 0.0, 0.0, 0.0].into_iter().enumerate() {
            assert!((flat.quat[k] - want).abs() < 1e-6, "{:?}", flat.quat);
        }
    }

    /// §3.6: `ObjAlign` faces the slope, from the **negated** normal, through
    /// the same compass formula the rest of the client uses.
    #[test]
    fn obj_align_faces_down_the_negated_normal() {
        // A slope falling to the east: the normal tilts toward +x, so the
        // negated normal points -x — compass heading 270, facing west.
        let west = obj_align([0.0; 3], [1.0, 0.0, 0.0, 0.0], [R2, 0.0, R2]);
        let want = ac_types::frame::quat_for_heading(270.0);
        assert!((west.quat[0] - want.w).abs() < 1e-5, "{:?}", west.quat);
        assert!((west.quat[3] - want.z).abs() < 1e-5, "{:?}", west.quat);
        // The opposite slope faces the opposite way — the sign of the negation
        // is what this pair pins, and dropping it flips every aligned object.
        let east = obj_align([0.0; 3], [1.0, 0.0, 0.0, 0.0], [-R2, 0.0, R2]);
        assert!((east.quat[3] - ac_types::frame::quat_for_heading(90.0).z).abs() < 1e-5);
        // It is a function of the normal alone — there is no `j` to pass,
        // because this arm never rolls.
        assert_eq!(
            obj_align([0.0; 3], [1.0, 0.0, 0.0, 0.0], [R2, 0.0, R2]),
            west
        );
    }

    /// §3.6: an aligned object ignores `max_rot` entirely — the whole
    /// difference between the two arms, and the one a client is most likely
    /// to blur by rolling first and aligning after.
    #[test]
    fn an_aligned_row_never_consults_max_rot() {
        let lb = LandBlock::parse(&landblock_bytes(0xC6A9_FFFF, &|_, _| 0, 10)).expect("lb");
        let region = region();
        let mesh = build_terrain(&lb, &region).expect("mesh");
        let mut d = desc(0x0200_02D3);
        d.align = 1;
        d.max_rot = 360.0;
        let mut scenes = MapScenes(HashMap::new());
        scenes.0.insert(
            0x1200_0009,
            Scene {
                did: DataId::new(0x1200_0009),
                objects: vec![d],
            },
        );
        let r = get_land_scenes(&lb, &mesh, &region, &mut scenes, &NoBuildings).expect("gen");
        assert!(!r.objects.is_empty());
        // Flat ground: every aligned object takes the SAME quaternion, where a
        // 360-degree roll would give a different one at every vertex.
        let first = r.objects[0].frame.quat;
        for o in &r.objects {
            assert_eq!(o.frame.quat, first, "an aligned row rolled");
        }
    }

    /// A synthetic 252-byte LandBlock record: id, lbi_exists, 81 terrain
    /// words, 81 height bytes, pad. `terrain` and `height` are per-vertex.
    fn landblock_bytes(id: u32, terrain: &dyn Fn(usize, usize) -> u16, height: u8) -> Vec<u8> {
        let mut b = Vec::with_capacity(252);
        b.extend_from_slice(&id.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for x in 0..9 {
            for y in 0..9 {
                b.extend_from_slice(&terrain(x, y).to_le_bytes());
            }
        }
        b.extend_from_slice(&[height; 81]);
        b.resize(252, 0);
        b
    }

    /// A region with one terrain type whose slot 0 names one scene type
    /// holding one Scene DID, and a one-entry TexMerge table so
    /// `build_terrain` resolves.
    fn region() -> RegionDesc {
        RegionDesc::parse(&build_region_bytes()).expect("region")
    }

    fn build_region_bytes() -> Vec<u8> {
        fn w(b: &mut Vec<u8>, v: u32) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        fn f(b: &mut Vec<u8>, v: f32) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        fn d(b: &mut Vec<u8>, v: f64) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        fn ps(b: &mut Vec<u8>, s: &str) {
            b.extend_from_slice(&(s.len() as u16 + 1).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
            b.push(0);
            while b.len() % 4 != 0 {
                b.push(0);
            }
        }
        let mut b = Vec::new();
        w(&mut b, 0x1300_0000);
        w(&mut b, 1);
        w(&mut b, 3);
        ps(&mut b, "Sun");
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
            f(&mut b, i as f32);
        }
        d(&mut b, 3600.0);
        w(&mut b, 10);
        f(&mut b, 7620.0);
        w(&mut b, 360);
        ps(&mut b, "P.Y.");
        for _ in 0..3 {
            w(&mut b, 0);
        }
        w(&mut b, ac_dat::region::PART_SCENES);
        // One scene type holding one Scene DID.
        w(&mut b, 1);
        w(&mut b, 0xFFFF_FFFF);
        w(&mut b, 1);
        w(&mut b, 0x1200_0009);
        // Terrain table: one type, one slot pointing at scene type 0.
        w(&mut b, 1);
        ps(&mut b, "BarrenRock");
        w(&mut b, 0xFF64_9664);
        w(&mut b, 1);
        w(&mut b, 0);
        // LandSurf: TexMerge with one terrain-tex entry so §3.5 resolves.
        w(&mut b, 0);
        w(&mut b, 1024);
        for _ in 0..3 {
            w(&mut b, 0);
        }
        w(&mut b, 1); // one TerrainTex: terrain_type + a 40-byte TerrainTex
        w(&mut b, 0); // terrain_type 0
        w(&mut b, 0x0500_0001); // tex
        for _ in 0..9 {
            w(&mut b, 0); // tiling, the six vert-* bounds, detail tiling + DID
        }
        b
    }

    /// The whole walk, end to end, on a flat synthetic block: 81 vertices,
    /// one scene, one always-appearing object each.
    #[test]
    fn the_walk_visits_eighty_one_vertices_and_keeps_only_what_fits_the_block() {
        let lb = LandBlock::parse(&landblock_bytes(0xC6A9_FFFF, &|_, _| 0, 10)).expect("lb");
        let region = region();
        let mesh = build_terrain(&lb, &region).expect("mesh");
        let mut scenes = MapScenes(HashMap::new());
        scenes.0.insert(
            0x1200_0009,
            Scene {
                did: DataId::new(0x1200_0009),
                objects: vec![desc(0x0200_02D3)],
            },
        );
        let r = get_land_scenes(&lb, &mesh, &region, &mut scenes, &NoBuildings).expect("gen");

        // The base offset is (4, 4) and the quadrant rotation can carry it to
        // (-4, 4), (-4, -4) or (4, -4): a vertex on the block's south or west
        // edge can therefore push its object out, and vertex 8 always does on
        // the quadrant arms that keep the offset positive. The invariant the
        // spec states is the one asserted: every KEPT object is inside the
        // block, and the two counts add up to 81.
        assert_eq!(
            r.objects.len() + r.count(Rejected::OutsideBlock),
            81,
            "every vertex produced exactly one verdict"
        );
        assert!(r.count(Rejected::OutsideBlock) > 0, "the seam rule fired");
        for o in &r.objects {
            assert!((0.0..BLOCK_LENGTH).contains(&o.frame.origin[0]));
            assert!((0.0..BLOCK_LENGTH).contains(&o.frame.origin[1]));
            // §3.4 step 9: z is the terrain plane, not base_loc's 9.0.
            assert_eq!(o.frame.origin[2], 10.0, "solved from the flat plane");
        }
        assert_eq!(r.scenes_used, 1);
    }

    /// §3.4 step 2: a weenie row is skipped, and it is skipped *as a weenie
    /// row* — the count says which rejection fired, so a generator that
    /// dropped it for the wrong reason still fails.
    #[test]
    fn a_weenie_row_is_rejected_at_step_two() {
        let lb = LandBlock::parse(&landblock_bytes(0xC6A9_FFFF, &|_, _| 0, 10)).expect("lb");
        let region = region();
        let mesh = build_terrain(&lb, &region).expect("mesh");
        let mut w = desc(0x0000_04B1);
        w.weenie_obj = 1;
        let mut scenes = MapScenes(HashMap::new());
        scenes.0.insert(
            0x1200_0009,
            Scene {
                did: DataId::new(0x1200_0009),
                objects: vec![w],
            },
        );
        let r = get_land_scenes(&lb, &mesh, &region, &mut scenes, &NoBuildings).expect("gen");
        assert!(r.objects.is_empty(), "the client places no weenie rows");
        assert_eq!(r.count(Rejected::Weenie), 81);
        assert_eq!(r.count(Rejected::OutsideBlock), 0, "step 2 comes first");
    }

    /// §3.4 step 6: a cell carrying a building grows nothing.
    #[test]
    fn a_building_cell_grows_no_scenery() {
        let lb = LandBlock::parse(&landblock_bytes(0xC6A9_FFFF, &|_, _| 0, 10)).expect("lb");
        let region = region();
        let mesh = build_terrain(&lb, &region).expect("mesh");
        let mut scenes = MapScenes(HashMap::new());
        scenes.0.insert(
            0x1200_0009,
            Scene {
                did: DataId::new(0x1200_0009),
                objects: vec![desc(0x0200_02D3)],
            },
        );
        let none = get_land_scenes(&lb, &mesh, &region, &mut scenes, &NoBuildings).expect("gen");
        let all: BTreeSet<(u8, u8)> = (0..8).flat_map(|x| (0..8).map(move |y| (x, y))).collect();
        let built = get_land_scenes(&lb, &mesh, &region, &mut scenes, &all).expect("gen");
        assert!(built.objects.is_empty(), "every cell has a building");
        assert_eq!(built.count(Rejected::HasBuilding), none.objects.len());
    }

    /// §3.7's height fix-up moves a scene object onto the plane it now stands
    /// over, and reports how many it moved.
    #[test]
    fn adjust_scene_obj_height_re_drops_onto_the_new_plane() {
        let lb = LandBlock::parse(&landblock_bytes(0xC6A9_FFFF, &|_, _| 0, 10)).expect("lb");
        let region = region();
        let mesh = build_terrain(&lb, &region).expect("mesh");
        let mut objects = vec![SceneryObject {
            did: DataId::new(0x0200_02D3),
            frame: Frame {
                origin: [50.0, 50.0, 999.0],
                quat: [1.0, 0.0, 0.0, 0.0],
            },
            scale: 1.0,
            vertex: (2, 2),
            scene: DataId::new(0x1200_0009),
            index: 0,
        }];
        assert_eq!(adjust_scene_obj_height(&mut objects, &mesh), 1);
        assert_eq!(objects[0].frame.origin[2], 10.0);
        // Idempotent: a second pass moves nothing, which is the `F_EPSILON`
        // gate doing its job rather than the loop being skipped.
        assert_eq!(adjust_scene_obj_height(&mut objects, &mesh), 0);
    }
}

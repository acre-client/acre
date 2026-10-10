//! The real collision surface: `ac-world`'s terrain and statics, adapted to
//! [`Landscape`].
//!
//! `ac-world` extracts geometry from the DATs (`world/cells.md` triangles,
//! `dat/{setup,gfxobj}.md` collision shapes); this converts one block of it into the
//! cells the transition machine queries and keeps them in an id-keyed map. Nothing
//! here reads a file, a clock or the network — a caller loads blocks and hands them
//! over, which is what keeps the simulation deterministic and testable (the crate's
//! own rule, `client/CLAUDE.md`).
//!
//! The conversion is a copy, done once per block, rather than a per-query bridge: the
//! machine asks for a cell up to a dozen times per physics step, and the geometry
//! never changes after load.

use std::collections::BTreeMap;
use std::sync::Arc;

use glam::Vec3;

use ac_world::collide::{BlockCollision, CollPoly, CollShape, CollStatic, WaterKind};
use ac_world::envcoll::EnvCellCollision;
use ac_world::physgeom::{node, npoly};

use super::{
    BldTransit, DynObject, EnvCell, EnvPortal, HouseAccess, LandCell, Landscape, Plane, Poly,
    ShadowObj, Shape, Sphere, StaticObj, StaticPart, Water,
};

/// One block static whose registration names another block's cells: the OBJECT (its
/// home cell its block's) and those cells' ids (item BC1; item ST8 — the object, never a
/// shifted copy).
type CrossSeam = (ShadowObj, Vec<u32>);

/// A loaded collision surface: outdoor landcells by id and indoor cells beside
/// them, shared cheaply.
#[derive(Debug, Clone, Default)]
pub struct WorldLandscape {
    cells: Arc<BTreeMap<u32, LandCell>>,
    env: Arc<BTreeMap<u32, EnvCell>>,
    /// The dynamic objects, by the cell each currently stands in
    /// (`collision.md` §3.13). Unlike the two maps above this is **rebuilt
    /// every tick**: a door's collision geometry is its animated part frames,
    /// so it is not "loaded" the way a block is. That is why it has a wholesale
    /// setter and no `add_` method — a stale entry is a door that blocks where
    /// it no longer is.
    dynamics: Arc<BTreeMap<u32, Vec<DynObject>>>,
    /// **Item BC1** — per resident block, its statics whose registration names a
    /// cell of ANOTHER block (`collision.md` §3.8.1's rectangle across a seam): the
    /// shadow (block-local to its own block) and every land cell id of its
    /// `CELLARRAY`. `world/cells.md` §3.10(i): an entry whose cell is not resident
    /// is kept NULL, and the static re-registers at every GRAB of its own block
    /// while it is not completely visible ([`Self::grab_statics`]) — never at the
    /// neighbour's load.
    block_statics: Arc<BTreeMap<u32, Vec<CrossSeam>>>,
    /// The house objects the barrier can find (`collision.md` §3.16.2–§3.16.3,
    /// item HB1): every KNOWN server object's three weenie fields, by IID —
    /// `CPhysicsObj::GetObject(restriction_obj)`'s answer. Replaced wholesale by
    /// the caller when its object directory's house state changes (a create, a
    /// remove, `0x0248`, the owner / pscript property updates); a cell naming an
    /// IID absent here refuses every player, as retail does before the create.
    houses: Arc<BTreeMap<u32, HouseAccess>>,
}

impl WorldLandscape {
    pub fn new() -> WorldLandscape {
        WorldLandscape::default()
    }

    /// How many cells are loaded.
    pub fn cells(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Add one block's collision surface. Re-adding a block replaces it.
    ///
    /// `init_static_objs`' first-load arm (`world/cells.md` §3.10(i), `crossing.md`
    /// §1.5 step 15): each static's `calc_cross_cells_static` files it into every
    /// cell of its rectangle that is resident NOW — its own block's, and a
    /// NEIGHBOUR's when that block is resident. An entry for a cell that is not is
    /// NULL; it is filled by a later grab's reload arm ([`Self::grab_statics`]),
    /// not by the neighbour's load (item BC1).
    pub fn add_block(&mut self, b: &BlockCollision) {
        let own = b.did.raw() >> 16;
        // Item ST8 — `collision.md` §3.8.1 (g): each static is ONE object, made once in the
        // walk's types and named by every cell it is filed in; its home is its block.
        let converted: Vec<ShadowObj> = b
            .statics
            .iter()
            .map(|s| {
                let mut o = self.static_obj(s);
                o.owner = block_owner(own, s.index);
                ShadowObj {
                    obj: Arc::new(o),
                    home: b.did.raw(),
                }
            })
            .collect();
        let cells = Arc::make_mut(&mut self.cells);
        for c in &b.cells {
            let statics = c
                .statics
                .iter()
                .map(|i| converted[*i as usize].clone())
                .collect();
            cells.insert(
                c.id,
                LandCell {
                    id: c.id,
                    polys: [poly(&c.polys[0]), poly(&c.polys[1])],
                    water: match c.water {
                        WaterKind::NotWater => Water::NotWater,
                        WaterKind::Partially => Water::Partially,
                        WaterKind::Entirely => Water::Entirely,
                    },
                    block_water: match b.water_type {
                        WaterKind::NotWater => Water::NotWater,
                        WaterKind::Partially => Water::Partially,
                        WaterKind::Entirely => Water::Entirely,
                    },
                    corner_water: c.corner_water,
                    statics,
                    bld_portals: c
                        .bld_portals
                        .iter()
                        .map(|p| BldTransit {
                            other_cell_id: p.other_cell_id,
                            other_portal_id: p.other_portal_id,
                        })
                        .collect(),
                    restriction_obj: c.restriction_obj,
                },
            );
        }
        // The cross-seam half of each registration: into the resident
        // neighbours' cells now (shifted into THEIR frame); a cell not resident
        // stays a NULL entry for the grab.
        let mut foreign: Vec<CrossSeam> = Vec::new();
        for (k, st) in b.statics.iter().enumerate() {
            let theirs: Vec<u32> = st
                .cells
                .iter()
                .copied()
                .filter(|id| id >> 16 != own)
                .collect();
            if theirs.is_empty() {
                continue;
            }
            for &id in &theirs {
                if let Some(c) = cells.get_mut(&id) {
                    c.statics.push(converted[k].clone());
                }
            }
            foreign.push((converted[k].clone(), theirs));
        }
        Arc::make_mut(&mut self.block_statics).insert(own, foreign);
    }

    /// **Item BC1 — `init_static_objs`' RELOAD arm** (`world/cells.md` §3.10(i),
    /// `crossing.md` §1.5 step 15): on a grab, every static of `block` that is not
    /// `is_completely_visible` — some cell of its last registration is not resident,
    /// or no longer holds it (a released neighbour) — runs `calc_cross_cells_static`
    /// again: its old shadows in the other blocks' cells are removed and it is filed
    /// into every one of them resident now. Answers how many re-registered.
    pub fn grab_statics(&mut self, block: u32) -> usize {
        let Some(list) = self.block_statics.get(&block).cloned() else {
            return 0;
        };
        let mut n = 0;
        let cells = Arc::make_mut(&mut self.cells);
        for (obj, ids) in &list {
            let complete = ids.iter().all(|id| {
                cells
                    .get(id)
                    .is_some_and(|c| c.statics.iter().any(|s| s.owner == obj.owner))
            });
            if complete {
                continue;
            }
            n += 1;
            for id in ids {
                if let Some(c) = cells.get_mut(id) {
                    c.statics.retain(|s| s.owner != obj.owner);
                    c.statics.push(obj.clone());
                }
            }
        }
        n
    }

    /// **Item BC1 — a block leaves the physics residency** (`world/cells.md`
    /// §3.10(i): `notify_change_size` → `release_objs` + `destroy_static_objects`,
    /// then the lcells deleted): its land cells go, everything filed in them with
    /// them, and its own statics' shadows in the OTHER blocks' cells are removed
    /// (`leave_world`). A static of another block that was filed in one of its
    /// cells is left with a NULL entry, which its own block's next grab re-tries.
    pub fn remove_block(&mut self, block: u32) {
        let cells = Arc::make_mut(&mut self.cells);
        cells.retain(|id, _| !(id >> 16 == block && id & 0xFFFF < 0x100));
        if let Some(list) = Arc::make_mut(&mut self.block_statics).remove(&block) {
            for (obj, ids) in &list {
                for id in ids {
                    if let Some(c) = cells.get_mut(id) {
                        c.statics.retain(|s| s.owner != obj.owner);
                    }
                }
            }
        }
    }

    /// **Item BC1 — an interior cell leaves the physics residency** (`portals.md`
    /// §4.1 step 5 / `crossing.md` §1.5 step 17's flush): the cell goes, everything
    /// filed in it with it (`release_objects`), and every shadow its own statics
    /// left in other cells (`leave_world`). No production caller since item BC2: a released
    /// cell parks ([`Self::park_env_cell`]) and its destroy is the CELL free list's (U159
    /// retired; FX7).
    pub fn remove_env_cell(&mut self, cell_id: u32, owners: &[u64]) {
        Arc::make_mut(&mut self.env).remove(&cell_id);
        self.remove_shadows(owners);
    }

    /// **Item BC2 — `DBObj::Release` → `FreelistAdd` for a CELL** (`world/objects.md` §3.8.0,
    /// `envcell.md` §3.6): the cell leaves the surface (no transition finds it) and
    /// `CObjCell::release_objects` removes every OTHER object's shadow registered in it; the
    /// record parks whole — its own `static_objects` and their shadows in other cells stay.
    /// Answers the parked cell for [`Self::unpark_env_cell`].
    pub fn park_env_cell(&mut self, cell_id: u32) -> Option<EnvCell> {
        let mut c = Arc::make_mut(&mut self.env).remove(&cell_id)?;
        c.statics
            .retain(|s| s.owner >> 63 == 0 && s.owner >> 20 == u64::from(cell_id));
        Some(c)
    }

    /// **Item BC2** — a parked cell re-promoted (`DBOCache::GetIfInMemory`): back on the
    /// surface as it was parked — nothing rebuilt.
    pub fn unpark_env_cell(&mut self, c: EnvCell) {
        Arc::make_mut(&mut self.env).insert(c.id, c);
    }

    /// Remove every shadow of `owners` from every cell, land and interior — the
    /// first half of a re-registration (`calc_cross_cells_static` removes the old
    /// shadows before it adds the new).
    pub fn remove_shadows(&mut self, owners: &[u64]) {
        if owners.is_empty() {
            return;
        }
        for c in Arc::make_mut(&mut self.env).values_mut() {
            c.statics.retain(|s| !owners.contains(&s.owner));
        }
        for c in Arc::make_mut(&mut self.cells).values_mut() {
            c.statics.retain(|s| !owners.contains(&s.owner));
        }
    }

    /// Remove `owner`'s shadow from one cell (land or interior), if it holds one.
    pub fn remove_shadow_from(&mut self, cell_id: u32, owner: u64) {
        if let Some(c) = Arc::make_mut(&mut self.env).get_mut(&cell_id) {
            c.statics.retain(|s| s.owner != owner);
            return;
        }
        if let Some(c) = Arc::make_mut(&mut self.cells).get_mut(&cell_id) {
            c.statics.retain(|s| s.owner != owner);
        }
    }

    /// Does `cell_id` (land or interior) hold a shadow of `owner`? —
    /// `is_completely_visible`'s per-entry question (`cells.md` §3.10(i)).
    pub fn holds(&self, cell_id: u32, owner: u64) -> bool {
        if let Some(c) = self.env.get(&cell_id) {
            return c.statics.iter().any(|s| s.owner == owner);
        }
        self.cells
            .get(&cell_id)
            .is_some_and(|c| c.statics.iter().any(|s| s.owner == owner))
    }

    /// Is this LAND cell resident?
    pub fn has_land_cell(&self, cell_id: u32) -> bool {
        self.cells.contains_key(&cell_id)
    }

    fn static_obj(&self, s: &CollStatic) -> StaticObj {
        static_obj(s)
    }

    /// Add one indoor cell. Re-adding an id replaces it.
    ///
    /// The caller decides which cells are resident — that is `collision.md`
    /// §3.12(c)/(d)'s whole distinction between a neighbour that is tested by
    /// its own cell BSP and one that is only tracked by id, and it is
    /// deliberately not a policy this crate owns (it reads no files).
    pub fn add_env_cell(&mut self, c: &EnvCellCollision) {
        // Item ST8: each of the cell's statics ONE object, its home this cell.
        // Item ST8: the record's face carries one entry per static; one with no physics
        // part, cylsphere or sphere collides with nothing and is not filed.
        let statics = c
            .objects
            .iter()
            .filter(|s| s.has_physics_bsp() || !s.shapes.is_empty())
            .map(|s| {
                let mut o = static_obj(s);
                o.owner = cell_owner(c.id, s.index);
                ShadowObj {
                    obj: Arc::new(o),
                    home: c.id,
                }
            })
            .collect();
        let env = Arc::make_mut(&mut self.env);
        env.insert(c.id, env_cell(c, statics));
    }

    /// **Item ST8** — a cell static's OBJECT as its own cell's list holds it (`owner`'s
    /// entry), or — a static with no collision, which its own cell does not file — that
    /// object made now from its record's entry `st` (`home` its cell). One object per
    /// static: [`Self::add_env_static`] / [`Self::add_land_static`] file it as is.
    pub fn cell_object(&self, home: u32, owner: u64, st: &CollStatic) -> ShadowObj {
        if let Some(e) = self
            .env
            .get(&home)
            .and_then(|c| c.statics.iter().find(|s| s.owner == owner))
        {
            return e.clone();
        }
        let mut o = static_obj(st);
        o.owner = owner;
        ShadowObj {
            obj: Arc::new(o),
            home,
        }
    }

    /// **Item DOOR3** — a LANDBLOCK static's OBJECT as its block's land cells hold it
    /// (`owner` = [`block_owner`]; item ST8: one object per static, named by every cell it
    /// is filed in), found in the first of `land_cells` — its registration's land half —
    /// that holds it. `None` when none does (no cell resident, or a static the block's
    /// face did not file).
    pub fn block_object(&self, land_cells: &[u32], owner: u64) -> Option<ShadowObj> {
        land_cells.iter().find_map(|id| {
            self.cells
                .get(id)?
                .statics
                .iter()
                .find(|s| s.owner == owner)
                .cloned()
        })
    }

    /// `add_shadows_to_cells` for a static (`collision.md` §3.8.1(g)): the
    /// OBJECT appended to an INTERIOR cell the registration reached
    /// (`collide::registration::bbox_cell_list`) — the cell's
    /// `shadow_object_list` §3.9's loop reads. Item ST8: the object itself
    /// ([`Self::cell_object`]), never a copy shifted into the cell's block. `false`
    /// when the cell is not held.
    pub fn add_env_static(&mut self, cell_id: u32, obj: &ShadowObj) -> bool {
        let env = Arc::make_mut(&mut self.env);
        match env.get_mut(&cell_id) {
            Some(c) => {
                c.statics.push(obj.clone());
                true
            }
            None => false,
        }
    }

    /// The same for a LAND cell — the outdoor rectangle a cell static reaches
    /// through a portal to the outside (§3.8.1(e)).
    pub fn add_land_static(&mut self, cell_id: u32, obj: &ShadowObj) -> bool {
        let cells = Arc::make_mut(&mut self.cells);
        match cells.get_mut(&cell_id) {
            Some(c) => {
                c.statics.push(obj.clone());
                true
            }
            None => false,
        }
    }

    /// Replace the whole dynamic-object set — `collision.md` §3.13.
    ///
    /// Wholesale rather than incremental on purpose: the geometry is the
    /// objects' CURRENT part frames, so what the caller has is a fresh answer
    /// for this tick and never a delta. Passing an empty map is how a caller
    /// with no dynamics keeps the old behaviour exactly.
    pub fn set_dynamics(&mut self, by_cell: BTreeMap<u32, Vec<DynObject>>) {
        self.dynamics = Arc::new(by_cell);
    }

    /// **Item SC3 — the per-cell object lists are PERSISTENT** (`world/cells.md` §3.8.3):
    /// patched only when an object moves, enters or leaves. `id`'s entries leave every
    /// cell of `old` (`remove_shadows_from_cells`) and, when `obj` is given, it is appended
    /// to every cell of `new` (`add_shadows_to_cells` — `add_shadow_object` appends).
    pub fn patch_dynamic(&mut self, id: u32, old: &[u32], new: &[u32], obj: Option<&DynObject>) {
        let m = Arc::make_mut(&mut self.dynamics);
        for c in old {
            if let Some(v) = m.get_mut(c) {
                v.retain(|o| o.id != id);
                if v.is_empty() {
                    m.remove(c);
                }
            }
        }
        if let Some(o) = obj {
            for c in new {
                m.entry(*c).or_default().push(o.clone());
            }
        }
    }

    /// Replace the house-object table the barrier reads (item HB1,
    /// `collision.md` §3.16.3 step 5): every known object's `house_owner_iid` /
    /// `RestrictionDB` / `_pscript`, by IID. Wholesale, like the dynamics, but
    /// the caller replaces it only when that state changed — it is not per tick.
    pub fn set_houses(&mut self, by_iid: BTreeMap<u32, HouseAccess>) {
        self.houses = Arc::new(by_iid);
    }

    /// How many house objects the barrier can find.
    pub fn house_count(&self) -> usize {
        self.houses.len()
    }

    /// How many dynamic objects the surface currently holds, over all cells.
    pub fn dynamic_count(&self) -> usize {
        self.dynamics.values().map(Vec::len).sum()
    }

    /// How many indoor cells are loaded.
    pub fn env_cells(&self) -> usize {
        self.env.len()
    }

    /// Is this cell id resident? — what `CEnvCell::GetVisible` answers (§3.12(c)).
    pub fn has_env_cell(&self, cell_id: u32) -> bool {
        self.env.contains_key(&cell_id)
    }

    /// A shareable handle to the same cells — what [`crate::sim::Sim`] holds.
    pub fn handle(&self) -> Arc<dyn Landscape + Send + Sync> {
        Arc::new(self.clone())
    }
}

impl Landscape for WorldLandscape {
    fn cell(&self, cell_id: u32) -> Option<&LandCell> {
        self.cells.get(&cell_id)
    }

    fn env_cell(&self, cell_id: u32) -> Option<&EnvCell> {
        self.env.get(&cell_id)
    }

    fn resident_env_cells(&self) -> Vec<u32> {
        self.env.keys().copied().collect()
    }

    fn dynamics(&self, cell_id: u32) -> &[DynObject] {
        self.dynamics.get(&cell_id).map_or(&[], Vec::as_slice)
    }

    fn house(&self, iid: u32) -> Option<&HouseAccess> {
        self.houses.get(&iid)
    }

    /// `CObjectMaint::GetObjectA(id)` → its state word, off the per-cell lists the
    /// surface already holds (item TOUCH1). A walk of those lists — run only when a
    /// collision record ENDS or a forced sweep is driven, never per frame; no second
    /// index is kept for it.
    fn object_state(&self, id: u32) -> Option<u32> {
        self.dynamics
            .values()
            .flatten()
            .find(|o| o.id == id)
            .map(|o| o.state)
    }
}

/// **Item BC1** — the shadow owner of a LANDBLOCK static: its block word and its
/// index in the block's one static list.
pub fn block_owner(block: u32, index: u32) -> u64 {
    (1u64 << 63) | (u64::from(block) << 32) | u64::from(index)
}

/// **Item BC1** — the shadow owner of a CELL static: its cell id and its index in
/// the cell's `static_objects`.
pub fn cell_owner(cell_id: u32, index: u32) -> u64 {
    (u64::from(cell_id) << 20) | u64::from(index & 0xF_FFFF)
}

/// One [`StaticObj`] from the surface's [`CollStatic`] — **item ST6:** each part's
/// geometry is the GFXOBJ store's own record (`ac_world::physgeom::PartGeom`), held,
/// never converted.
fn static_obj(s: &CollStatic) -> StaticObj {
    StaticObj {
        did: s.did.raw(),
        index: s.index,
        owner: 0,
        parts: s
            .parts
            .iter()
            .map(|p| StaticPart {
                frame: frame_of(p.frame.origin, p.frame.quat),
                scale: p.scale,
                geom: Arc::clone(&p.geom),
            })
            .collect(),
        shapes: s.shapes.iter().map(shape).collect(),
        building: s.building,
    }
}

/// A `(origin, w x y z)` frame as the physics `Frame` (normalised; the identity when
/// the quaternion is degenerate).
pub fn frame_of(origin: [f32; 3], quat: [f32; 4]) -> ac_types::frame::Frame {
    let q = ac_types::frame::Quat {
        w: quat[0],
        x: quat[1],
        y: quat[2],
        z: quat[3],
    };
    let origin = Vec3::from_array(origin);
    q.normalized()
        .and_then(|q| ac_types::frame::Frame::new(origin, q))
        .unwrap_or_else(|| ac_types::frame::Frame::from_origin(origin))
}

fn env_cell(c: &EnvCellCollision, statics: Vec<ShadowObj>) -> EnvCell {
    // A retail cell frame is inside the client's own unit gate (`envcell.md`
    // §3.6 measures the worst at 1.5e-6), so normalising is a no-op there and
    // an identity fallback is the honest answer for anything else.
    let frame = frame_of(c.origin, c.quat);
    EnvCell {
        id: c.id,
        frame,
        polys: c.polys.iter().map(npoly).collect(),
        physics_bsp: node(&c.physics_bsp),
        has_geometry: c.has_physics_geometry,
        cell_bsp: node(&c.cell_bsp),
        portals: c
            .portals
            .iter()
            .map(|p| EnvPortal {
                other_cell_id: p.other_cell_id,
                other_portal_id: p.other_portal_id,
                side_negative: p.side_negative,
                poly: p.poly.as_ref().map(npoly),
            })
            .collect(),
        stab_list: c.stab_list.clone(),
        seen_outside: c.seen_outside,
        statics,
        restriction_obj: c.restriction_obj,
    }
}

fn poly(p: &CollPoly) -> Poly {
    Poly {
        verts: p.verts.map(Vec3::from_array),
        plane: Plane::new(Vec3::from_array(p.normal), p.d),
    }
}

fn shape(s: &CollShape) -> Shape {
    match s {
        CollShape::Sphere { center, radius } => Shape::Sphere(Sphere {
            center: Vec3::from_array(*center),
            radius: *radius,
        }),
        CollShape::Cyl {
            low_pt,
            radius,
            height,
            quat,
        } => Shape::Cyl {
            low_pt: Vec3::from_array(*low_pt),
            radius: *radius,
            height: *height,
            // `ac_world`'s quaternion is (w, x, y, z).
            rot: glam::Quat::from_xyzw(quat[1], quat[2], quat[3], quat[0]),
        },
        CollShape::Poly(p) => Shape::Poly(poly(p)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ac_world::collide::{CollCell, CollPoly, CollShape};

    fn flat_poly(z: f32) -> CollPoly {
        CollPoly::new([0.0, 0.0, z], [24.0, 0.0, z], [24.0, 24.0, z]).unwrap()
    }

    #[test]
    fn a_block_converts_cell_for_cell() {
        let b = BlockCollision {
            did: ac_types::DataId::new(0x0102_FFFF),
            cells: vec![CollCell {
                id: 0x0102_0001,
                polys: [flat_poly(7.0), flat_poly(7.0)],
                water: WaterKind::Partially,
                corner_water: [true, false, false, false],
                statics: vec![0],
                bld_portals: Vec::new(),
                restriction_obj: 0,
            }],
            statics: vec![CollStatic {
                did: ac_types::DataId::new(0x0200_0001),
                index: 0,
                scale: 1.0,
                parts: Vec::new(),
                shapes: vec![CollShape::Sphere {
                    center: [3.0, 3.0, 7.5],
                    radius: 0.5,
                }],
                cells: vec![0x0102_0001],
                building: false,
            }],
            statics_from_scenery: 1,
            water_type: ac_world::collide::WaterKind::NotWater,
            statics_with_geometry: 1,
            statics_without_geometry: 0,
            buildings: 0,
            buildings_without_geometry: 0,
        };
        let mut land = WorldLandscape::new();
        land.add_block(&b);
        assert_eq!(land.cells(), 1);
        let c = land.cell(0x0102_0001).unwrap();
        assert_eq!(c.water, Water::Partially);
        assert_eq!(c.statics.len(), 1);
        assert_eq!(c.polys[0].plane.z_at(5.0, 5.0), Some(7.0));
        // The handle sees the same cells.
        assert!(land.handle().cell(0x0102_0001).is_some());
    }
}

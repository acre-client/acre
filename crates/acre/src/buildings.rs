//! What is behind the hole in a building's wall: the render side of a landscape
//! building's interior (`world/portals.md` §4.3 (i) + §5.4, roadmap B.11/B.12).
//!
//! # The observation this module answers
//!
//! Reported 2026-09-10: a Holtburg building drew dark outside and hollow
//! inside, and its interior statics stood in the sky. Two of those three were
//! never a placement bug — `world/envcell.md` §3.6.1 measured a building's cell
//! statics **405/405 verbatim** on this client's own loader (the
//! `render-door` row re-measures it every run, through `building_scene::build`) — they were the absence of
//! this module. Nothing outdoors made a building's EnvCells resident, nothing
//! drew them, and the "hole" in the shell had nothing behind it.
//!
//! # What retail does, in the order it does it
//!
//! `LScape::draw` → `DrawBlock` (+0x50) → `DrawSortCell` (+0x58), and when the
//! sort cell holds a `CBuildingObj`, `DrawBuilding` (+0x68) draws the
//! building's part **twice**: `CPhysicsPart::Draw(part, 1)`, the portal pass —
//! which walks the model's drawing BSP, emits each `PORT` node's polygons
//! through `PView::DrawPortal`, and puts the ROOM on screen — and then
//! `CPhysicsPart::Draw(part, 0)`, the ordinary exterior mesh, over it.
//!
//! [DERIVED — platform] **Our device draws the shell first and the interior after, and that is not a
//! reordering of the spec — it is the same picture on a depth buffer.** Retail
//! paints interior-then-shell because its renderer has no depth test *between
//! those two draws* to rely on; the shell's walls then cover the interior
//! everywhere except the hole. We draw the shell into a depth buffer and the
//! interior after it, so the wall pixels reject the interior by depth — and the
//! hole lets it through, because the hole is not drawn as part of the shell at
//! all: §4.3 (h)+(i) make the doorway polygon a HOLE and
//! `ac_world::mesh::build_mesh` takes it out of the mesh.
//!
//! Declared here rather than left to be discovered, because it IS a
//! substitution. What it would cost is a building whose interior is nearer the
//! camera than its own shell — which is a building you are standing inside, and
//! that frame is the INDOOR path's.
//!
//! # The residency policy, and why it is the LOD band
//!
//! `world/cells.md` §3.8 gives statics and scenery to the **nine full-detail
//! blocks** and to no others (`BlockDetail::is_full`), and a building's shell is
//! one of those statics. A shell that is not built has no hole to look through,
//! so the interiors follow the shells exactly: same nine blocks, same rule, one
//! decision. `physics/collision.md`'s residency is a different question with a
//! different answer (`acre::residency`, B.9 — a 3 × 3 ring of blocks,
//! because a body walks through a door it cannot see through), and
//! `ac_world::buildings` keeps the two sets apart on purpose.

use ac_render::statics::{merge_scene, tag_scene_cell, CellClip, SceneParams, StaticsScene};
use ac_types::DataId;
use ac_world::block::{BlockLight, DrawablePart, StaticInstance, StaticKind, StaticPlacement};
use ac_world::lscape::{block_detail_of, LScape};
use ac_world::pview::{BuildingPortal, DrawList, PortalScene};
use std::collections::BTreeSet;

use crate::scene::Dats;

/// One loaded cell expanded for drawing — the room burned, the props not
/// (`render/lighting.md` §3.4 vs §3.6) — with every draw tagged with the cell
/// id `portals.md` §5.6's clip selects on.
///
/// This is the per-cell body of both indoor loaders: `scene::load_indoor_scene`
/// walks the stab set with it, and [`load_building_interiors`] walks a block's
/// building cells with it. One expansion, so the room you walk into and the
/// room you look into through a window cannot be built two different ways.
///
/// Returns the scene, whether a ROOM was drawn (a cellstruct with no drawing
/// BSP contributes its statics and no room — `envcell.md` §3.11/§4), and how
/// many statics it placed.
///
/// `regs` is `envcell.md` §3.6's registration — the CELLARRAY
/// `calc_cross_cells_static` gave each of the cell's statics. Every draw of a
/// static is tagged with it, so `world/objects.md` §3.8.2(b)'s *farthest
/// registered cell* can offer a piece of furniture that reaches into a
/// neighbour even when the walk never reached the cell whose record lists it.
/// It is a required argument rather than an option because a caller that
/// omitted it would silently build the pre-B1 scene, where a staircase
/// disappears when its own cell drops out of the walk.
pub fn cell_scene(
    dats: &mut Dats,
    did: DataId,
    params: &SceneParams,
    regs: &dyn crate::residency::CellStaticCells,
) -> Result<(StaticsScene, bool, usize), String> {
    let Some(cell) = dats.cells().get(did).cloned() else {
        return Ok((StaticsScene::default(), false, 0));
    };
    // The room as one drawable part at the cell's own Position (§3.11 step 4),
    // painted from the CELL's surface array — which is what re-textures a
    // shared `CCellStruct` per cell (§3.2 field 7).
    let room = cell.mesh.as_ref().map(|m| StaticInstance {
        placement: StaticPlacement {
            did: cell.did,
            kind: StaticKind::GfxObj,
            cell: cell.did.raw(),
            frame: cell.frame,
        },
        parts: vec![DrawablePart {
            reg_frame: cell.frame,
            // The cell's own DataId keys the mesh cache. A room has no GfxObj
            // DID, and two cells sharing a cellstruct must not share a cache
            // slot: their burns differ because their Positions and lights do.
            gfx: cell.did,
            cell: cell.did.raw(),
            frame: cell.frame,
            scale: [1.0; 3],
            mesh: m.clone(),
            // A room's own constructed mesh is not a GfxObj and has no LOD
            // table -- `envcell.md` §3.13 is about the objects standing in
            // the cell, never the cell.
            degrade: None,
            lods: Vec::new(),
            // No table means the anchor is never consulted; §3.13.2.1's
            // `sort_center` is a GfxObj field and a room has no GfxObj.
            sort_center: [0.0; 3],
            // A room is cell geometry, not a registered object
            // (`physics/collision.md` §3.8.1): none of the three is read.
            bbox: ([0.0; 3], [0.0; 3]),
            physics_radius: None,
            has_physics_bsp: false,
            physics_sphere: None,
            drawing_sphere: None,
            geom: None,
        }],
        lights: Vec::new(),
        cylspheres: Vec::new(),
        scale: [1.0; 3],
        land_cells: Vec::new(),
        shadows: Vec::new(),
    });
    let drew_room = room.is_some();
    // **Item HH13c — `objects.md` §3.8.0's SURFACE cache on the indoor path.**
    // This closure decoded every subset's surface from the DAT on EVERY
    // expansion (`load_material_routed` straight through the pool), so a
    // first visit paid a texture decode per subset per cell — the bulk of
    // the 0.6–1.0 ms per room the Drudge Hideout replay measured. Retail's
    // `DBObj::Get` of a SURFACE / RENDERSURFACE is a hit for a record in
    // memory; `Dats::material` is that record, shared with the outdoor
    // statics (HH3c) and the building fragments.
    let mut part =
        ac_render::statics::build_indoor_scene_shared(room.as_ref(), &cell.statics, params, |d| {
            dats.material(d)
        })
        .map_err(|e| format!("material: {e}"))?;
    // B.7: every draw remembers whose cell it is, so `portals.md` §5.6's walk
    // can decide per frame which cells reach the screen and through what rect.
    tag_scene_cell(&mut part, did.raw());
    // `envcell.md` §3.6 + `world/objects.md` §3.8.2(b), item B1: a cell static
    // is a registered object, not cell geometry. `build_indoor_scene` numbered
    // the room object 0 (when there is one) and the statics after it, in record
    // order, which is the order the registration was taken in.
    // Item DOOR6: the registration's LAND half too (`collision.md` §3.8.1(e)/(g)) — the
    // draw files those cells into the land cells' object lists whatever the static's own
    // cell is (`StaticsRenderer`'s `land_filing`), so a land cell's pass may draw it.
    let first = usize::from(drew_room);
    for index in 0..cell.statics.len() {
        let cells = regs.cells_of(did.raw(), index);
        let land = regs.land_of(did.raw(), index);
        if cells.len() > 1 || !land.is_empty() {
            let all: Vec<u32> = cells.iter().chain(land).copied().collect();
            ac_render::statics::tag_object_cells(&mut part, first + index, &all);
        }
    }
    Ok((part, drew_room, cell.statics.len()))
}

/// Everything an outdoor frame needs about the buildings standing in it.
#[derive(Default)]
pub struct BuildingScene {
    /// §5.4's doorways, each block-local to its building's block, over every
    /// full-detail block.
    pub portals: Vec<BuildingPortal>,
    /// Which cells the fragments' geometry (`BuildingCache`, per block) covers — the population bound the per-frame
    /// walk is given, and the set `scene::object_is_drawn` must admit an indoor
    /// object from while the frame is OUTDOORS.
    pub cells: BTreeSet<u32>,
    /// Cells that would not load, named once. A building whose room is missing
    /// and a building whose room is empty look identical on screen.
    pub failed: usize,
    /// The frame's static-light list the rooms were built with — what the
    /// rooms' OBJECT pass lights a dynamic by from outside (`lighting.md`
    /// §3.6.1: the regime is the pass's, and `DrawCells(1)`'s pass 3 is the
    /// room's).
    pub lights: Vec<BlockLight>,
    /// **Item HH10** — this compose's cache accounting: full-detail blocks
    /// whose fragment was KEPT from the prior cache, blocks whose fragment was
    /// composed (the block entered the core, or the cache was cleared), and
    /// whether a static-light count change cleared the whole cache.
    pub kept_blocks: usize,
    pub composed_blocks: usize,
    pub cache_cleared: bool,
    /// **Item HH13** — of the blocks kept across a static-light COUNT change,
    /// the ones whose fragment was RE-BURNED in place (§3.4's rule) rather
    /// than composed again. **HH13c:** the sabotage arm's count alone
    /// (`PRE_HH13C_EAGER_BURN`); production MARKS instead (`marked_blocks`).
    pub reburned_blocks: usize,
    /// **Item HH13c** — kept fragments MARKED by a count change: their rooms
    /// burn on their first draw (`crossing.md` §2 row 3), the crossing frame
    /// pays nothing for them and re-uploads nothing.
    pub marked_blocks: usize,
    /// **Item HH13c** — kept fragments whose object parts' light slots were
    /// re-selected in place (`relight_fragment` changed at least one).
    pub relit_blocks: usize,
}

/// One full-detail block's building contribution — its doorways and the rooms
/// behind them, tagged per cell. **HH3b: the unit the seam cache keeps or
/// drops.** A block's cells are its own: a cell id's high word is its block
/// (`world/cells.md`), so no cell is shared between blocks and a block owns its
/// fragment whole.
#[derive(Default, Clone)]
pub struct BuildingBlock {
    /// Fresh per compose (HH3c) — a device diffs its uploaded fragments on
    /// it; a cached fragment keeps its id. **HH13c:** a count change keeps it
    /// too — the fragment is MARKED (`burn_gen`), never re-added.
    pub id: u64,
    /// **Item HH13c** — the burn generation the fragment's rooms MUST hold:
    /// bumped by every static-light COUNT change (`lighting.md` §3.4's key);
    /// a room whose device bytes are older burns on its next draw
    /// (`crossing.md` §2 row 3: `DrawEnvCell` → `SetStaticLightingVertexColors`).
    pub burn_gen: u64,
    /// The generation the CPU-side room bytes were burned at (the compose's);
    /// a device that uploads this fragment starts its rooms here.
    pub cpu_burn_gen: u64,
    /// Bumped when a kept fragment's object parts re-selected their lights in
    /// place (`relight_fragment`); the device rewrites those slots, not the scene.
    pub relit_gen: u64,
    pub portals: Vec<BuildingPortal>,
    /// This block's cells, expanded and tagged per cell (`cell_scene`).
    pub scene: StaticsScene,
    /// The cells this block contributed, in the order they were merged.
    pub cells: Vec<u32>,
    /// **Item STANIM1** — `cells[k]`'s objects in `scene` (its room, then its
    /// statics in record order, `cell_scene`'s numbering): the address a cell
    /// static's posed parts reach the fragment's draws by (`physics/animation.md`
    /// §3.18 item 3, `UpdatePartsInternal` on an EnvCell static too).
    pub cell_objects: Vec<std::ops::Range<usize>>,
    /// Cells in this block that would not load.
    pub failed: usize,
}

/// The per-block building fragments carried across a seam, and the static-light
/// COUNT their room burns were built at. **HH3b.** The count is retail's own
/// cache key: `render/lighting.md` §3.4 skips a mesh "whose `burnedInStaticLights`
/// sign bit is set and whose cached count equals the current static-light
/// count," so a same-count seam keeps every burn and a count change re-burns
/// them all — we key on the count, not the list identity, precisely because
/// that is what retail does (a same-count change of WHICH lights are nearest
/// does not re-burn in retail either; matching it is the point).
#[derive(Default, Clone)]
pub struct BuildingCache {
    pub blocks: std::collections::HashMap<u32, BuildingBlock>,
    pub light_count: usize,
}

/// Compose ONE full-detail block's building fragment — the expensive half
/// (`cell_scene` per cell: the DAT read + room burn). `None` when the block has
/// no building portals, which asks only the cheap portal table (`world/cells.md`
/// §3.8: most blocks have no building).
pub(crate) fn compose_building_block(
    dats: &mut Dats,
    lscape: &LScape,
    b: u32,
    params: &SceneParams,
    regs: &dyn crate::residency::CellStaticCells,
) -> Result<Option<BuildingBlock>, String> {
    // The doorways first, then the stab list; the cell file is asked only for
    // a block that lists an interior cell.
    let Some(block) = lscape.get(b) else {
        return Ok(None);
    };
    let mut portals = Vec::new();
    for (i, bld) in block.buildings.iter().enumerate() {
        // **Item BLD1** — `DrawBuilding`'s portal pass (`Draw(1)`) runs for the
        // cell's ONE building (`render/pipeline.md` §3.10.9 W12), the one its
        // `+0xF8` slot holds (`scenery.md` §3.4 step 6: the first wins). A
        // building in no slot walks no doorway and stamps none; its rooms are
        // still in the stab list below (`crossing.md` step 13).
        if !block.holds_slot(i) {
            continue;
        }
        match ac_world::buildings::building_portals(&mut dats.portal(), bld, b) {
            Ok(p) => portals.extend(p),
            Err(e) => println!("   block {b:#06x}: building {:#010X}: {e}", bld.did.raw()),
        }
    }
    // The stab list of EVERY building, slot or not (`crossing.md` step 13,
    // `render/lighting.md` §3.4.5(a): `add_to_stablist` merges each building's
    // portals' stab lists into the block's) — a block whose buildings list no
    // interior cell has nothing to load, and asking the cell file is the
    // expensive half.
    let cells = ac_world::buildings::building_view_cells(&mut dats.cell(), b)
        .map_err(|e| format!("block {b:#06x}: building cells: {e}"))?;
    if portals.is_empty() && cells.is_empty() {
        return Ok(None);
    }
    let id = next_fragment_id();
    let mut out = BuildingBlock {
        id,
        burn_gen: id,
        cpu_burn_gen: id,
        relit_gen: id,
        portals,
        ..Default::default()
    };
    let mut seen = BTreeSet::new();
    for id in cells {
        if !seen.insert(id) {
            continue;
        }
        let did = DataId::new(id);
        // Item PF8: the fragment's link on its cell (`add_visible_cell`'s
        // `DBObj::Get`, `crossing.md` §1.5 step 14) — released when the
        // fragment leaves the core (`demote_fragment_cells`).
        if dats.acquire_cell(did).is_err() {
            out.failed += 1;
            continue;
        }
        out.cells.push(id);
        let (part, _, _) = match cell_scene(dats, did, params, regs) {
            Ok(v) => v,
            Err(e) => {
                release_fragment_cells(dats, &out);
                return Err(e);
            }
        };
        let at = out.scene.objects;
        merge_scene(&mut out.scene, part);
        out.cell_objects.push(at..out.scene.objects);
    }
    Ok(Some(out))
}

/// **Item PF8 — the landblock arm's demote** (`CLandBlock::notify_change_size`
/// → `CEnvCell::release_visible`, `crossing.md` §1.5 step 10): a fragment that
/// leaves the 3×3 core puts each of its interior cells into
/// `cell_flush_table` (no piece — the fragment's scene is the block's); the
/// crossing's `flush_cells` releases the fragment's link and parks the record
/// if nothing else holds it.
pub(crate) fn demote_fragment_cells(dats: &mut Dats, f: &BuildingBlock) {
    for c in &f.cells {
        dats.cell_cache().demote(*c, None);
    }
}

/// A compose abandoned mid-way (a cell that would not expand):
/// the links it took so far let go at once — the fragment never existed.
fn release_fragment_cells(dats: &mut Dats, f: &BuildingBlock) {
    for c in &f.cells {
        dats.cells().release(*c);
    }
}

/// **Item HL1b — `render/lighting.md` §3.1/§3.6.1's refill, for the cells a
/// frame holds while it is OUTDOORS.** An object's Setup lights are registered
/// with *its own cell* (`CPartArray::InitLights`, §3.1) and the world static
/// list is refilled by `CEnvCell::flush_cells` calling
/// `CObjCell::add_static_to_global_lights` on **every cell in
/// `visible_cell_table`** (§3.6.1) — and outdoors that table holds the building
/// interiors behind the frame's doorways (`portals.md` §4.3 (i)), not just the
/// land cells. So a torch standing inside a building contributes to the frame's
/// list whether the viewer is inside or out, and the burn that lights its
/// alcove is the same burn either way.
///
/// This walks the SAME blocks and the SAME cells [`compose_building_block`]
/// does, with the same portal gate, so the set cannot drift from the one that
/// is drawn; the cells it makes resident are the ones the compose then reads
/// warm. It exists apart from the compose only because the compose needs the
/// finished list as its `params.lights` — the light gather has to run first.
pub fn interior_cell_lights(dats: &mut Dats, lscape: &LScape, block_word: u32) -> Vec<BlockLight> {
    interior_cell_lights_in(dats, lscape, block_word).0
}

/// **Item TP1d** — [`interior_cell_lights`] and the SET of cells it walked.
///
/// `render/lighting.md` §3.4.2(c) [CONFIRMED]: `add_visible_cell` resolves each
/// id through `DBObj::Get(QualifiedDataID(id, type 3 = CELL))`, so
/// `visible_cell_table` *"holds EnvCell records and nothing else: an outdoor
/// `CLandCell` can never enter it, and therefore an outdoor static's light can
/// never reach either global list."* Outdoors that table is filled from the
/// loaded blocks' building interiors (`CLandCell::grab_visible_cells` →
/// `LScape::grab_visible_cells` → `CLandBlock::grab_visible_cells` →
/// `CEnvCell::grab_visible`), which is exactly the walk below — so the ids it
/// visits ARE the frame's visible set, and a light is admitted to either
/// global list only if its owner cell is one of them.
///
/// The set is what TP1d needed and TP1b did not have: an LBI static's light
/// carries its owner's placement cell, and for a landblock static that is the
/// LANDBLOCK's own id (`0xNNNNFFFF`, `cell_selector == 0xFFFF`) — never an
/// EnvCell id, so it is in no visible set and reaches neither list.
pub fn interior_cell_lights_in(
    dats: &mut Dats,
    lscape: &LScape,
    block_word: u32,
) -> (Vec<BlockLight>, BTreeSet<u32>) {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for b in full_detail_blocks(lscape, block_word) {
        let Some(block) = lscape.get(b) else {
            continue;
        };
        // **Item CR4 — the core block's STABLIST, from what the block holds.**
        // `lighting.md` §3.4.5(a) (A·R219 W1: the 3×3 core, never the square):
        // the table *"is built from the building portals' stab lists, not from
        // cells"*; `crossing.md` §1.5 step 13: `init_buildings` builds a block's
        // buildings and its stablist ONCE when the block enters the core and
        // keeps them until `destroy_buildings` (§1.4 step 10); §4 row 19: the
        // gather is *"no allocation, no DAT, no device"*. The LBI's buildings and
        // their portals are what `LoadedBlock::buildings` holds since the
        // block's own load, so the cell set is read from memory here. Before
        // CR4 this re-read the LandBlock and LBI records from the cell DAT and
        // parsed every core building's GfxObj from the portal DAT (a portal-
        // polygon gate the stablist never had) on EVERY crossing — the `lights`
        // term's 15–31 ms on the recorded town crossings.
        let mut cells: Vec<u32> = Vec::new();
        for bld in &block.buildings {
            for p in &bld.portals {
                for low in std::iter::once(p.other_cell_low).chain(p.stabs.iter().copied()) {
                    let id = (b << 16) | u32::from(low);
                    if !cells.contains(&id) {
                        cells.push(id);
                    }
                }
            }
        }
        cells.sort_unstable();
        for id in cells {
            if !seen.insert(id) {
                continue;
            }
            let did = DataId::new(id);
            // Item PF8: a transient `Get` + `Release` (`PreFetchCells`' shape)
            // — a record already held is untouched (the fragments hold their
            // cells' links while their block is in the core); one the core has
            // just admitted is the CELL load `crossing.md` §1.5 step 14 states,
            // taken here or by the building compose, whichever asks first.
            let Ok(c) = dats.touch_cell(did) else {
                continue;
            };
            out.extend_from_slice(&c.lights);
        }
    }
    (out, seen)
}

/// A fresh [`BuildingBlock::id`]. Monotonic for the process; never 0.
fn next_fragment_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ID: AtomicU64 = AtomicU64::new(1);
    ID.fetch_add(1, Ordering::Relaxed)
}

/// Fold one block's fragment into the frame's `BuildingScene` — the assembly
/// half (portals, cell set, failures), so it is what runs even for a cached
/// (already-composed) block. The geometry is NOT merged here (HH3c): the
/// device takes each fragment's scene from the cache, per block, and a gate
/// that wants the merged list asks `CpuScene::statics_scene`.
fn assemble(out: &mut BuildingScene, frag: &BuildingBlock) {
    out.portals.extend(frag.portals.iter().cloned());
    for &id in &frag.cells {
        out.cells.insert(id);
    }
    out.failed += frag.failed;
}

/// Make every full-detail block's building interiors resident and drawable —
/// the FRESH compose (no cache), every block expanded now.
///
/// `lights` is the frame's own static-light list — the same one the landscape
/// statics were built with. A building room is lit by it and not by a list of
/// its own: `render/lighting.md` §3.2's world list is the FRAME's.
pub fn load_building_interiors(
    dats: &mut Dats,
    lscape: &LScape,
    block_word: u32,
    lights: &[BlockLight],
    regs: &dyn crate::residency::CellStaticCells,
) -> Result<BuildingScene, String> {
    let mut out = BuildingScene {
        lights: lights.to_vec(),
        ..BuildingScene::default()
    };
    let params = SceneParams {
        lights,
        environment_window: dats.detail_window(2),
        building_window: dats.detail_window(1),
        ..Default::default()
    };
    for b in full_detail_blocks(lscape, block_word) {
        if let Some(frag) = compose_building_block(dats, lscape, b, &params, regs)? {
            assemble(&mut out, &frag);
        }
    }
    Ok(out)
}

/// **HH3b:** the same as [`load_building_interiors`], but across a seam it KEEPS
/// each surviving full-detail block's already-composed fragment, releases a
/// fallen-off block's, and composes only a newly-full-detail block's — and
/// re-burns everything only when the static-light COUNT changed (retail's key,
/// see [`BuildingCache`]). Returns the frame's `BuildingScene` and the new cache
/// to carry.
///
/// The result is byte-for-byte the fresh compose's when the light count is
/// unchanged: block iteration order (`full_detail_blocks`) and within-block cell
/// order (`compose_building_block`) match [`load_building_interiors`], and cells
/// are block-partitioned, so a kept fragment merges exactly where a fresh one
/// would (the `hh3b-invariant` pin asserts it against a fresh compose, 0 px).
#[allow(clippy::too_many_arguments)] // HH12c added the park and its tally
pub fn load_building_interiors_cached(
    dats: &mut Dats,
    lscape: &LScape,
    block_word: u32,
    lights: &[BlockLight],
    // **Item TP1b — §3.6.5**: a building's interior cells are EnvCells, and a
    // cell's own room mesh arms EVERY dynamic light with no test
    // (`minimize_envcell_lighting` *"adds all of them as class 2 with no cap
    // test"* and no statics). This list was `SceneParams::default()`'s EMPTY
    // one, so an alcove seen from an outdoor stance — the reported town portal
    // building — armed no dynamic light at all and its floor, walls and
    // pillars showed only the burn and the ambient. The portal's own pink
    // light is on this list (§3.4.2(b): it is lit and NOT `STATIC_PS`).
    dynamic_lights: &[BlockLight],
    mut prior: BuildingCache,
    regs: &dyn crate::residency::CellStaticCells,
) -> Result<(BuildingScene, BuildingCache), String> {
    let new_count = lights.len();
    // Retail keys the room burn on the static-light COUNT: a change re-burns
    // every block; the same count keeps every burn. **Item HH13:** a re-burn
    // is a re-burn — the geometry is the record's and stays; each kept
    // fragment's room meshes take the new vertex colours in place
    // (`reburn_fragment`) and its object parts re-select their lights
    // (`relight_fragment`), which is byte for byte the fresh compose.
    let cache_cleared = prior.light_count != new_count;
    if cache_cleared && PRE_HH13_COUNT_CLEAR.load(std::sync::atomic::Ordering::Relaxed) {
        for f in prior.blocks.values() {
            demote_fragment_cells(dats, f);
        }
        prior.blocks.clear();
    }
    let params = SceneParams {
        lights,
        dynamic_lights,
        environment_window: dats.detail_window(2),
        building_window: dats.detail_window(1),
        ..Default::default()
    };
    let mut out = BuildingScene {
        lights: lights.to_vec(),
        cache_cleared,
        ..BuildingScene::default()
    };
    let mut cache = BuildingCache {
        light_count: new_count,
        blocks: std::collections::HashMap::new(),
    };
    for b in full_detail_blocks(lscape, block_word) {
        // A surviving block keeps its built fragment; a new one is composed
        // now; a fallen-off block's is simply never taken from `prior` and
        // dropped when `prior` does.
        let frag = match prior.blocks.remove(&b) {
            // **Item HH13c — `crossing.md` §2 row 3 (A·R219 `[T]`):** retail
            // burns a cell whose static count changed on its FIRST DRAW, drawn
            // cells only — never on the crossing frame for cells nobody
            // draws. So a count change MARKS the kept fragment (`burn_gen`
            // moves; the id does not, so the device re-adds nothing) and
            // `WorldGpu::burn_drawn_building_rooms` burns each of its rooms
            // the first time that room is drawn, under the list then in
            // force — the same `burn_static_lights` bytes the eager re-burn
            // wrote (gate `crossing-frame` [j]). **Item LR3** — no light list is
            // re-selected here: `render/lighting.md` §3.2.2's per-mesh selection
            // runs on EVERY call, once per mesh drawn in the cell pass — the
            // frame's room arm (`WorldGpu::arm_room_lights`) and the lit-object
            // re-selection (`StaticsRenderer::reselect_object_lights`, PF4) do it
            // for exactly the slots drawn, so a kept fragment's lists are never
            // refreshed at the crossing.
            Some(mut f)
                if cache_cleared
                    && !PRE_HH13C_EAGER_BURN.load(std::sync::atomic::Ordering::Relaxed) =>
            {
                f.burn_gen = next_fragment_id();
                out.kept_blocks += 1;
                out.marked_blocks += 1;
                f
            }
            Some(mut f) if cache_cleared => {
                // HH13's shape, kept as the sabotage arm: the re-burn on the
                // crossing frame and a fresh id (a whole re-upload).
                let cells = dats.cells_ref();
                let (_, unknown) =
                    ac_render::statics::reburn_fragment(&mut f.scene, &params, |c| {
                        let cell = cells.get(DataId::new(c))?;
                        Some((cell.mesh.clone()?, cell.frame))
                    });
                if unknown > 0 {
                    // A room whose cell is not resident cannot be re-burned;
                    // compose the block fresh, as before HH13. The old
                    // fragment's links go with it (PF8).
                    demote_fragment_cells(dats, &f);
                    match compose_building_block(dats, lscape, b, &params, regs)? {
                        Some(f) => {
                            out.composed_blocks += 1;
                            f
                        }
                        None => continue,
                    }
                } else {
                    ac_render::statics::relight_fragment(&mut f.scene, &params);
                    f.id = next_fragment_id();
                    f.burn_gen = f.id;
                    f.cpu_burn_gen = f.id;
                    f.relit_gen = f.id;
                    out.kept_blocks += 1;
                    out.reburned_blocks += 1;
                    f
                }
            }
            Some(f) => {
                out.kept_blocks += 1;
                f
            }
            None => match compose_building_block(dats, lscape, b, &params, regs)? {
                Some(f) => {
                    out.composed_blocks += 1;
                    f
                }
                None => continue,
            },
        };
        assemble(&mut out, &frag);
        cache.blocks.insert(b, frag);
    }
    // Item PF8: the fragments of the blocks that left the core — never taken
    // from `prior` — release their cells (`release_visible`, step 10); the
    // crossing's flush parks them.
    for f in prior.blocks.values() {
        demote_fragment_cells(dats, f);
    }
    Ok((out, cache))
}

/// The full-detail blocks of the resident set, in residency order — the block
/// list both building loaders walk.
fn full_detail_blocks(lscape: &LScape, block_word: u32) -> Vec<u32> {
    lscape
        .loaded()
        .map(|(b, _)| b)
        .filter(|b| block_detail_of(block_word, *b).is_full())
        .collect()
}

/// This frame's building clip: run §5.4's walk from every doorway in view and
/// turn the answer into the device's form.
///
/// `None` only when the frame holds no building interior at all — every block
/// without a building, which is most of them. **When it holds one and the walk
/// reached nothing, the answer is an EMPTY clip and not `None`**, and the
/// difference is the whole item: with no clip armed the device records every
/// draw in list order, which would put every room in the frame on screen
/// through its own walls. A cell the walk did not reach is not drawn, and an
/// empty order is how that is said.
///
/// The landscape guard is opened on the whole viewport rather than taken from
/// the walk, because §4.3 (f) says a building walk is the `PView(0)` one and
/// never fills `outside_view`: outdoors the landscape is the pass the buildings
/// are being drawn *from*, not something a portal reveals.
pub fn building_clip(
    dats: &Dats,
    buildings: &BuildingScene,
    viewpoint: ac_world::pview::Viewpoint,
    world_to_clip: glam::Mat4,
    base: (u32, u32, u32, u32),
) -> Option<(CellClip, DrawList)> {
    if buildings.cells.is_empty() {
        return None;
    }
    let mut scene = PortalScene::new();
    for id in &buildings.cells {
        if let Some(c) = dats.cells_ref().get(DataId::new(*id)) {
            scene.insert(*id, c.portals.as_slice());
        }
    }
    if scene.is_empty() {
        return None;
    }
    let list = ac_world::pview::construct_view_from_building(
        &scene,
        &buildings.portals,
        viewpoint,
        &world_to_clip.to_cols_array(),
        (base.2 as f32, base.3 as f32),
    );
    let clip = CellClip::from_draw_list_with_views(&list, base, world_to_clip, viewpoint)
        .with_landscape(Some(base));
    Some((clip, list))
}

/// §4.3 (i) per BUILDING: `DrawBuilding` walks its OWN doorways, at its own
/// land cell's turn in `world/portals.md` §4.3.2's order — so each building's
/// rooms are the answer to its own doorways' walk (§5.4), keyed by the
/// building's land cell (`physics/collision.md` §3.8.1(f)). The same walk
/// [`building_clip`] runs over every doorway at once, split by building.
///
/// **Item HH13's sabotage arm** (`parity crossing-frame` [d]): the pre-HH13
/// fragment cache — a static-light COUNT change clears every fragment and
/// composes them again, instead of re-burning the kept ones in place.
/// **Item HH13c's sabotage arm** (`parity crossing-frame` [h]) — the EAGER
/// burn: a static-light count change re-burns every kept fragment on the
/// crossing frame and re-uploads it under a fresh id (HH13's shape), and an
/// indoor expansion burns every room it expands whether or not it is ever
/// drawn (the pre-HH13c shape). Production never sets it.
pub static PRE_HH13C_EAGER_BURN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub static PRE_HH13_COUNT_CLEAR: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// **Item WR1 — a building with NO portals still takes its `DrawBuilding`.**
/// §4.3 (i): `DrawSortCell` calls `DrawBuilding` *"when the sort cell holds a
/// `CBuildingObj`"* — every building `init_buildings` registered, with no test
/// of its portal count. §4.5's law 3: a portal-less instance's model has no
/// `PORT` node, so its portal pass emits nothing and its shell pass draws the
/// exterior — which is the whole of Shoushi's and Sanamar's town walls
/// (`num_portals == 0`, 1,515 instances in 2015). Before WR1 the entries here
/// came from [`BuildingScene::portals`] alone, so a wall never reached
/// [`ac_render::renderer::LandStep::Sort`]'s building list and its shell was
/// never recorded ([`ac_render::statics::StaticsRenderer::record_shells`] runs
/// only inside a building's step). Each such building is one entry, keyed by
/// its sort cell exactly as [`ac_world::buildings::building_portals`] keys a
/// doorway, with an EMPTY clip: `room_cell` draws nothing, the stamp has no
/// range for the key, `drew_room` is false and the shell draws under its open
/// window (`material.md` §3.7(j)). Holtburg has no such building, which is why
/// item Y4's walk (`efa11827`) shipped without one.
pub fn building_clips(
    dats: &Dats,
    buildings: &BuildingScene,
    lscape: &LScape,
    viewpoint: ac_world::pview::Viewpoint,
    world_to_clip: glam::Mat4,
    base: (u32, u32, u32, u32),
) -> Vec<(u32, CellClip)> {
    let (w, h) = (base.2 as f32, base.3 as f32);
    let screen: ac_world::pview::Poly2 = vec![[0.0, h], [w, h], [w, 0.0], [0.0, 0.0]];
    building_clips_in(
        dats,
        buildings,
        lscape,
        viewpoint,
        world_to_clip,
        base,
        &[screen],
    )
}

/// [`building_clips`] under a given view list — `world/portals.md` §4.3 (j) (item
/// BW1): from INSIDE, the look-out-a-door landscape pass runs `DrawBuilding` in full
/// for every building, its portal pass included, with `Render::PortalList` = the
/// indoor walk's `outside_view`, so each doorway is clipped against the outside
/// view polygons (`regions`, in viewport pixels) rather than the whole viewport.
/// Nothing hides the building the viewer stands in (its shell is back-facing).
pub fn building_clips_in(
    dats: &Dats,
    buildings: &BuildingScene,
    lscape: &LScape,
    viewpoint: ac_world::pview::Viewpoint,
    world_to_clip: glam::Mat4,
    base: (u32, u32, u32, u32),
    regions: &[ac_world::pview::Poly2],
) -> Vec<(u32, CellClip)> {
    let mut out: Vec<(u32, CellClip)> = Vec::new();
    let mut scene = PortalScene::new();
    for id in &buildings.cells {
        if let Some(c) = dats.cells_ref().get(DataId::new(*id)) {
            scene.insert(*id, c.portals.as_slice());
        }
    }
    if !scene.is_empty() {
        // Item BLD1: the key is the building's sort cell, and since the compose
        // walks only the building each cell's slot holds, one key is ONE
        // building's doorways — never two buildings merged into one walk.
        let mut by_building: std::collections::BTreeMap<u32, Vec<ac_world::pview::BuildingPortal>> =
            Default::default();
        for p in &buildings.portals {
            by_building.entry(p.building).or_default().push(p.clone());
        }
        out.extend(by_building.into_iter().map(|(key, portals)| {
            let list = ac_world::pview::construct_view_from_building_in(
                &scene,
                &portals,
                viewpoint,
                &world_to_clip.to_cols_array(),
                (base.2 as f32, base.3 as f32),
                regions,
            );
            (
                key,
                CellClip::from_draw_list_with_views(&list, base, world_to_clip, viewpoint),
            )
        }));
    }
    // WR1: the portal-less buildings of every full-detail block (a reduced
    // block holds no statics and no shell — `cells.md` §3.10(i)), in record
    // order, each with the empty clip its empty portal pass produces.
    // **Item BLD1** — one entry per SORT CELL (W12: "the cell's building (0 or
    // 1)"): only the building the cell's `+0xF8` slot holds takes a
    // `DrawBuilding`, keyed by its `set_cell_id` cell. The slot is one
    // building, so a key here is never also a `by_building` key above — the
    // pre-BLD1 double entry (a second flush, stamp and shell pass on one cell
    // when a portal-less building shared it) cannot form.
    for (_, block) in lscape.loaded() {
        if !block.detail.is_full() {
            continue;
        }
        for (i, bld) in block.buildings.iter().enumerate() {
            if !bld.portals.is_empty() || !block.holds_slot(i) {
                continue;
            }
            let key = bld.sort_cell;
            out.push((
                key,
                CellClip::from_draw_list_with_views(
                    &DrawList::default(),
                    base,
                    world_to_clip,
                    viewpoint,
                ),
            ));
        }
    }
    out
}

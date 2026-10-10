//! `PView` — the drawing-side portal walk (`specs/world/portals.md` §5.6–§5.8,
//! roadmap B.7).
//!
//! B.1b drew the cell you stand in. B.6 drew the objects standing in it and
//! every cell of the **stab list** with it — §5.8's "correct, over-drawn" step,
//! which the spec explicitly offers as the stage before this one. This module is
//! the stage after: the walk that decides *which* of those cells the geometry
//! actually reaches, and *where on screen* each one is allowed to appear.
//!
//! The observation it answers is from 2026-09-09, the first time anyone
//! stood inside a room on our client: **paintings render then vanish, and a
//! neighbouring cell's wall slab sits inside the room.** Both are one cause —
//! every stab-list cell was drawn whole, so the room next door's walls were
//! painted through this room's walls, winning or losing the depth compare
//! depending on where the camera stood.
//!
//! # The division of labour, which is §5.8's and is worth stating once
//!
//! * **The stab list is a hard bound.** A cell not in it never gets a view level,
//!   so the walk cannot reach it however the geometry is arranged. Here that
//!   bound is [`PortalScene`]'s own membership: a cell absent from the scene has
//!   no state, and every test that would reach it fails.
//! * **The walk decides.** Every member starts with an empty region list
//!   (`view_count == 0`) and only a surviving screen-space clip gives it one.
//!   A cell that is *potentially* visible and not *actually* visible costs one
//!   allocation and is never drawn.
//!
//! # WHAT THIS SUBSTITUTES FOR RETAIL — declared, per `client/CLAUDE.md`
//!
//! **Item PV1 — the regions are an ACCEPT / REJECT, never a clip.** Every
//! *decision* — which cells are reached, in what order, whether a region
//! survives the portal clip, whether `exact_match == 0`'s second clip kills it —
//! is §5.6's, and that is all a region does for a cell or a body: `world/portals.md`
//! §5.3.1 (e) — *"Pass 2 draws each reached cell **whole** — no clipper, no
//! scissor, no user clip plane"* — and §5.6.2 (f), *"the region is an
//! ACCEPT/REJECT, never a clip"*. The renderer draws each reached cell whole
//! under strict LESS; a neighbouring cell's pixels outside the doorway are
//! rejected by the doorway STAMP's depth, not by a rectangle.
//!
//! **The stamps are clipped to the region POLYGONS.** `D3DPolyRender::DrawPortalPolyInternal`
//! is one of `ACRender::polyClipFinish`'s three callers (§8.1 (g)), so retail's blank
//! portal polygon is clipped against the view region in force (§8.1 (d)) before it
//! stamps. The DOORWAY stamp (item BC1) cuts each polygon by [`clip_portal_poly`]
//! against each of its cell's regions; a BUILDING stamp drawn inside the indoor
//! landscape pass (item BW1) against each of the walk's outside regions (item BC2).
//!
//! **`CPolygon::make_plane` is still DERIVED.** The portal polygon's plane is
//! not on disk (`world/envcell.md` §3.9/§5) and this module does not re-derive
//! it: [`PortalGeom`] carries the plane [`crate::envcoll::EnvPoly`] already
//! builds, so the client has exactly one rule for it and `phys-indoor`'s
//! floor-walk count is still the thing that evidences it.

use std::collections::HashMap;

use ac_types::position::get_block_offset;

/// `Render::viewer_pos` as the walk reads it (`render/camera.md` §3.13.1 item
/// 12): the cell whose LANDBLOCK the eye's origin is measured from, and that
/// block-local origin. Every plane test and every projection in this module
/// relates a portal's block to this one by `get_block_offset` and by nothing
/// else — no absolute coordinate is formed on the walk.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewpoint {
    pub cell: u32,
    pub origin: [f32; 3],
}

impl Viewpoint {
    /// The eye expressed in `cell`'s block — `Position::localtoglobal`: the
    /// exact block delta, then one add per component.
    pub fn in_block(&self, cell: u32) -> [f32; 3] {
        let d = get_block_offset(cell, self.cell);
        [
            d.x + self.origin[0],
            d.y + self.origin[1],
            d.z + self.origin[2],
        ]
    }

    /// The offset that takes a point measured in `cell`'s block into the
    /// viewer's block — `positionPushInternal`'s block term (§3.13.2), before
    /// the object's own origin is added.
    pub fn offset_of(&self, cell: u32) -> [f32; 3] {
        get_block_offset(self.cell, cell).to_array()
    }
}

/// `Sidedness` (`portals.md` §5.4): the three-way's own return values.
const POSITIVE: u8 = 0;
const NEGATIVE: u8 = 1;
const IN_PLANE: u8 = 2;

/// `render/pipeline.md`'s `F_EPSILON`, the `.rdata` literal the three-way
/// compares against (§5.3).
const F_EPSILON: f32 = 0.0002;

/// A screen-space convex region: pixel coordinates, x right, y **down**.
pub type Poly2 = Vec<[f32; 2]>;

/// Where a portal polygon is cut before it is clipped into a region.
///
/// `portals.md` §8.1 (A·R114): *"retail never clips a portal polygon at the
/// projection's near plane."* `ACRender::polyClipFinish` cuts it in
/// homogeneous space at `w ≥ cdstW` — one epsilon in front of the eye — and
/// lets the region edges, which begin as the viewport, do the rest; znear
/// (0.1 m) is the rasteriser's plane for ordinary triangles and never reaches
/// the clipper (§8.1(c), (g)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionClip {
    /// **Production** — §8.1(b)'s `w ≥ cdstW`, [`CDST_W`].
    EyePlane,
    /// The shape this client had before 2026-09-12: cut at the projection's
    /// near plane (`z_clip >= 0`, 0.1 m). Kept ONLY as the world-shot row's
    /// sabotage arm; no production caller passes it.
    NearPlane,
}

/// `cdstW` (`portals.md` §8.1(b)): the file-static the near cut compares `w`
/// against, initialised from the `.rdata` float **0.0002** — `F_EPSILON`, in
/// `w`, i.e. metres of view depth in front of the eye plane.
const CDST_W: f32 = F_EPSILON;

/// One cell portal as the walk needs it: the hole in its cell's **block-local**
/// space (the cell's placement applied, the block's origin never), its plane in
/// that same space, and the four record fields §5.6 reads (`world/envcell.md`
/// §3.4).
#[derive(Debug, Clone, PartialEq)]
pub struct PortalGeom {
    /// The cell this portal belongs to — the block its corners are measured
    /// from.
    pub cell: u32,
    /// `block | low`, or `0xFFFF_FFFF` for the "opens to nowhere" marker —
    /// which §5.6 routes to `PView::outside_view` rather than to a cell.
    pub other_cell_id: u32,
    /// Index of the matching portal in the other cell; negative when there is
    /// none, which is what turns off `exact_match`'s second clip and
    /// `SetOtherSeen`.
    pub other_portal_id: i16,
    pub exact_match: bool,
    /// `portal_side`, already un-inverted by the record reader. `true` means the
    /// stored side is `NEGATIVE`.
    pub side_negative: bool,
    /// The hole polygon's corners, block-local to [`Self::cell`], in the
    /// record's own winding. Empty when `CCellStruct::get_portal` found no
    /// polygon with that id — such a portal is skipped rather than treated as a
    /// hole of zero size.
    pub verts: Vec<[f32; 3]>,
    /// The plane of those corners, `n·p + d = 0` (`CPolygon::make_plane`), in
    /// the same block-local space.
    pub normal: [f32; 3],
    pub d: f32,
}

impl PortalGeom {
    /// §5.3's three-way, against **the camera**, never the object — the eye
    /// taken into this portal's block first.
    fn side_of(&self, viewer: &Viewpoint) -> u8 {
        let viewpoint = viewer.in_block(self.cell);
        let dist = self.normal[0] * viewpoint[0]
            + self.normal[1] * viewpoint[1]
            + self.normal[2] * viewpoint[2]
            + self.d;
        if dist > F_EPSILON {
            POSITIVE
        } else if dist < -F_EPSILON {
            NEGATIVE
        } else {
            IN_PLANE
        }
    }
}

/// The population the walk may reach: cell id → its portals, each block-local.
///
/// **Membership is §5.8's bound**, and that is the whole reason this is a map
/// handed in rather than a lookup the walk performs. Retail spends
/// `add_views(num_stabs, stab_list)` giving a view level to every resident
/// member of the stab list and nothing else; `AddViewToPortals`' `num_view != 0`
/// test then rejects everything outside it. A cell missing here is a cell
/// retail's walk could not have reached either.
#[derive(Default)]
pub struct PortalScene<'a> {
    cells: HashMap<u32, &'a [PortalGeom]>,
}

impl<'a> PortalScene<'a> {
    pub fn new() -> Self {
        Self {
            cells: HashMap::new(),
        }
    }

    pub fn insert(&mut self, cell: u32, portals: &'a [PortalGeom]) {
        self.cells.insert(cell, portals);
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    fn portals(&self, cell: u32) -> &'a [PortalGeom] {
        self.cells.get(&cell).copied().unwrap_or(&[])
    }
}

/// A screen-space bounding box in pixels, x right / y down, half-open.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    fn of(regions: &[Poly2]) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        for poly in regions {
            for p in poly {
                r = Some(match r {
                    None => Rect {
                        x0: p[0],
                        y0: p[1],
                        x1: p[0],
                        y1: p[1],
                    },
                    Some(b) => Rect {
                        x0: b.x0.min(p[0]),
                        y0: b.y0.min(p[1]),
                        x1: b.x1.max(p[0]),
                        y1: b.y1.max(p[1]),
                    },
                });
            }
        }
        r
    }

    /// The rect as an integer scissor `(x, y, w, h)` inside `w × h`, rounded
    /// **outward** so the clip can never cut a pixel the region touches.
    /// `None` when it lands wholly outside the viewport or collapses.
    pub fn scissor(&self, width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
        let x0 = self.x0.floor().max(0.0) as u32;
        let y0 = self.y0.floor().max(0.0) as u32;
        let x1 = (self.x1.ceil().max(0.0) as u32).min(width);
        let y1 = (self.y1.ceil().max(0.0) as u32).min(height);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some((x0, y0, x1 - x0, y1 - y0))
    }
}

/// One cell the frame draws, with the screen regions it may draw through.
#[derive(Debug, Clone)]
pub struct CellDraw {
    pub cell: u32,
    /// `portal_view[num_view-1]->view` — one entry per `view_count`. A cell
    /// reached through two different doorways carries two, and retail draws it
    /// once per region (`PView::DrawCells`' `setup_view(i)` loop).
    pub regions: Vec<Poly2>,
    /// The bounding box of [`Self::regions`]. The doorway stamp clips to the
    /// regions themselves (item BC1); the cell itself draws whole (item PV1).
    pub rect: Rect,
}

/// What one frame's walk produced.
#[derive(Debug, Clone, Default)]
pub struct DrawList {
    /// The cells to draw, **farthest first** — `PView::DrawCells` reads
    /// `cell_draw_list` from the end backwards, and this list is already in that
    /// order, so a caller draws it front to back as written.
    pub cells: Vec<CellDraw>,
    /// `PView::outside_view` — the region, if any, through which the LANDSCAPE
    /// is visible from inside (§5.6's `other_cell_id == 0xFFFFFFFF` arm, §4.3's
    /// "when outdoor drawing stops and the cell's begins").
    ///
    /// **Consumed since B.11** by the landscape pass: §4.3 (c) gates the whole
    /// terrain draw on `outside_view.view_count != 0`, and (d) narrows it by this
    /// region at landblock and land-cell granularity (`block_check`, an accept /
    /// reject — never a scissor, item PV1). Empty therefore means *"the landscape pass does not run at all
    /// this frame"* — not "draw it unclipped", which is what our client did
    /// before B.11 and is where the reported grass floor came from.
    ///
    /// Always empty for a walk that started at a building doorway
    /// ([`construct_view_from_building`]): §4.3 (f) — `RenderDeviceD3D::Init`
    /// builds `outdoor_pview = PView(0)`, so `draw_landscape` is off and looking
    /// into a room from outdoors never re-draws terrain inside it.
    pub outside: Vec<Poly2>,
    /// True when the walk hit [`MAX_POPS`] or [`MAX_VIEWS_PER_CELL`] and stopped
    /// early. Never true on retail data as far as any gate has seen; a caller
    /// that cares should say so out loud rather than draw a truncated frame
    /// silently.
    pub truncated: bool,
}

impl DrawList {
    /// The bounding rect of [`Self::outside`], or `None` when nothing outside is
    /// visible from where the camera stands.
    pub fn outside_rect(&self) -> Option<Rect> {
        Rect::of(&self.outside)
    }

    /// Which cells this frame draws, in draw order — the join an object pass
    /// needs (`world/envcell.md` §3.11's third pass draws a cell's objects).
    pub fn cell_ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.cells.iter().map(|c| c.cell)
    }
}

/// Termination bounds. [DERIVED — ours, not retail's: `world/envcell.md` names no bound]
/// Retail's walk terminates because `update_count` catches
/// up with `view_count`; a cell can still legitimately be re-scheduled when a
/// later portal delivers it a new region, so neither loop has a static bound in
/// the source. These are ours, generous enough that no retail scene has reached
/// one, and reported through [`DrawList::truncated`] rather than swallowed —
/// a silent cap is how a walk bug becomes a missing room nobody can explain.
const MAX_POPS: usize = 4096;
const MAX_VIEWS_PER_CELL: usize = 32;
/// `AdjustCellView` → `AddViewToPortals` → `FixCellList` recurses; ours is
/// bounded here and reported through [`DrawList::truncated`] like the two
/// above.
const MAX_FIX_DEPTH: usize = 256;

/// Per-cell runtime state — retail's `portal_view_type` at `num_view - 1`
/// (§5.7), for the one view level `DrawInside` pushes.
struct CellState {
    /// `view_type`'s region list; `view_count` is its length, and §5.7's
    /// "reset to 0" is this starting empty.
    views: Vec<Poly2>,
    /// Per portal `{inflag, seen}`.
    flags: Vec<PortalFlags>,
    update_count: usize,
    cell_view_done: bool,
    max_indist: f32,
    inited: bool,
}

impl CellState {
    /// §5.7's `curr_view_push`: a fresh view level — the region list, the
    /// per-portal flags, and the three counters it resets to 0.
    fn fresh(num_portals: usize) -> CellState {
        CellState {
            views: Vec::new(),
            flags: vec![PortalFlags::default(); num_portals],
            update_count: 0,
            cell_view_done: false,
            max_indist: 0.0,
            inited: false,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PortalFlags {
    inflag: bool,
    seen: bool,
}

/// `PView::DrawInside` → `ConstructView(start, 0xFFFF)` → `DrawCells(0)`
/// (§5.6), as far as producing the draw list and its per-cell view regions.
///
/// `world_to_clip` is the frame's world→clip matrix in glam's **column-major**
/// order (`Mat4::to_cols_array()`); `viewport` is `(width, height)` in pixels.
/// The seed is §5.6's `copy_view(view, NULL, 4)` — the four screen corners, the
/// whole viewport — and the walk narrows from there.
pub fn construct_view(
    scene: &PortalScene<'_>,
    start: u32,
    viewpoint: Viewpoint,
    world_to_clip: &[f32; 16],
    viewport: (f32, f32),
) -> DrawList {
    construct_view_with(
        scene,
        start,
        viewpoint,
        world_to_clip,
        viewport,
        RegionClip::EyePlane,
    )
}

/// [`construct_view`] with the region cut named — [`RegionClip::NearPlane`]
/// exists for the gate's sabotage arm and nothing else.
pub fn construct_view_with(
    scene: &PortalScene<'_>,
    start: u32,
    viewpoint: Viewpoint,
    world_to_clip: &[f32; 16],
    viewport: (f32, f32),
    clip: RegionClip,
) -> DrawList {
    let mut out = DrawList::default();
    if scene.portals(start).is_empty() && !scene.cells.contains_key(&start) {
        return out;
    }

    let (w, h) = viewport;
    // `copy_view`'s NULL arm (§8.1(f), §8.2(i)): the four viewport corners
    // `(0,H) (W,H) (W,0) (0,0)`, written without the dedupe loop.
    let screen: Poly2 = vec![[0.0, h], [w, h], [w, 0.0], [0.0, 0.0]];

    let mut states = fresh_states(scene);
    if !states.contains_key(&start) {
        return out;
    }

    // §5.6's seed: the whole viewport, one region, on the cell you are in.
    states.get_mut(&start).expect("start is resident").views = vec![screen];

    if !init_cell(&mut states, scene, start, None, &viewpoint) {
        return out;
    }

    walk(
        &mut states,
        scene,
        vec![(start, 0.0)],
        &viewpoint,
        world_to_clip,
        viewport,
        true,
        clip,
        &mut out,
    );
    out
}

/// One state per resident cell — `add_views` over the stab list, plus the cell
/// you stand in. A cell with no state is a cell with `num_view == 0`, which is
/// §5.8's hard bound.
fn fresh_states(scene: &PortalScene<'_>) -> HashMap<u32, CellState> {
    scene
        .cells
        .iter()
        .map(|(&id, portals)| (id, CellState::fresh(portals.len())))
        .collect()
}

/// The walk proper — `ConstructView`'s loop and the `DrawCells` emission after
/// it (§5.6), over states a caller has already seeded.
///
/// `draw_landscape` is `PView+0x48` (§4.3 (f)): set for the `PView(1)` the
/// indoor entry uses, clear for the `PView(0)` a building doorway uses. It
/// gates the `0xFFFFFFFF` arm and nothing else.
///
/// Cells found are APPENDED to `out.cells`, farthest first within this walk. A
/// cell already there — reached through an earlier doorway of the same frame —
/// keeps its earlier position and gains this walk's regions, which is retail's
/// `GetDrawnThisFrame` ("a cell is drawn at most once per frame however many
/// portals see it", `envcell.md` §3.11) with the stamp's bounding rect widened
/// to cover both. Over-stamp only, never under-stamp.
#[allow(clippy::too_many_arguments)]
fn walk(
    states: &mut HashMap<u32, CellState>,
    scene: &PortalScene<'_>,
    mut todo: Vec<(u32, f32)>,
    viewpoint: &Viewpoint,
    world_to_clip: &[f32; 16],
    viewport: (f32, f32),
    draw_landscape: bool,
    clip: RegionClip,
    out: &mut DrawList,
) {
    // `cell_draw_list`, nearest first — reversed at the end into draw order.
    let mut draw: Vec<u32> = Vec::new();
    let mut pops = 0usize;

    while let Some((cell, _)) = todo.pop() {
        pops += 1;
        if pops > MAX_POPS {
            out.truncated = true;
            break;
        }
        // `FixCellList` MOVES a cell that is already in the list rather than
        // adding a second copy of it, and a re-scheduled cell arrives here for
        // exactly that reason (§5.6's `update_count != view_count` arm).
        draw.retain(|c| *c != cell);
        draw.push(cell);
        if let Some(st) = states.get_mut(&cell) {
            st.cell_view_done = true;
        }
        if clip_portals(
            states,
            scene,
            cell,
            viewpoint,
            world_to_clip,
            viewport,
            draw_landscape,
            clip,
            &mut out.outside,
            &mut out.truncated,
            0,
        ) {
            add_view_to_portals(
                states,
                scene,
                cell,
                viewpoint,
                &mut todo,
                &mut draw,
                &FixCtx {
                    world_to_clip,
                    viewport,
                    draw_landscape,
                    clip,
                },
                &mut out.outside,
                &mut out.truncated,
                0,
            );
        }
    }

    // `DrawCells` iterates the draw list from the END backwards — farthest
    // first, the painter's order again.
    for cell in draw.into_iter().rev() {
        let Some(st) = states.get(&cell) else {
            continue;
        };
        // A cell whose `view_count` is 0 is skipped by `DrawCells` outright.
        let Some(rect) = Rect::of(&st.views) else {
            continue;
        };
        match out.cells.iter_mut().find(|c| c.cell == cell) {
            Some(existing) => {
                existing.regions.extend(st.views.iter().cloned());
                existing.rect = Rect::of(&existing.regions).unwrap_or(rect);
            }
            None => out.cells.push(CellDraw {
                cell,
                regions: st.views.clone(),
                rect,
            }),
        }
    }
}

/// One building doorway as `PView::DrawPortal` needs it (`portals.md` §5.4):
/// the `PORT` node's polygon in the building's **block-local** space, paired
/// with the entry of the building's own `CBldPortal` array its `portal_index`
/// names.
///
/// The pairing is the whole of §5.4: *"this polygon of this mesh **is** that
/// entry of that building's portal table"*, and it is the same array
/// `physics/collision.md` §3.12(e) walks to carry a body through the door. One
/// table, two consumers.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildingPortal {
    /// The building's cell (its landblock) — the block the corners are
    /// measured from.
    pub cell: u32,
    /// The LAND cell of the building's origin — the one sort cell the building
    /// is registered in (`physics/collision.md` §3.8.1(f)), whose
    /// `DrawSortCell` stamps this doorway and walks its room
    /// (`world/portals.md` §4.3.1(2), §4.3.2(g)).
    pub building: u32,
    /// The doorway polygon's corners, block-local, in the model's own winding.
    pub verts: Vec<[f32; 3]>,
    /// The plane of those corners, `n·p + d = 0`, block-local.
    pub normal: [f32; 3],
    pub d: f32,
    /// The doorway's `PORT` node's slot in its building's collapsed chain
    /// (`world/portals.md` §5.3.1 (a), [`crate::buildings::port_chain`]).
    pub node: u16,
    /// That node's OWN splitting plane, part-local — what §5.3.1 (c) classifies
    /// the eye against (not the polygon's plane, which is §5.4's gate).
    pub node_normal: [f32; 3],
    pub node_d: f32,
    /// The building's part frame, block-local — the eye is re-expressed in it
    /// before the node plane is evaluated (§5.3.1 (c), `positionPushInternal`).
    /// Also the building's identity: every doorway of one building carries it.
    pub part_quat: [f32; 4],
    pub part_origin: [f32; 3],
    /// `CBldPortal::portal_side`, already un-inverted by the record reader.
    /// `true` means the stored side is `NEGATIVE`.
    pub side_negative: bool,
    /// `CBldPortal::other_cell_id`, expanded to a full cell id.
    pub other_cell_id: u32,
    /// `CBldPortal::other_portal_id` — the portal in that cell you arrive
    /// through, which `InitCell` marks `inflag` so the walk does not turn round
    /// and look back out of it.
    pub other_portal_id: i16,
    /// `CBldPortal::stab_list`, expanded. §5.4's `add_views(bld->num_stabs,
    /// bld->stab_list)`: **this** list is the doorway's population bound, not
    /// the entered cell's own.
    pub stabs: Vec<u32>,
}

impl BuildingPortal {
    /// §5.3's three-way against the camera, on the doorway polygon's plane —
    /// the eye taken into the building's block first.
    fn side_of(&self, viewer: &Viewpoint) -> u8 {
        let viewpoint = viewer.in_block(self.cell);
        let dist = self.normal[0] * viewpoint[0]
            + self.normal[1] * viewpoint[1]
            + self.normal[2] * viewpoint[2]
            + self.d;
        if dist > F_EPSILON {
            POSITIVE
        } else if dist < -F_EPSILON {
            NEGATIVE
        } else {
            IN_PLANE
        }
    }

    /// The eye in the building's PART frame — `positionPushInternal`
    /// (`render/pipeline.md` §3.9.13): the block-local eye less the part's
    /// origin, through `R(q)ᵀ`. A building placement carries no scale, so the
    /// component-wise un-scale is by 1.
    fn eye_in_part(&self, viewer: &Viewpoint) -> [f32; 3] {
        let e = viewer.in_block(self.cell);
        let v = [
            e[0] - self.part_origin[0],
            e[1] - self.part_origin[1],
            e[2] - self.part_origin[2],
        ];
        let r = crate::assembly::rotation_matrix(self.part_quat);
        [
            r[0][0] * v[0] + r[1][0] * v[1] + r[2][0] * v[2],
            r[0][1] * v[0] + r[1][1] * v[1] + r[2][1] * v[2],
            r[0][2] * v[0] + r[1][2] * v[1] + r[2][2] * v[2],
        ]
    }

    /// §5.3's three-way of the part-frame eye against the `PORT` node's own
    /// plane (§5.3.1 (c)).
    fn node_side(&self, eye: [f32; 3]) -> u8 {
        let n = self.node_normal;
        let dist = n[0] * eye[0] + n[1] * eye[1] + n[2] * eye[2] + self.node_d;
        if dist > F_EPSILON {
            POSITIVE
        } else if dist < -F_EPSILON {
            NEGATIVE
        } else {
            IN_PLANE
        }
    }

    fn same_building(&self, other: &BuildingPortal) -> bool {
        self.cell == other.cell
            && self.part_origin == other.part_origin
            && self.part_quat == other.part_quat
    }
}

/// The building portal pass's emission order — `world/portals.md` §5.3.1 (c),
/// the chain law: per building, every POSITIVE-class `PORT` node in chain
/// order, then every NEGATIVE-class node in REVERSE chain order; an IN_PLANE
/// node emits nothing; inside a node its polygons in stored order.
///
/// `portals` is [`crate::buildings::building_portals`]' output (or runs of it):
/// each building's doorways contiguous, in chain order, a node's polygons in
/// stored order. Returns indices into `portals`. §5.4's sidedness gate is NOT
/// applied here — it runs on each emitted doorway afterwards
/// ([`doorway_faces`]), exactly as `ConstructView` runs after the emission.
/// One sequence for both passes (§5.3.1 (d)): the stamp pass and the room pass
/// each take it whole.
pub fn emission_order(portals: &[BuildingPortal], viewer: &Viewpoint) -> Vec<usize> {
    let mut out = Vec::with_capacity(portals.len());
    let mut start = 0;
    while start < portals.len() {
        let mut end = start + 1;
        while end < portals.len() && portals[end].same_building(&portals[start]) {
            end += 1;
        }
        let eye = portals[start].eye_in_part(viewer);
        // NEGATIVE nodes, each a run of its polygons in stored order.
        let mut negative: Vec<std::ops::Range<usize>> = Vec::new();
        for i in start..end {
            match portals[i].node_side(eye) {
                POSITIVE => out.push(i),
                NEGATIVE => match negative.last_mut() {
                    Some(r) if r.end == i && portals[r.start].node == portals[i].node => {
                        r.end = i + 1
                    }
                    _ => negative.push(i..i + 1),
                },
                _ => {}
            }
        }
        // Emitted on the way back up the chain: last node first.
        for r in negative.into_iter().rev() {
            out.extend(r);
        }
        start = end;
    }
    out
}

/// §5.4's sidedness gate — `ConstructView(CBldPortal *, CPolygon *)`'s first
/// act: `if (portal_side == 0) side must be POSITIVE, else NEGATIVE`. §5.5's
/// pass 1 draws the doorway stamp INSIDE `ConstructView`, so a doorway that
/// fails this gate is neither walked nor stamped; a viewer in its plane fails
/// both arms.
pub fn doorway_faces(bp: &BuildingPortal, viewer: &Viewpoint) -> bool {
    let want = if bp.side_negative { NEGATIVE } else { POSITIVE };
    bp.side_of(viewer) == want
}

/// `RenderDeviceD3D::DrawBuilding` → `PView::DrawPortal` (`portals.md` §5.4),
/// for every doorway of every building in view: the walk that puts a ROOM on
/// screen behind the hole in a building's shell.
///
/// One `ConstructView` + `DrawCells(1)` per doorway, exactly as §5.4 writes it,
/// and the results merged into one list because our device draws a cell once.
/// Per doorway:
///
/// 1. the sidedness gate — `if (bld->portal_side == 0) { if (side != POSITIVE)
///    return 0 } else { if (side != NEGATIVE) return 0 }`, so a viewer in the
///    plane of a doorway is rejected by both arms;
/// 2. project and clip the doorway polygon (`GetClip`) — the region;
/// 3. `copy_view` it into `GetVisible(bld->other_cell_id)`'s current view;
/// 4. recurse with `ConstructView(cell, bld->other_portal_id)`.
///
/// **`draw_landscape` is off** for this entry (§4.3 (f)): the two `PView`s are
/// `PView(1)` for `DrawInside` and `PView(0)` for `DrawPortal`/`DrawBuilding`,
/// so a `0xFFFFFFFF` cell portal reached from outdoors delivers nothing and
/// [`DrawList::outside`] comes back empty. Looking into a room from outside
/// never re-draws terrain inside the room, however many outside portals that
/// room has.
///
/// **The population bound is the caller's `scene`.** Retail resolves each
/// `other_cell_id` and each stab entry through `CEnvCell::GetVisible`, which
/// answers out of a table `grab_visible_cells` filled — from outdoors, the 3×3
/// core's buildings' portal stab lists (`render/lighting.md` §3.4.5(a), as
/// corrected by `world/crossing.md` §6 W1). The production caller
/// (`acre::buildings::building_clip`) builds `scene` from exactly that set:
/// the fragments of the full-detail (core) blocks, each the union of its
/// buildings' portals' stab entries (`ac_world::buildings::building_view_cells`).
/// So a cell outside the core is one this walk cannot reach, as in retail (item
/// BC1 — matched, A5 (e)).
pub fn construct_view_from_building(
    scene: &PortalScene<'_>,
    portals: &[BuildingPortal],
    viewpoint: Viewpoint,
    world_to_clip: &[f32; 16],
    viewport: (f32, f32),
) -> DrawList {
    let (w, h) = viewport;
    let screen: Poly2 = vec![[0.0, h], [w, h], [w, 0.0], [0.0, 0.0]];
    construct_view_from_building_in(
        scene,
        portals,
        viewpoint,
        world_to_clip,
        viewport,
        &[screen],
    )
}

/// [`construct_view_from_building`] under the CURRENT view list — `world/portals.md`
/// §4.3 (j) (item BW1): on an indoor frame `Render::PortalList` is the walk's
/// `outside_view`, so `DrawBuilding`'s portal pass clips each doorway polygon against
/// every outside view polygon (one region per view it survives) instead of the whole
/// viewport; the rest of (i)'s chain is unchanged. `regions` are screen-space polygons
/// in this viewport's pixels; outdoors the caller passes the viewport itself.
pub fn construct_view_from_building_in(
    scene: &PortalScene<'_>,
    portals: &[BuildingPortal],
    viewpoint: Viewpoint,
    world_to_clip: &[f32; 16],
    viewport: (f32, f32),
    regions: &[Poly2],
) -> DrawList {
    let mut out = DrawList::default();

    // §5.3.1 (c): the doorways in the chain law's order, so the rooms land in
    // `out.cells` in the order the stamps were emitted (§5.3.1 (d)).
    for bp in emission_order(portals, &viewpoint)
        .into_iter()
        .map(|i| &portals[i])
    {
        // 1. `ConstructView(CBldPortal *, CPolygon *)`'s first act.
        let side = bp.side_of(&viewpoint);
        let want = if bp.side_negative { NEGATIVE } else { POSITIVE };
        if side != want {
            continue;
        }
        // 2. `GetClip` against the current view(s) — the doorway is the region.
        let Some(proj) = project(
            &bp.verts,
            viewpoint.offset_of(bp.cell),
            world_to_clip,
            viewport,
            RegionClip::EyePlane,
        ) else {
            continue;
        };
        // `copy_view` of the clipped doorway polygon (§8.2(e)): the region — one
        // per current view the doorway survives.
        let views: Vec<Poly2> = regions
            .iter()
            .filter_map(|r| copy_view(&clip_to(&proj, r)))
            .collect();
        if views.is_empty() {
            continue;
        }
        // 3. `add_views(bld->num_stabs, bld->stab_list)` then `copy_view` into
        //    the entered cell. Only cells the caller made resident get a level.
        // States for the doorway's OWN population and nothing else: §5.4's
        // `add_views(bld->num_stabs, bld->stab_list)` gives a view level to
        // that list, plus the cell the doorway opens into. Built per doorway
        // rather than filtered out of the whole scene, because a frame can
        // hold sixty doorways and this runs on every one of them, every frame.
        let allowed: std::collections::HashSet<u32> = bp
            .stabs
            .iter()
            .copied()
            .chain(std::iter::once(bp.other_cell_id))
            .collect();
        let mut states: HashMap<u32, CellState> = allowed
            .iter()
            .filter_map(|id| {
                scene
                    .cells
                    .get(id)
                    .map(|p| (*id, CellState::fresh(p.len())))
            })
            .collect();
        let Some(st) = states.get_mut(&bp.other_cell_id) else {
            continue;
        };
        st.views.extend(views);
        // 4. `ConstructView(cell, bld->other_portal_id)`.
        let in_portal = if bp.other_portal_id >= 0 {
            Some(bp.other_portal_id as usize)
        } else {
            None
        };
        if !init_cell(&mut states, scene, bp.other_cell_id, in_portal, &viewpoint) {
            continue;
        }
        walk(
            &mut states,
            scene,
            vec![(bp.other_cell_id, 0.0)],
            &viewpoint,
            world_to_clip,
            viewport,
            false,
            RegionClip::EyePlane,
            &mut out,
        );
    }
    out
}

/// `PView::InitCell(cell, in_portal)` (§5.6): decide, per portal, whether it is
/// a candidate to look *through*, and compute the cell's queue priority.
///
/// Returns false when the cell's current view is empty — "nothing reaches it,
/// so it is not scheduled".
fn init_cell(
    states: &mut HashMap<u32, CellState>,
    scene: &PortalScene<'_>,
    cell: u32,
    in_portal: Option<usize>,
    viewer: &Viewpoint,
) -> bool {
    let portals = scene.portals(cell);
    let Some(st) = states.get_mut(&cell) else {
        return false;
    };
    if st.views.is_empty() {
        return false;
    }
    st.inited = true;
    let mut max_indist = 0.0f32;
    for (i, p) in portals.iter().enumerate() {
        let inflag = if Some(i) == in_portal {
            // You came in that way; you do not go back out through it.
            st.flags[i] = PortalFlags {
                inflag: true,
                seen: true,
            };
            true
        } else {
            let side = p.side_of(viewer);
            let stored = if p.side_negative { NEGATIVE } else { POSITIVE };
            // §5.6: inflag = 1 when the computed side DIFFERS from the stored
            // portal_side; 0 when it matches or the viewer is in the plane.
            let inflag = side != IN_PLANE && side != stored;
            st.flags[i] = PortalFlags {
                inflag,
                seen: false,
            };
            inflag
        };
        if inflag {
            // §5.6: `max_indist` is over EVERY `inflag == 1` portal, the one you
            // came in through included — which is what makes the doorway behind
            // you the cell's own queue priority. Measured in the portal's own
            // block, the eye taken there by one block delta.
            let viewpoint = viewer.in_block(p.cell);
            for v in &p.verts {
                let d = (v[0] - viewpoint[0]).powi(2)
                    + (v[1] - viewpoint[1]).powi(2)
                    + (v[2] - viewpoint[2]).powi(2);
                max_indist = max_indist.max(d);
            }
        } else {
            st.flags[i].seen = true;
        }
    }
    st.max_indist = max_indist;
    // §5.6 (A·R123): `update_count = view_count` is stored UNCONDITIONALLY —
    // the `JE` that skips the seen-marking loop lands ON the store. Guarding it
    // leaves 0 on a cell that sees out of nothing, and `AddViewToPortals` then
    // re-queues that cell on every later view.
    st.update_count = st.views.len();
    true
}

/// `InsCellTodoList(cell, dist)` — keep the array sorted by `dist`
/// **descending**, so the pop takes the nearest.
fn ins_cell_todo(todo: &mut Vec<(u32, f32)>, cell: u32, dist: f32) {
    let at = todo
        .binary_search_by(|probe| {
            dist.partial_cmp(&probe.1)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or_else(|i| i);
    todo.insert(at, (cell, dist));
}

/// `PView::ClipPortals(cell, first_view)` (§5.6) — the geometry, and it is
/// screen space. Views from `first_view` on: 0 from the walk, the cell's
/// `update_count` from `AdjustCellView` (A·R123).
///
/// For each view region of the cell and each portal that is `seen` and not
/// `inflag`, project the hole, clip it against that region, and `copy_view` the
/// survivor into the destination's current view: `outside_view` for the
/// `0xFFFFFFFF` marker, otherwise the neighbour's. Returns whether anything was
/// delivered.
#[allow(clippy::too_many_arguments)]
fn clip_portals(
    states: &mut HashMap<u32, CellState>,
    scene: &PortalScene<'_>,
    cell: u32,
    viewer: &Viewpoint,
    world_to_clip: &[f32; 16],
    viewport: (f32, f32),
    draw_landscape: bool,
    clip: RegionClip,
    outside: &mut Vec<Poly2>,
    truncated: &mut bool,
    first_view: usize,
) -> bool {
    let portals = scene.portals(cell);
    let (views, flags) = match states.get(&cell) {
        Some(st) => (st.views.clone(), st.flags.clone()),
        None => return false,
    };
    let mut delivered = false;
    for region in views.iter().skip(first_view) {
        for (i, p) in portals.iter().enumerate() {
            let f = flags.get(i).copied().unwrap_or_default();
            if !f.seen || f.inflag {
                continue;
            }
            let Some(proj) = project(
                &p.verts,
                viewer.offset_of(p.cell),
                world_to_clip,
                viewport,
                clip,
            ) else {
                continue;
            };
            let clipped = clip_to(&proj, region);
            if clipped.len() < 3 {
                continue;
            }
            if p.other_cell_id == 0xFFFF_FFFF {
                // §4.3 (e)+(f): the outside arm is guarded by `draw_landscape`,
                // and the `cliplandscape == 0` whole-viewport arm beside it is
                // DEAD in the shipped client (a `.data` dword initialised to 1
                // with one reference and no writer), so the outside always gets
                // the clipped doorway polygon and never the screen. A walk that
                // started at a building doorway is `PView(0)` and delivers
                // nothing here at all.
                if draw_landscape {
                    if let Some(r) = copy_view(&clipped) {
                        outside.push(r);
                        delivered = true;
                    }
                }
                continue;
            }
            // §5.6: `exact_match == 0` with a valid `other_portal_id` clips the
            // region a SECOND time, against the matching portal polygon in the
            // neighbour's own frame. Without it, dungeons leak (§6 step 6).
            let region2 = if !p.exact_match && p.other_portal_id >= 0 {
                let other = scene
                    .portals(p.other_cell_id)
                    .get(p.other_portal_id as usize);
                // `PView::OtherPortalClip` (§5.6.1, A·R123, CONFIRMED): the
                // FIRST clip through `copy_view` is the REGION (a 0 return is
                // "not reached"), and the neighbour's own portal polygon, in the
                // neighbour's frame, is the SUBJECT — the roles item Y built.
                // The reverse `copy_view`s the hole's raw projection and its
                // `ABS` store folds it onto the screen (§8.2(e)4).
                let Some(first) = copy_view(&clipped) else {
                    continue;
                };
                match other.and_then(|o| {
                    project(
                        &o.verts,
                        viewer.offset_of(o.cell),
                        world_to_clip,
                        viewport,
                        clip,
                    )
                }) {
                    Some(op) => clip_to(&op, &first),
                    // The matching portal did not resolve or projects to
                    // nothing: the neighbour is not reached.
                    None => continue,
                }
            } else {
                clipped
            };
            // `copy_view` into the neighbour's current view (§8.2(e)).
            let Some(region2) = copy_view(&region2) else {
                continue;
            };
            if let Some(dst) = states.get_mut(&p.other_cell_id) {
                if dst.views.len() >= MAX_VIEWS_PER_CELL {
                    *truncated = true;
                    continue;
                }
                dst.views.push(region2);
                delivered = true;
            }
        }
    }
    delivered
}

/// `PView::AddViewToPortals(cell)` (§5.6) — schedule the neighbours the clip
/// just delivered a region to.
#[allow(clippy::too_many_arguments)]
fn add_view_to_portals(
    states: &mut HashMap<u32, CellState>,
    scene: &PortalScene<'_>,
    cell: u32,
    viewpoint: &Viewpoint,
    todo: &mut Vec<(u32, f32)>,
    draw: &mut Vec<u32>,
    ctx: &FixCtx<'_>,
    outside: &mut Vec<Poly2>,
    truncated: &mut bool,
    depth: usize,
) {
    let portals = scene.portals(cell);
    let flags = match states.get(&cell) {
        Some(st) => st.flags.clone(),
        None => return,
    };
    for (i, p) in portals.iter().enumerate() {
        let f = flags.get(i).copied().unwrap_or_default();
        if !f.seen || f.inflag {
            continue;
        }
        let n = p.other_cell_id;
        let Some(dst) = states.get(&n) else {
            // `num_view == 0` — outside the stab bound, unreachable (§5.8).
            continue;
        };
        if dst.views.is_empty() {
            continue;
        }
        let in_portal = if p.other_portal_id >= 0 {
            Some(p.other_portal_id as usize)
        } else {
            None
        };
        let (update_count, view_count, done) =
            (dst.update_count, dst.views.len(), dst.cell_view_done);
        if update_count == 0 && !dst.inited {
            // First visit.
            if init_cell(states, scene, n, in_portal, viewpoint) {
                let dist = states.get(&n).map(|s| s.max_indist).unwrap_or(0.0);
                ins_cell_todo(todo, n, dist);
            }
        } else if update_count == view_count {
            // Nothing new since we last looked at it.
        } else {
            // `AddToCell(neighbour, other_portal_id)` — the new views' portals
            // become visible through it too.
            add_to_cell(states, n, in_portal);
            if done {
                // `FixCellList` (§5.6, A·R123) is TWO calls, not a re-ordering.
                // `AdjustCellPlace(cur, other)` moves `other` in
                // `cell_draw_list`; §9.1 pins the SET, not the insertion point
                // ("treat the set as the claim and the order as indicative"), so
                // it goes where this walk has always put it: after the cell
                // being processed, the end of this nearest-first list.
                draw.retain(|c| *c != n);
                draw.push(n);
                // `AdjustCellView(other)`: `ClipPortals(other, pv->update_count)`
                // — from its first NEW view — and, on a non-zero return,
                // `AddViewToPortals(other)`. A cell drawn before it gained views
                // re-clips and propagates again.
                if depth >= MAX_FIX_DEPTH {
                    *truncated = true;
                } else if clip_portals(
                    states,
                    scene,
                    n,
                    viewpoint,
                    ctx.world_to_clip,
                    ctx.viewport,
                    ctx.draw_landscape,
                    ctx.clip,
                    outside,
                    truncated,
                    update_count,
                ) {
                    add_view_to_portals(
                        states,
                        scene,
                        n,
                        viewpoint,
                        todo,
                        draw,
                        ctx,
                        outside,
                        truncated,
                        depth + 1,
                    );
                }
            }
            // "…then `update_count = view_count`" — after `FixCellList`, so the
            // count is read there.
            let _ = view_count;
            if let Some(st) = states.get_mut(&n) {
                st.update_count = st.views.len();
            }
        }
        // `SetOtherSeen` mirrors `seen` back through the matching portal on the
        // neighbour's side.
        if let (Some(idx), Some(st)) = (in_portal, states.get_mut(&n)) {
            if let Some(fl) = st.flags.get_mut(idx) {
                fl.seen = true;
            }
        }
    }
}

/// What `AdjustCellView` needs to re-run `ClipPortals` from inside
/// `AddViewToPortals` (§5.6, A·R123) — the frame's projection and the walk's
/// two switches.
struct FixCtx<'m> {
    world_to_clip: &'m [f32; 16],
    viewport: (f32, f32),
    draw_landscape: bool,
    clip: RegionClip,
}

/// `PView::AddToCell(cell, in_portal)` — mark the portals of a cell that has
/// gained views, without re-running the whole of `InitCell`.
fn add_to_cell(states: &mut HashMap<u32, CellState>, cell: u32, in_portal: Option<usize>) {
    let Some(st) = states.get_mut(&cell) else {
        return;
    };
    for (i, f) in st.flags.iter_mut().enumerate() {
        if Some(i) == in_portal {
            continue;
        }
        if !f.inflag {
            f.seen = true;
        }
    }
}

// ---- projection, the clip, and the region build ---------------------------
//
// `portals.md` §8.1 / §8.2 (A·R114, A·R117), in the order retail runs them:
// `xformStart` makes an UNDIVIDED homogeneous vertex ([`project`]);
// `polyClipFinish` cuts it at `w ≥ cdstW` and then against every edge of the
// current view region, still homogeneous ([`project`]'s near stage, then
// [`clip_to`]); `Render::copy_view` divides, drops the near-duplicate and
// near-collinear vertices, floors at three and caps at 31 ([`copy_view`]) —
// and only its output is ever a region.

/// `Vec2Dscreen` (`portals.md` §8.1(a)): `PrimD3DRender::xformStart`'s output,
/// homogeneous and undivided — `[xw, yw, zw, w]` with `xw = bw/2·(x_clip + w)`
/// and `yw = bh/2·(w − y_clip)` (the screen x and y, y down, **times w**),
/// `zw = z_clip` and `w = w_clip`, the view-space depth.
type Hom = [f32; 4];

/// Project a block-local polygon to `Vec2Dscreen`s and run
/// `ACRender::polyClipFinish`'s first stage, the near cut (`portals.md`
/// §8.1(b)): scan every vertex for `w < cdstW`; if none is below, the stage is
/// skipped outright; otherwise ONE Sutherland–Hodgman pass with the signed
/// distance `d = w − cdstW`, inside `d ≥ 0`, `t = d0 / (d0 − d1)`, and all four
/// components lerped. There is no divide here (§8.1(a)/(e)). `None` when fewer
/// than three vertices survive — the stage's `CMP reg,3`.
///
/// A viewer standing past a doorway is not a special case (§8.1(f)): most of
/// the hole's corners have `w < 0.0002` and this cut removes them, and stage 2
/// trims what is left to the region.
fn project(
    verts: &[[f32; 3]],
    off: [f32; 3],
    m: &[f32; 16],
    viewport: (f32, f32),
    clip: RegionClip,
) -> Option<Vec<Hom>> {
    if verts.len() < 3 {
        return None;
    }
    let (bw, bh) = viewport;
    // Column-major `Mat4::to_cols_array`: element (row r, col c) is m[c*4 + r].
    // `off` is the polygon's block taken into the viewer's block
    // (`camera.md` §3.13.2): the exact block delta, added to each corner's
    // block-local coordinate — ONE add per component, then the view-projection
    // in viewer-block space.
    let xform = |v: &[f32; 3]| -> Hom {
        let p = [v[0] + off[0], v[1] + off[1], v[2] + off[2]];
        let mut c = [0.0f32; 4];
        for (r, out) in c.iter_mut().enumerate() {
            *out = m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2] + m[12 + r];
        }
        [
            bw * 0.5 * (c[0] + c[3]),
            bh * 0.5 * (c[3] - c[1]),
            c[2],
            c[3],
        ]
    };
    let screen: Vec<Hom> = verts.iter().map(xform).collect();

    let dist = |p: &Hom| match clip {
        RegionClip::EyePlane => p[3] - CDST_W,
        RegionClip::NearPlane => p[2],
    };
    if !screen.iter().any(|p| dist(p) < 0.0) {
        return Some(screen);
    }
    let n = screen.len();
    let mut out: Vec<Hom> = Vec::with_capacity(n + 1);
    for i in 0..n {
        let prev = screen[(i + n - 1) % n];
        let cur = screen[i];
        let (d0, d1) = (dist(&prev), dist(&cur));
        if (d0 >= 0.0) != (d1 >= 0.0) {
            out.push(lerp4(&prev, &cur, d0 / (d0 - d1)));
        }
        if d1 >= 0.0 {
            out.push(cur);
        }
    }
    if out.len() < 3 {
        return None;
    }
    Some(out)
}

/// **Item BC1 — `D3DPolyRender::DrawPortalPolyInternal`'s polygon** (`portals.md` §8.1 (d),
/// (g)): it is one of `ACRender::polyClipFinish`'s three callers and runs inside the cell's
/// `setup_view(i)` loop, so the blank portal polygon is cut at `w ≥ cdstW` and then against
/// every edge of the view region in force — the region POLYGON, not its bounding rect. `verts`
/// are in the viewer's block space; the answer is the clipped polygon as clip-space
/// `(x, y, z, w)` — `Vec2Dscreen`'s `xw = bw/2·(x + w)`, `yw = bh/2·(w − y)` undone, `zw` and
/// `w` as interpolated — empty when fewer than three vertices survive either stage.
pub fn clip_portal_poly(
    verts: &[[f32; 3]],
    m: &[f32; 16],
    viewport: (f32, f32),
    region: &[[f32; 2]],
) -> Vec<[f32; 4]> {
    let Some(screen) = project(verts, [0.0; 3], m, viewport, RegionClip::EyePlane) else {
        return Vec::new();
    };
    let (bw, bh) = viewport;
    clip_to(&screen, region)
        .into_iter()
        .map(|[xw, yw, zw, w]| [2.0 * xw / bw - w, w - 2.0 * yw / bh, zw, w])
        .collect()
}

/// §8.1(b): *"all four components — `xw`, `yw`, `zw` and `w` —
/// interpolated"*, which is what makes both stages homogeneous clips.
fn lerp4(a: &Hom, b: &Hom, t: f32) -> Hom {
    let mut p = [0.0f32; 4];
    for k in 0..4 {
        p[k] = a[k] + (b[k] - a[k]) * t;
    }
    p
}

/// Signed area of a screen polygon, ×2. Positive is counter-clockwise in a
/// y-**up** NDC frame.
fn signed_area2(poly: &[[f32; 2]]) -> f32 {
    let mut a = 0.0f32;
    for i in 0..poly.len() {
        let p = poly[i];
        let q = poly[(i + 1) % poly.len()];
        a += p[0] * q[1] - q[0] * p[1];
    }
    a
}

/// `ACRender::polyClipFinish`'s second stage (`portals.md` §8.1(d),
/// §8.2(a)–(d)): clip the homogeneous `subject` against every edge of the
/// convex `region` — `GetClip`'s edge-skip mask is 0 at both call sites, so no
/// edge is skipped.
///
/// Per region edge `(e, e')` only the 2-D delta is formed — no plane, no
/// normal, no length test, no epsilon — and per vertex
/// `f = (xw − e.x·w)·dy − (yw − e.y·w)·dx`, the delta multiplied LAST. Inside
/// is `f ≤ 0`, INCLUSIVE (an unordered `f` is outside); the crossing test is
/// the inequality of the two inside flags; `t = f_prev / (f_prev − f_cur)`,
/// four components lerped. So:
///
/// * **a degenerate edge is tolerated, not skipped** (§8.2(b)): `dx = dy = 0`
///   gives `f = ±0` for every vertex, all inside, no crossing, the polygon
///   copied through with its count unchanged;
/// * **an on-edge vertex is emitted twice** (§8.2(c)): `C` with `f = 0` is
///   inside and emitted, and the next step's crossing at `t = 0` (or `t = 1`
///   in the mirror case) reproduces it. That duplicate is retail's output and
///   is KEPT; [`copy_view`] is what removes it when the region is built.
///
/// A pass leaving fewer than three vertices empties the result (`CMP reg,3`).
///
/// **The winding.** §5.6's `GetClip` reverses the subject's winding when the
/// sidedness is not `POSITIVE`, which keeps every region wound the way `f ≤ 0`
/// needs. This clipper orients the region by its own signed area instead —
/// the same half-plane for any region [`copy_view`] can produce (three or more
/// vertices, none within a pixel of its neighbour's chord), so the reversal is
/// not reproduced. Named rather than silently dropped.
fn clip_to(subject: &[Hom], region: &[[f32; 2]]) -> Vec<Hom> {
    if subject.len() < 3 || region.len() < 3 {
        return Vec::new();
    }
    let mut edges: Vec<[f32; 2]> = region.to_vec();
    if signed_area2(&edges) < 0.0 {
        edges.reverse();
    }
    let mut out: Vec<Hom> = subject.to_vec();
    for i in 0..edges.len() {
        let e = edges[i];
        let e2 = edges[(i + 1) % edges.len()];
        let (dx, dy) = (e2[0] - e[0], e2[1] - e[1]);
        let f = |v: &Hom| (v[0] - e[0] * v[3]) * dy - (v[1] - e[1] * v[3]) * dx;
        let inside = |fv: f32| fv <= 0.0;
        let n = out.len();
        let mut next: Vec<Hom> = Vec::with_capacity(n + 1);
        for j in 0..n {
            let prev = out[(j + n - 1) % n];
            let cur = out[j];
            let (fp, fc) = (f(&prev), f(&cur));
            if inside(fp) != inside(fc) {
                next.push(lerp4(&prev, &cur, fp / (fp - fc)));
            }
            if inside(fc) {
                next.push(cur);
            }
        }
        if next.len() < 3 {
            return Vec::new();
        }
        out = next;
    }
    out
}

/// `Render::copy_view`'s vertex cap (`CMP EAX,0x1F; JLE; MOV EAX,0x1F`).
const COPY_VIEW_MAX: usize = 31;

/// `Render::copy_view`'s normal arm (`portals.md` §8.1(e), §8.2(e)): the only
/// producer of region vertices, and the only divide. `None` is its `return 0`
/// — no view added, the neighbour not reached.
///
/// 0. The divide: `if (w != 1.0) { xw /= w; yw /= w; }`.
/// 1. **Near-duplicate drop**, against the previously KEPT vertex: a vertex is
///    dropped iff `|Δx| ≤ 1.0` AND `|Δy| ≤ 1.0` — a closed 1.0 px Chebyshev
///    box; `|Δ| > 1.0` on either axis strictly keeps it. The same test runs
///    again for the closing edge, vertex 0 against the last kept vertex, and
///    it is the LAST KEPT vertex that is dropped.
/// 2. **Collinearity drop**, over the last three kept vertices `A, B, C` — in
///    the main loop and in the two wrap cases: drop `B` iff
///    `|(A − B) × (B − C)| < max(|A.x − C.x|, |A.y − C.y|)`; equality keeps.
/// 3. **Floor and cap**: fewer than three survivors → `None`; the kept count
///    is capped at 31.
/// 4. **The store**: `ABS(xw), ABS(yw)`, after every decision.
///
/// No area epsilon, no cross-product epsilon: §8.2(g)'s closed constant census
/// finds the double `1.0` and nothing else on this decision.
///
/// The two wrap cases are the two triples a cyclic polygon has that the main
/// loop's `(previous two kept, current)` never forms — `(K[m−2], K[m−1], K[0])`
/// and `(K[m−1], K[0], K[1])` — run in that order after the closing-edge
/// dedupe, the order a vertex meets rule 1 before rule 2 in the main loop.
fn copy_view(src: &[Hom]) -> Option<Poly2> {
    let pts: Vec<[f32; 2]> = src
        .iter()
        .map(|v| {
            if v[3] != 1.0 {
                [v[0] / v[3], v[1] / v[3]]
            } else {
                [v[0], v[1]]
            }
        })
        .collect();
    let apart = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() > 1.0 || (a[1] - b[1]).abs() > 1.0;
    let collinear = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
        let chord = (a[0] - c[0]).abs().max((a[1] - c[1]).abs());
        let cross = ((a[0] - b[0]) * (b[1] - c[1]) - (a[1] - b[1]) * (b[0] - c[0])).abs();
        cross < chord
    };
    // Rules 1 and 2 in the main loop, per vertex.
    let mut kept: Vec<usize> = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        if let Some(&last) = kept.last() {
            if !apart(pts[i], pts[last]) {
                continue;
            }
        }
        kept.push(i);
        let k = kept.len();
        if k >= 3 && collinear(pts[kept[k - 3]], pts[kept[k - 2]], pts[kept[k - 1]]) {
            kept.remove(k - 2);
        }
    }
    // Rule 1 at the closing edge: vertex 0 against the last kept vertex, and
    // the last kept vertex is the one that goes.
    if kept.len() >= 2 && !apart(pts[kept[0]], pts[kept[kept.len() - 1]]) {
        kept.pop();
    }
    // Rule 2's two wrap cases.
    if kept.len() >= 3 {
        let k = kept.len();
        if collinear(pts[kept[k - 2]], pts[kept[k - 1]], pts[kept[0]]) {
            kept.pop();
        }
    }
    if kept.len() >= 3 {
        let k = kept.len();
        if collinear(pts[kept[k - 1]], pts[kept[0]], pts[kept[1]]) {
            kept.remove(0);
        }
    }
    // Rule 3.
    if kept.len() < 3 {
        return None;
    }
    kept.truncate(COPY_VIEW_MAX);
    // The store.
    Some(
        kept.iter()
            .map(|&i| [pts[i][0].abs(), pts[i][1].abs()])
            .collect(),
    )
}

/// NDC (x/y in `[-1, 1]`, y **up**) → pixels (y **down**). Exposed because the
/// gate and the renderer both need the same mapping the walk used.
pub fn ndc_to_screen(p: [f32; 2], viewport: (f32, f32)) -> [f32; 2] {
    [
        (p[0] * 0.5 + 0.5) * viewport.0,
        (0.5 - p[1] * 0.5) * viewport.1,
    ]
}

#[cfg(test)]
mod tests;
